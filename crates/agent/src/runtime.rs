mod inference;

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use cfbrouter_protocol::{FromAgent, Profile, ToAgent};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{MissedTickBehavior, interval, sleep},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};

use crate::{
    config::{Config, endpoint},
    engine::ManagedEngine,
    host::{Gate, GpuCheck, HostMonitor},
    storage::{AgentStatus, Control, Paths},
};

struct ActiveAttempt {
    id: String,
    profile_id: String,
    deadline: Instant,
    last_renewal: Instant,
    ready: bool,
    running: bool,
    cancel_at: Option<(Instant, String)>,
    cancel_tx: watch::Sender<Option<String>>,
    start_task: Option<JoinHandle<()>>,
}

enum TaskEvent {
    EngineReady {
        id: String,
        profile_id: String,
        result: std::result::Result<ManagedEngine, String>,
    },
    RequestFinished {
        id: String,
        engine: ManagedEngine,
        result: String,
    },
}

pub async fn run_agent(
    config: Config,
    paths: Paths,
    server_url: String,
    agent_id: String,
    credential: String,
) -> Result<()> {
    let _lock = paths.acquire_lock()?;
    let mut reconnect_delay = Duration::from_secs(2);
    loop {
        let control = paths.load_control().unwrap_or(Control {
            paused: true,
            ..Control::default()
        });
        if control.stop_now {
            let _ = paths.save_status(&AgentStatus::stopped(Some(agent_id.clone())));
            return Ok(());
        }
        match run_session(&config, &paths, &server_url, &agent_id, &credential).await {
            Ok(Exit::Stop) => {
                paths.save_status(&AgentStatus::stopped(Some(agent_id)))?;
                return Ok(());
            }
            Ok(Exit::Revoked) => {
                bail!("server rejected the agent credential; run login to bind again")
            }
            Ok(Exit::Disconnected) => reconnect_delay = Duration::from_secs(2),
            Err(error) => eprintln!("agent connection closed: {error:#}"),
        }
        paths.save_status(&AgentStatus::stopped(Some(agent_id.clone())))?;
        tokio::select! {
            () = sleep(reconnect_delay) => (),
            () = shutdown() => return Ok(()),
        }
        reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(30));
    }
}

enum Exit {
    Stop,
    Revoked,
    Disconnected,
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _=term.recv()=>(), _=tokio::signal::ctrl_c()=>() }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

struct Session<'a> {
    config: &'a Config,
    paths: &'a Paths,
    agent_id: &'a str,
    out_tx: mpsc::Sender<FromAgent>,
    task_tx: mpsc::Sender<TaskEvent>,
    engines: HashMap<String, ManagedEngine>,
    last_switch: HashMap<String, (String, Instant)>,
    active: Option<ActiveAttempt>,
    gate: Gate,
    monitor: HostMonitor,
    stop_requested: bool,
}
fn hello(config: &Config, out_tx: &mpsc::Sender<FromAgent>) {
    let profiles = config
        .profiles
        .iter()
        .map(|profile| Profile {
            id: profile.id.clone(),
            model: profile.model.clone(),
            operation: profile.operation.clone(),
            streaming: profile.streaming,
            resource_group: profile.resource_group.clone(),
        })
        .collect();
    send_out(
        out_tx,
        FromAgent::Hello {
            profiles,
            name: agent_name(config),
        },
    );
}

async fn run_session(
    config: &Config,
    paths: &Paths,
    server_url: &str,
    agent_id: &str,
    credential: &str,
) -> Result<Exit> {
    let ws_url = endpoint(server_url, "/v1/agent")?;
    let mut request = ws_url
        .as_str()
        .into_client_request()
        .context("could not create agent WebSocket request")?;
    let value = HeaderValue::from_str(&format!("Bearer {credential}"))
        .context("agent credential is not valid for an Authorization header")?;
    request.headers_mut().insert("Authorization", value);
    let connection = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(15),connect_async(request)) => result?,
        () = shutdown() => return Ok(Exit::Stop),
    };
    if let Err(tokio_tungstenite::tungstenite::Error::Http(response)) = &connection
        && matches!(response.status().as_u16(), 401 | 403)
    {
        return Ok(Exit::Revoked);
    }
    let (socket, _) = connection.context("could not connect to agent WebSocket")?;
    let (mut sink, mut source) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<FromAgent>(256);
    let writer = tokio::spawn(async move {
        while let Some(message) = out_rx.recv().await {
            let Ok(json) = serde_json::to_string(&message) else {
                return;
            };
            if sink.send(Message::Text(json.into())).await.is_err() {
                return;
            }
        }
    });
    hello(config, &out_tx);
    let (task_tx, mut task_rx) = mpsc::channel::<TaskEvent>(16);
    let mut session = Session {
        config,
        paths,
        agent_id,
        out_tx,
        task_tx,
        engines: HashMap::new(),
        last_switch: HashMap::new(),
        active: None,
        gate: Gate {
            ready: false,
            reason: "connecting".to_owned(),
        },
        monitor: HostMonitor::new(),
        stop_requested: false,
    };
    let mut ticker = interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut heartbeat = interval(Duration::from_secs(5));
    let mut closing = None;
    let shutdown = shutdown();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            incoming = source.next(), if closing.is_none() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(command) = serde_json::from_str::<ToAgent>(&text) {
                            session.handle(command).await;
                        } else {closing=Some(Exit::Disconnected);}
                    }
                    Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code)==1008 => {
                        closing=Some(Exit::Revoked);
                    }
                    Some(Ok(Message::Ping(_))) => session.heartbeat(),
                    Some(Ok(Message::Pong(_))) => (),
                    _ => closing=Some(Exit::Disconnected),
                }
                if closing.is_some() { session.cancel().await; }
            }
            Some(event) = task_rx.recv() => session.task_finished(event).await,
            _ = ticker.tick() => {
                session.tick().await;
                if session.stop_requested {closing=Some(Exit::Stop);}
                else if writer.is_finished() && closing.is_none() {closing=Some(Exit::Disconnected); session.cancel().await;}
            }
            _ = heartbeat.tick(), if closing.is_none() => session.heartbeat(),
            () = &mut shutdown, if !session.stop_requested => {
                session.stop_requested=true;
                closing=Some(Exit::Stop);
                session.cancel().await;
            }
        }
        if session.active.is_none()
            && let Some(reason) = closing.take()
        {
            shutdown_engines(&mut session.engines).await;
            writer.abort();
            return Ok(reason);
        }
    }
}

impl Session<'_> {
    fn heartbeat(&self) {
        send_out(
            &self.out_tx,
            FromAgent::Heartbeat {
                idle: self.gate.ready && self.active.is_none(),
                warm: warm_profiles(&self.engines, self.active.as_ref()),
                reason: if self.active.is_some() {
                    "busy".into()
                } else {
                    self.gate.reason.clone()
                },
            },
        );
    }

    async fn cancel(&mut self) {
        if let Some(profile) = cancel_active_now(&mut self.active, &self.out_tx)
            && let Some(mut engine) = self.engines.remove(&profile)
        {
            engine.stop().await;
        }
    }

    async fn handle(&mut self, command: ToAgent) {
        match command {
            ToAgent::Offer {
                id,
                profile,
                timeout_ms,
            } => self.offer(id, profile, timeout_ms).await,
            ToAgent::Run { id, payload } => self.run(id, payload).await,
            ToAgent::Cancel { id } => {
                if self.active.as_ref().is_some_and(|a| a.id == id) {
                    self.cancel().await;
                }
            }
            ToAgent::Renew { id } => {
                if let Some(a) = self.active.as_mut().filter(|a| a.id == id) {
                    a.last_renewal = Instant::now();
                }
            }
            ToAgent::Ack { .. } => (),
        }
    }

    async fn tick(&mut self) {
        let was_ready = self.gate.ready;
        let control = self.paths.load_control().unwrap_or(Control {
            paused: true,
            ..Control::default()
        });
        let profile = self
            .active
            .as_ref()
            .and_then(|attempt| {
                self.config
                    .profiles
                    .iter()
                    .find(|profile| profile.id == attempt.profile_id)
            })
            .or_else(|| {
                self.config
                    .profiles
                    .iter()
                    .find(|profile| self.engines.contains_key(&profile.id))
            })
            .or_else(|| self.config.profiles.first());
        if let Some(profile) = profile {
            let gpu_check = if self.active.is_some() {
                GpuCheck::Disabled
            } else if self.engines.contains_key(&profile.id) {
                GpuCheck::WarmProfile
            } else {
                GpuCheck::ColdStart
            };
            self.gate = self
                .monitor
                .gate(self.config, profile, &control, gpu_check)
                .await;
        } else {
            self.gate = Gate {
                ready: false,
                reason: "no_profiles".to_owned(),
            };
        }

        if control.stop_now {
            self.stop_requested = true;
            self.cancel().await;
        } else {
            self.check_deadlines().await;
        }
        if was_ready != self.gate.ready && !self.stop_requested {
            self.heartbeat();
        }
        self.unload_idle(&control).await;
        let status = AgentStatus {
            running: !self.stop_requested,
            scheduling_checks: Some(self.config.scheduling_checks),
            paused: control.paused,
            stopping: self.stop_requested,
            agent_id: Some(self.agent_id.to_owned()),
            active_attempt: self.active.as_ref().map(|attempt| attempt.id.clone()),
            active_profile: self
                .active
                .as_ref()
                .map(|attempt| attempt.profile_id.clone()),
            warm_profiles: warm_profiles(&self.engines, self.active.as_ref()),
            idle: self.gate.ready,
            reason: self.active.as_ref().map_or_else(
                || self.gate.reason.clone(),
                |attempt| {
                    attempt
                        .cancel_at
                        .as_ref()
                        .map_or_else(|| "busy".to_owned(), |(_, reason)| reason.clone())
                },
            ),
            updated_at_unix_ms: now_ms(),
        };
        let _ = self.paths.save_status(&status);
    }
    async fn check_deadlines(&mut self) {
        let Some(attempt) = self.active.as_mut() else {
            return;
        };
        let now = Instant::now();
        if now >= attempt.deadline
            || now.duration_since(attempt.last_renewal) >= Duration::from_secs(30)
        {
            self.cancel().await;
            return;
        }
        if matches!(self.gate.reason.as_str(), "user_active" | "paused") {
            if !attempt.running {
                self.cancel().await;
                return;
            }
            attempt
                .cancel_at
                .get_or_insert_with(|| (now + Duration::from_secs(30), self.gate.reason.clone()));
        }
        if let Some((at, reason)) = &attempt.cancel_at
            && now >= *at
        {
            let _ = attempt.cancel_tx.send(Some(reason.clone()));
        }
    }

    async fn unload_idle(&mut self, control: &Control) {
        if self.gate.reason == "user_active" || self.gate.reason == "paused" || control.stop_now {
            if self.active.is_none() {
                shutdown_engines(&mut self.engines).await;
            }
        } else if self.active.is_none() {
            let now = Instant::now();
            let expired: Vec<String> = self
                .engines
                .iter()
                .filter_map(|(id, engine)| {
                    let keep = self
                        .config
                        .profiles
                        .iter()
                        .find(|profile| profile.id == *id)
                        .is_some_and(|profile| {
                            now.duration_since(engine.last_used).as_secs()
                                < profile.unload_after_seconds
                        });
                    (!keep).then(|| id.clone())
                })
                .collect();
            for id in expired {
                if let Some(mut engine) = self.engines.remove(&id) {
                    engine.stop().await;
                }
            }
        }
    }
}

fn cancel_active_now(
    active: &mut Option<ActiveAttempt>,
    out: &mpsc::Sender<FromAgent>,
) -> Option<String> {
    let attempt = active.as_mut()?;
    if attempt.running {
        attempt.cancel_at = None;
        let _ = attempt.cancel_tx.send(Some("interrupted".to_owned()));
        return None;
    }
    let id = attempt.id.clone();
    let profile_id = attempt.profile_id.clone();
    let ready = attempt.ready;
    if let Some(task) = attempt.start_task.take() {
        task.abort();
    }
    *active = None;
    if ready {
        send_out(
            out,
            FromAgent::Interrupted {
                id,
                reason: "interrupted".to_owned(),
            },
        );
    } else {
        send_out(
            out,
            FromAgent::Reject {
                id,
                reason: "busy".to_owned(),
            },
        );
    }
    Some(profile_id)
}

fn scheduler_reason(reason: &str) -> String {
    match reason {
        "user_active" | "paused" | "stop_now" => reason.to_owned(),
        _ => "busy".to_owned(),
    }
}

fn send_out(out: &mpsc::Sender<FromAgent>, message: FromAgent) {
    let _ = out.try_send(message);
}

fn warm_profiles(
    engines: &HashMap<String, ManagedEngine>,
    active: Option<&ActiveAttempt>,
) -> Vec<String> {
    let mut ids: Vec<String> = engines.keys().cloned().collect();
    if let Some(attempt) = active.filter(|attempt| attempt.ready)
        && !ids.contains(&attempt.profile_id)
    {
        ids.push(attempt.profile_id.clone());
    }
    ids.sort();
    ids
}

async fn shutdown_engines(engines: &mut HashMap<String, ManagedEngine>) {
    for engine in engines.values_mut() {
        engine.stop().await;
    }
    engines.clear();
}

fn agent_name(config: &Config) -> String {
    config
        .name
        .clone()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "cfbrouter-agent".to_owned())
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_millis())
}
