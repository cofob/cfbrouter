use super::Action;
use auto_launch::AutoLaunchBuilder;
use serde_json::Value;
use std::{
    env,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

pub enum Update {
    State(Status, bool),
    Message(String),
    Code(String, String),
    Login(bool),
    Quit,
}

fn agent() -> std::io::Result<Command> {
    let binary = format!("cfbrouter-agent{}", env::consts::EXE_SUFFIX);
    let mut cmd = Command::new(env::current_exe()?.with_file_name(binary));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}

fn login(server: &str, tx: &Sender<Update>) -> std::io::Result<bool> {
    let mut child = agent()?
        .args(["login", "--server", server, "--json"])
        .stdout(Stdio::piped())
        .spawn()?;
    let Some(out) = child.stdout.take() else {
        return Ok(false);
    };
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str::<Value>(&line)
            && let Some(code) = v["user_code"].as_str()
            && let Some(url) = v["verification_uri_complete"]
                .as_str()
                .or(v["verification_uri"].as_str())
            && (url.starts_with("https://") || url.starts_with("http://127.0.0.1:"))
        {
            let _ = tx.send(Update::Code(url.into(), code.into()));
        }
    }
    Ok(child.wait()?.success())
}

#[derive(Default)]
pub struct Status {
    pub bound: bool,
    pub paused: bool,
    pub label: String,
    pub warm: Vec<String>,
}

fn status() -> std::io::Result<Status> {
    let output = agent()?
        .args(["status", "--json"])
        .stdout(Stdio::piped())
        .output()?;
    let v: Value = serde_json::from_slice(&output.stdout)?;
    let label = if v["paused"] == true {
        "На паузе".into()
    } else if v["running"] != true {
        "Агент остановлен".into()
    } else if let Some(profile) = v["active_profile"].as_str() {
        format!("Обработка · {profile}")
    } else if v["idle"] == true {
        "Готов к работе".into()
    } else {
        match v["reason"].as_str() {
            Some("no_profiles") => "Добавьте профиль в agent.toml".into(),
            Some("user_active") => "Ожидание простоя ПК".into(),
            _ => "Проверка нагрузки CPU и GPU".into(),
        }
    };
    Ok(Status {
        bound: v["agent_id"].is_string(),
        paused: v["paused"] == true,
        label,
        warm: serde_json::from_value(v["warm_profiles"].clone()).unwrap_or_default(),
    })
}

fn start_daemon(child: &mut Option<Child>) -> std::io::Result<()> {
    if let Some(proc) = child
        && proc.try_wait()?.is_none()
    {
        return Ok(());
    }
    *child = Some(
        agent()?
            .args(["run", "--headless", "--non-interactive"])
            .spawn()?,
    );
    Ok(())
}

pub fn start(tx: Sender<Update>) -> Sender<Action> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        if worker(&receive, &tx).is_err() {
            let _ = tx.send(Update::Message(
                "Не удалось запустить cfbrouter-agent рядом с приложением".into(),
            ));
        }
    });
    send
}

fn worker(rx: &Receiver<Action>, tx: &Sender<Update>) -> std::io::Result<()> {
    let exe = env::current_exe()?;
    let auto = AutoLaunchBuilder::new()
        .set_app_name("cfbrouter")
        .set_app_path(&exe.to_string_lossy())
        .build()
        .ok();
    let mut child = None;
    start_daemon(&mut child)?;
    loop {
        let enabled = auto
            .as_ref()
            .and_then(|a| a.is_enabled().ok())
            .unwrap_or_default();
        let state = status().unwrap_or_else(|_| Status {
            label: "Проверьте конфигурацию агента".into(),
            ..Status::default()
        });
        let paused = state.paused;
        if tx.send(Update::State(state, enabled)).is_err() {
            break;
        }
        let action = match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(action) => action,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        };
        match action {
            Action::Login(url) => {
                let updates = tx.clone();
                thread::spawn(move || {
                    let success = login(&url, &updates).unwrap_or_default();
                    let _ = updates.send(Update::Login(success));
                });
            }
            Action::Autostart => {
                if auto
                    .as_ref()
                    .is_none_or(|a| (if enabled { a.disable() } else { a.enable() }).is_err())
                {
                    let _ = tx.send(Update::Message("Не удалось изменить автозапуск".into()));
                }
            }
            Action::Show => (),
            Action::Quit => {
                if let Some(mut process) = child.take()
                    && process.try_wait()?.is_none()
                {
                    agent()?.arg("stop-now").status()?;
                    process.wait()?;
                    if !paused {
                        agent()?.arg("resume").status()?;
                    }
                }
                let _ = tx.send(Update::Quit);
                break;
            }
            action => {
                let arg = match action {
                    Action::Pause => "pause",
                    Action::Stop => "stop-now",
                    _ => "resume",
                };
                if !agent()?.arg(arg).status()?.success() {
                    let _ = tx.send(Update::Message(
                        "Команда агента завершилась с ошибкой".into(),
                    ));
                } else if matches!(action, Action::Resume) {
                    start_daemon(&mut child)?;
                }
            }
        }
    }
    Ok(())
}
