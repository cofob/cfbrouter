use anyhow::{Context, Result, bail};
use std::{path::PathBuf, process::Stdio};
use tokio::{
    process::{Child, Command},
    time::sleep,
};

use super::{
    ProfileConfig, ProviderKind, ProviderSession, isolate_process_group, terminate_process,
};

// During startup an offer can be cancelled at any await. The engine takes
// ownership only after model loading finishes successfully.
#[derive(Default)]
pub(super) struct StartingServer(pub Option<Child>);

impl Drop for StartingServer {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.start_kill();
        }
    }
}

pub(super) async fn ensure_provider_server(
    profile: &ProfileConfig,
    provider: &ProviderSession,
) -> Result<(StartingServer, Option<i32>)> {
    if provider.server_is_reachable().await {
        return Ok((StartingServer::default(), None));
    }
    if !is_standard_loopback_endpoint(profile) {
        bail!(
            "{} is not reachable at {}; start the provider server and retry",
            provider_name(profile.provider),
            profile.base_url
        );
    }
    let program = provider_program(profile.provider).with_context(|| {
        format!(
            "could not find the {} command; install it or start its server manually",
            provider_name(profile.provider)
        )
    })?;
    let mut command = Command::new(program);
    match profile.provider {
        ProviderKind::Ollama => {
            command.arg("serve");
        }
        ProviderKind::LmStudio => {
            command.args(["server", "start", "--port", "1234"]);
        }
        ProviderKind::Custom => bail!("custom profiles do not start a provider server"),
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // If another model is later served by this process, stop() detaches instead of killing it.
        .kill_on_drop(false);
    isolate_process_group(&mut command);
    let child = command.spawn().with_context(|| {
        format!(
            "could not start the {} server",
            provider_name(profile.provider)
        )
    })?;
    let mut starting = StartingServer(Some(child));
    let child = starting.0.as_mut().expect("just started server");
    let process_group = child.id().and_then(|pid| i32::try_from(pid).ok());
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs(profile.startup_timeout_seconds);
    loop {
        let reachable = provider.server_is_reachable().await;
        if let Some(status) = child
            .try_wait()
            .context("could not inspect local provider process")?
        {
            if reachable {
                // Some provider CLIs daemonize and exit after starting the service.
                return Ok((StartingServer::default(), None));
            }
            bail!(
                "{} server exited before becoming ready with status {status}",
                provider_name(profile.provider)
            );
        }
        if reachable {
            return Ok((starting, process_group));
        }
        if tokio::time::Instant::now() >= deadline {
            terminate_process(starting.0.take(), process_group).await;
            bail!(
                "{} server did not become ready before startup timeout",
                provider_name(profile.provider)
            );
        }
        sleep(std::time::Duration::from_millis(250)).await;
    }
}

fn provider_name(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Custom => "custom provider",
        ProviderKind::Ollama => "Ollama",
        ProviderKind::LmStudio => "LM Studio",
    }
}

fn is_standard_loopback_endpoint(profile: &ProfileConfig) -> bool {
    let Ok(url) = url::Url::parse(&profile.base_url) else {
        return false;
    };
    let expected_port = match profile.provider {
        ProviderKind::Ollama => 11_434,
        ProviderKind::LmStudio => 1_234,
        ProviderKind::Custom => return false,
    };
    let host = url.host_str().unwrap_or_default();
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    url.scheme() == "http"
        && loopback
        && url.port_or_known_default() == Some(expected_port)
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none()
}

pub(crate) fn provider_program(provider: ProviderKind) -> Option<PathBuf> {
    let executable = match provider {
        ProviderKind::Ollama => {
            if cfg!(windows) {
                "ollama.exe"
            } else {
                "ollama"
            }
        }
        ProviderKind::LmStudio => {
            if cfg!(windows) {
                "lms.exe"
            } else {
                "lms"
            }
        }
        ProviderKind::Custom => return None,
    };
    let path_directories = std::env::var_os("PATH").map_or_else(Vec::new, |paths| {
        std::env::split_paths(&paths).collect::<Vec<_>>()
    });
    if let Some(path) = path_directories
        .into_iter()
        .map(|directory| directory.join(executable))
        .find(|candidate| candidate.is_file())
    {
        return Some(path);
    }

    let mut candidates = Vec::new();
    match provider {
        ProviderKind::Ollama => {
            #[cfg(target_os = "macos")]
            candidates.extend([
                PathBuf::from("/usr/local/bin/ollama"),
                PathBuf::from("/opt/homebrew/bin/ollama"),
                PathBuf::from("/Applications/Ollama.app/Contents/Resources/ollama"),
            ]);
            #[cfg(target_os = "linux")]
            candidates.extend([
                PathBuf::from("/usr/local/bin/ollama"),
                PathBuf::from("/usr/bin/ollama"),
            ]);
            #[cfg(windows)]
            if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
                candidates.push(PathBuf::from(local_app_data).join("Programs/Ollama/ollama.exe"));
            }
        }
        ProviderKind::LmStudio => {
            if let Some(home_dir) = std::env::var_os("HOME") {
                candidates.push(PathBuf::from(home_dir).join(".lmstudio/bin/lms"));
            }
        }
        ProviderKind::Custom => return None,
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}
