#[cfg(unix)]
use std::io;
use std::{process::Stdio, time::Instant};
mod server;

pub(crate) use server::provider_program;

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use tokio::{
    process::{Child, Command},
    sync::{mpsc, watch},
    time::{sleep, timeout, timeout_at},
};

use crate::{
    config::{ProfileConfig, ProviderKind},
    provider::ProviderSession,
};
use cfbrouter_protocol::FromAgent;

pub struct ManagedEngine {
    pub profile_id: String,
    child: Option<Child>,
    process_group: Option<i32>,
    pub base_url: String,
    pub last_used: Instant,
    provider_session: Option<ProviderSession>,
    stop_command: Option<String>,
    stop_args: Vec<String>,
    stop_timeout_seconds: u64,
    working_directory: Option<std::path::PathBuf>,
    env: std::collections::BTreeMap<String, String>,
    stopped: bool,
}

impl ManagedEngine {
    pub async fn start(profile: &ProfileConfig) -> Result<Self> {
        let (child, process_group, provider_session) = match profile.provider {
            ProviderKind::Custom => {
                let (child, process_group) = spawn_profile(profile)?;
                (Some(child), process_group, None)
            }
            ProviderKind::Ollama | ProviderKind::LmStudio => {
                let mut provider = ProviderSession::new(profile).await?;
                let (mut starting, process_group) =
                    server::ensure_provider_server(profile, &provider).await?;
                if let Err(error) = provider.load_model().await {
                    terminate_process(starting.0.take(), process_group).await;
                    return Err(error);
                }
                (starting.0.take(), process_group, Some(provider))
            }
        };
        let mut engine = Self {
            profile_id: profile.id.clone(),
            child,
            process_group,
            base_url: profile.base_url.clone(),
            last_used: Instant::now(),
            provider_session,
            stop_command: profile.stop_command.clone(),
            stop_args: profile.stop_args.clone(),
            stop_timeout_seconds: profile.stop_timeout_seconds,
            working_directory: profile.working_directory.clone(),
            env: profile.env.clone(),
            stopped: false,
        };
        if engine.provider_session.is_some() {
            return Ok(engine);
        }
        let readiness = format!(
            "{}{}",
            profile.base_url.trim_end_matches('/'),
            profile.readiness_path
        );
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(2))
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .context("could not create readiness client")?;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(profile.startup_timeout_seconds);
        loop {
            if let Some(status) = engine
                .child
                .as_mut()
                .expect("custom profile has a child")
                .try_wait()
                .context("could not inspect engine process")?
            {
                engine.stop().await;
                bail!(
                    "profile {} process exited before readiness with status {status}",
                    profile.id
                );
            }
            if let Ok(Ok(response)) = timeout_at(deadline, client.get(&readiness).send()).await
                && response.status().is_success()
            {
                engine.last_used = Instant::now();
                return Ok(engine);
            }
            if tokio::time::Instant::now() >= deadline {
                engine.stop().await;
                bail!(
                    "profile {} did not become ready before startup timeout",
                    profile.id
                );
            }
            sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    pub async fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        if let Some(provider) = &mut self.provider_session {
            if provider.stop().await {
                terminate_process(self.child.take(), self.process_group.take()).await;
            } else {
                // Other clients still use this provider, so detach from its server process.
                self.child.take();
            }
            return;
        }
        if let Some(program) = &self.stop_command {
            let mut command = Command::new(program);
            command
                .args(&self.stop_args)
                .envs(&self.env)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Some(directory) = &self.working_directory {
                command.current_dir(directory);
            }
            if let Ok(mut hook) = command.spawn()
                && timeout(
                    std::time::Duration::from_secs(self.stop_timeout_seconds),
                    hook.wait(),
                )
                .await
                .is_err()
            {
                let _ = hook.start_kill();
                let _ = timeout(std::time::Duration::from_secs(1), hook.wait()).await;
            }
        }
        terminate_process(self.child.take(), self.process_group.take()).await;
    }
}

impl Drop for ManagedEngine {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        #[cfg(unix)]
        if let Some(group) = self.process_group {
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        if let Some(child) = &mut self.child {
            let _ = child.start_kill();
        }
    }
}

fn spawn_profile(profile: &ProfileConfig) -> Result<(Child, Option<i32>)> {
    let mut command = Command::new(&profile.command);
    command.args(&profile.args);
    if let Some(directory) = &profile.working_directory {
        command.current_dir(directory);
    }
    command.envs(&profile.env);
    if profile.inherit_output {
        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    command.stdin(Stdio::null()).kill_on_drop(true);
    isolate_process_group(&mut command);
    let child = command
        .spawn()
        .with_context(|| format!("could not start profile {}", profile.id))?;
    let process_group = child.id().and_then(|pid| i32::try_from(pid).ok());
    Ok((child, process_group))
}

fn isolate_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // The managed process is the only process placed in this new group.
        unsafe {
            command.as_std_mut().pre_exec(|| {
                if libc::setpgid(0, 0) == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

async fn terminate_process(mut child: Option<Child>, process_group: Option<i32>) {
    #[cfg(not(unix))]
    let _ = process_group;
    let Some(mut child) = child.take() else {
        return;
    };
    #[cfg(unix)]
    if let Some(group) = process_group {
        unsafe {
            libc::kill(-group, libc::SIGTERM);
        }
    }
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let pid = pid.to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", pid.as_str(), "/T", "/F"])
            .status()
            .await;
    }

    let exited = matches!(
        timeout(std::time::Duration::from_secs(3), child.wait()).await,
        Ok(Ok(_)),
    );
    if !exited {
        #[cfg(unix)]
        if let Some(group) = process_group {
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}

#[allow(clippy::too_many_lines)]
pub async fn send_request(
    profile: &ProfileConfig,
    engine: &mut ManagedEngine,
    id: &str,
    payload: String,
    deadline: Instant,
    mut cancellation: watch::Receiver<Option<String>>,
    out: mpsc::Sender<FromAgent>,
) -> String {
    engine.last_used = Instant::now();
    let deadline = tokio::time::Instant::from_std(deadline);
    let path = profile
        .path
        .clone()
        .unwrap_or_else(|| operation_path(&profile.operation).to_owned());
    let url = format!("{}{}", engine.base_url.trim_end_matches('/'), path);
    let mut request = reqwest::Client::new()
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(payload.into_bytes());
    if let Some(token_file) = &profile.local_bearer_token_file {
        let Ok(raw_token) = tokio::fs::read_to_string(token_file).await else {
            let _ = out
                .send(FromAgent::Interrupted {
                    id: id.to_owned(),
                    reason: "interrupted".to_owned(),
                })
                .await;
            return "interrupted".to_owned();
        };
        let token = raw_token.trim().to_owned();
        if token.is_empty() {
            let _ = out
                .send(FromAgent::Interrupted {
                    id: id.to_owned(),
                    reason: "interrupted".to_owned(),
                })
                .await;
            return "interrupted".to_owned();
        }
        request = request.bearer_auth(token);
    }

    let response = tokio::select! {
        biased;
        changed = cancellation.changed() => {
            let reason = changed.ok().and_then(|()| cancellation.borrow().clone()).unwrap_or_else(|| "interrupted".to_owned());
            let _ = out.send(FromAgent::Interrupted { id: id.to_owned(), reason: safe_reason(&reason) }).await;
            return reason;
        }
        result = timeout_at(deadline, request.send()) => if let Ok(Ok(response)) = result {
            response
        } else {
            let _ = out.send(FromAgent::Interrupted { id: id.to_owned(), reason: "interrupted".to_owned() }).await;
            return "interrupted".to_owned();
        }
    };
    let status = response.status().as_u16();
    if let Err(reason) = send_or_cancel(
        &out,
        FromAgent::Start {
            id: id.to_owned(),
            status,
        },
        &mut cancellation,
    )
    .await
    {
        let _ = out.try_send(FromAgent::Interrupted {
            id: id.to_owned(),
            reason: safe_reason(&reason),
        });
        return reason;
    }
    let mut stream = response.bytes_stream();
    loop {
        let item = tokio::select! {
            biased;
            changed = cancellation.changed() => {
                let reason = changed.ok().and_then(|()| cancellation.borrow().clone()).unwrap_or_else(|| "interrupted".to_owned());
                let _ = out.send(FromAgent::Interrupted { id: id.to_owned(), reason: safe_reason(&reason) }).await;
                return reason;
            }
            next = timeout_at(deadline, stream.next()) => if let Ok(item) = next {
                item
            } else {
                let _ = out.send(FromAgent::Interrupted { id: id.to_owned(), reason: "interrupted".to_owned() }).await;
                return "interrupted".to_owned();
            }
        };
        match item {
            Some(Ok(bytes)) if !bytes.is_empty() => {
                if let Err(reason) = send_or_cancel(
                    &out,
                    FromAgent::Chunk {
                        id: id.to_owned(),
                        data: STANDARD.encode(bytes),
                    },
                    &mut cancellation,
                )
                .await
                {
                    let _ = out.try_send(FromAgent::Interrupted {
                        id: id.to_owned(),
                        reason: safe_reason(&reason),
                    });
                    return reason;
                }
            }
            Some(Ok(_)) => {}
            Some(Err(_)) => {
                let _ = out
                    .send(FromAgent::Interrupted {
                        id: id.to_owned(),
                        reason: "interrupted".to_owned(),
                    })
                    .await;
                return "interrupted".to_owned();
            }
            None => {
                let _ = out.send(FromAgent::Done { id: id.to_owned() }).await;
                engine.last_used = Instant::now();
                return "done".to_owned();
            }
        }
    }
}

async fn send_or_cancel(
    out: &mpsc::Sender<FromAgent>,
    message: FromAgent,
    cancellation: &mut watch::Receiver<Option<String>>,
) -> std::result::Result<(), String> {
    if let Some(reason) = cancellation.borrow().clone() {
        return Err(reason);
    }
    tokio::select! {
        biased;
        changed = cancellation.changed() => {
            let reason = changed.ok().and_then(|()| cancellation.borrow().clone())
                .unwrap_or_else(|| "interrupted".to_owned());
            Err(reason)
        }
        result = out.send(message) => result.map_err(|_| "interrupted".to_owned()),
    }
}

fn operation_path(operation: &str) -> &'static str {
    match operation {
        "embeddings" => "/v1/embeddings",
        _ => "/v1/chat/completions",
    }
}

fn safe_reason(reason: &str) -> String {
    match reason {
        "user_active" | "paused" | "stop_now" | "busy" => reason.to_owned(),
        _ => "interrupted".to_owned(),
    }
}
