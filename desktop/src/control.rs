use super::Action;
use auto_launch::AutoLaunchBuilder;
use serde_json::Value;
use std::{
    env,
    io::Write,
    process::{Child, Command, Output, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};
mod login;
use login::{Login, begin_login, cancel_login, poll_login};

pub enum Update {
    State(Status, bool),
    Message(String),
    Code(String, String),
    Login(bool),
    FirstRun(Value, bool),
    Config(Value),
    Saved,
    Quit,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub paused: bool,
    pub force: Option<bool>,
    pub scheduling_checks: Option<bool>,
    pub while_active: Option<bool>,
    pub label: String,
    pub warm: Vec<String>,
    pub agent_id: String,
    pub active_attempt: String,
    pub reason: String,
    pub stopping: bool,
    pub running: bool,
}

impl Status {
    pub fn bound(&self) -> bool {
        !self.agent_id.is_empty()
    }
}

pub fn start(tx: Sender<Update>) -> Sender<Action> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        if worker(&receive, &tx).is_err() {
            let _ = tx.send(Update::Message(
                "Could not start cfbrouter-agent next to the desktop app".into(),
            ));
        }
    });
    send
}

fn worker(rx: &Receiver<Action>, tx: &Sender<Update>) -> std::io::Result<()> {
    let exe = env::current_exe()?;
    let exe_path = exe.to_string_lossy();
    let mut auto = AutoLaunchBuilder::new();
    auto.set_app_name("cfbrouter").set_app_path(&exe_path);
    #[cfg(target_os = "macos")]
    auto.set_use_launch_agent(true);
    let auto = auto.build().ok();
    let mut child = None;
    let mut login = None;
    let bound = status().bound();
    if bound {
        start_daemon(&mut child)?;
    }
    let initial = match load_config() {
        Ok(config) if config["profiles"].as_array().is_some_and(Vec::is_empty) => {
            Update::FirstRun(config, bound)
        }
        Ok(config) => Update::Config(config),
        Err(error) => Update::Message(error),
    };
    let _ = tx.send(initial);
    loop {
        poll_login(&mut login, &mut child, tx);
        let state = status();
        let enabled = auto
            .as_ref()
            .and_then(|launch| launch.is_enabled().ok())
            .unwrap_or_default();
        if tx.send(Update::State(state.clone(), enabled)).is_err() {
            cancel_login(&mut login);
            stop_daemon(&mut child)?;
            break;
        }
        let wait = if login.is_some() {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(1)
        };
        let action = match rx.recv_timeout(wait) {
            Ok(action) => action,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                cancel_login(&mut login);
                stop_daemon(&mut child)?;
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        };
        if handle(action, &mut child, &mut login, &state, auto.as_ref(), tx)? {
            break;
        }
    }
    Ok(())
}

fn handle(
    action: Action,
    child: &mut Option<Child>,
    login: &mut Option<Login>,
    state: &Status,
    auto: Option<&auto_launch::AutoLaunch>,
    tx: &Sender<Update>,
) -> std::io::Result<bool> {
    match action {
        Action::Show => {}
        Action::Settings => send_config(tx),
        Action::Autostart => toggle_autostart(auto, tx),
        Action::Login(server, invitation) => {
            begin_login(&server, invitation.as_deref(), child, login, state, tx)?;
        }
        Action::CancelLogin => {
            if let Some(job) = login.as_ref() {
                let paused = job.paused;
                cancel_login(login);
                restore_pause(paused);
                let _ = tx.send(Update::Message("Login cancelled".into()));
                let _ = tx.send(Update::Login(false));
                restart_if_bound(child, state.bound())?;
            }
        }
        Action::Logout => logout(child, login, tx)?,
        Action::Save(config) => save_config(&config, child, login, state, tx)?,
        Action::Quit => {
            let paused = login.as_ref().map_or(state.paused, |job| job.paused);
            cancel_login(login);
            stop_daemon(child)?;
            restore_pause(paused);
            let _ = tx.send(Update::Quit);
            return Ok(true);
        }
        Action::Pause
        | Action::Resume
        | Action::AcceptWhileActive
        | Action::Force
        | Action::Stop => {
            run_control(&action, child, tx)?;
        }
    }
    Ok(false)
}

fn run_control(
    action: &Action,
    child: &mut Option<Child>,
    tx: &Sender<Update>,
) -> std::io::Result<()> {
    let args: &[&str] = match action {
        Action::Pause => &["pause"],
        Action::Stop => &["stop-now"],
        Action::Force => &["resume", "--force"],
        Action::AcceptWhileActive => &["resume", "--while-active"],
        Action::Resume => &["resume"],
        _ => unreachable!(),
    };
    match invoke(args, None) {
        Ok(output) if output.status.success() => {
            if matches!(
                action,
                Action::Resume | Action::AcceptWhileActive | Action::Force
            ) {
                start_daemon(child)?;
            }
        }
        Ok(output) => send_error(tx, &output, "The agent command failed"),
        Err(error) => {
            let _ = tx.send(Update::Message(error));
        }
    }
    Ok(())
}

fn logout(
    child: &mut Option<Child>,
    login: &mut Option<Login>,
    tx: &Sender<Update>,
) -> std::io::Result<()> {
    cancel_login(login);
    stop_daemon(child)?;
    match invoke(&["logout"], None) {
        Ok(output) if output.status.success() => {
            let _ = tx.send(Update::Message("This PC is disconnected".into()));
        }
        Ok(output) => send_error(tx, &output, "Could not log out"),
        Err(error) => {
            let _ = tx.send(Update::Message(error));
        }
    }
    Ok(())
}

fn save_config(
    config: &Value,
    child: &mut Option<Child>,
    login: &mut Option<Login>,
    state: &Status,
    tx: &Sender<Update>,
) -> std::io::Result<()> {
    if login.is_some() {
        let _ = tx.send(Update::Message(
            "Finish or cancel login before saving settings".into(),
        ));
        return Ok(());
    }
    let Ok(payload) = serde_json::to_vec(config) else {
        let _ = tx.send(Update::Message("Settings JSON is invalid".into()));
        return Ok(());
    };
    if let Err(error) = check_settings(&payload) {
        let _ = tx.send(Update::Message(error));
        return Ok(());
    }
    stop_daemon(child)?;
    let saved = invoke(&["settings", "--json", "--save"], Some(&payload));
    restore_pause(state.paused);
    let bound = status().bound();
    restart_if_bound(child, bound)?;
    match saved {
        Ok(output) if output.status.success() => {
            let _ = tx.send(Update::Saved);
            send_config(tx);
        }
        Ok(output) => send_error(tx, &output, "Could not save settings"),
        Err(error) => {
            let _ = tx.send(Update::Message(error));
        }
    }
    Ok(())
}

fn check_settings(payload: &[u8]) -> Result<(), String> {
    match invoke(&["settings", "--json", "--check"], Some(payload)) {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(command_error(&output, "Settings are invalid")),
        Err(error) => Err(error),
    }
}

fn restore_pause(paused: bool) {
    let _ = invoke(&[if paused { "pause" } else { "resume" }], None);
}

fn restart_if_bound(child: &mut Option<Child>, bound: bool) -> std::io::Result<()> {
    if bound {
        start_daemon(child)?;
    }
    Ok(())
}

fn toggle_autostart(auto: Option<&auto_launch::AutoLaunch>, tx: &Sender<Update>) {
    let enabled = auto
        .and_then(|launch| launch.is_enabled().ok())
        .unwrap_or_default();
    if auto.is_none_or(|launch| {
        if enabled {
            launch.disable()
        } else {
            launch.enable()
        }
        .is_err()
    }) {
        let _ = tx.send(Update::Message("Could not change autostart".into()));
    }
}

fn send_config(tx: &Sender<Update>) {
    match load_config() {
        Ok(config) => {
            let _ = tx.send(Update::Config(config));
        }
        Err(error) => {
            let _ = tx.send(Update::Message(error));
        }
    }
}

pub(super) fn discover() -> Result<super::wizard::Catalog, String> {
    let output = invoke(&["discover", "--json"], None)?;
    if !output.status.success() {
        return Err(command_error(&output, "Could not discover local models"));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| "Could not read the agent's model list.".to_owned())
}

fn load_config() -> Result<Value, String> {
    let output = invoke(&["settings", "--json"], None)?;
    if !output.status.success() {
        return Err(command_error(&output, "Could not read agent settings"));
    }
    serde_json::from_slice(&output.stdout).map_err(|_| "Agent settings JSON is invalid".to_owned())
}

fn status() -> Status {
    let Ok(output) = invoke(&["status", "--json"], None) else {
        return Status {
            label: "Check the agent configuration".into(),
            ..Status::default()
        };
    };
    let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) else {
        return Status {
            label: "Check the agent configuration".into(),
            ..Status::default()
        };
    };
    Status {
        paused: value["paused"] == true,
        force: value["force"].as_bool(),
        scheduling_checks: value["scheduling_checks"].as_bool(),
        while_active: value["while_active"]
            .as_bool()
            .filter(|_| value["idle_policy"] == "user"),
        label: status_label(&value),
        warm: serde_json::from_value(value["warm_profiles"].clone()).unwrap_or_default(),
        agent_id: value["agent_id"].as_str().unwrap_or_default().to_owned(),
        active_attempt: value["active_attempt"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        reason: value["reason"].as_str().unwrap_or_default().to_owned(),
        stopping: value["stopping"] == true,
        running: value["running"] == true,
    }
}

fn status_label(value: &Value) -> String {
    if value["stopping"] == true && value["running"] == true {
        return "Stopping".into();
    }
    if value["paused"] == true {
        return "Paused".into();
    }
    if value["running"] != true {
        return "Agent stopped".into();
    }
    if let Some(attempts) = value["active_attempts"].as_array()
        && attempts.len() > 1
    {
        return format!("Working · {} requests", attempts.len());
    }
    if let Some(profile) = value["active_profile"].as_str() {
        return format!("Working · {profile}");
    }
    if value["idle"] == true {
        return "Ready".into();
    }
    match value["reason"].as_str() {
        Some("no_profiles") => "Add a model profile in Settings".into(),
        Some("user_active") => "Waiting for the PC to become idle".into(),
        Some("host_load") => "Waiting for CPU, GPU, or memory load to drop".into(),
        Some("paused") => "Paused".into(),
        Some("stop_now") => "Stopped".into(),
        Some("busy") => "Busy".into(),
        Some("stopped") => "Agent stopped".into(),
        _ => "Checking CPU and GPU load".into(),
    }
}

fn start_daemon(child: &mut Option<Child>) -> std::io::Result<()> {
    if let Some(process) = child
        && process.try_wait()?.is_none()
    {
        return Ok(());
    }
    let mut command = agent()?;
    command.args(["run", "--headless", "--non-interactive"]);
    *child = Some(command.spawn()?);
    Ok(())
}

fn stop_daemon(child: &mut Option<Child>) -> std::io::Result<()> {
    let Some(mut process) = child.take() else {
        return Ok(());
    };
    if process.try_wait()?.is_some() {
        return Ok(());
    }
    let _ = invoke(&["stop-now"], None);
    let deadline = Instant::now() + stop_timeout();
    loop {
        if process.try_wait()?.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = process.kill();
            process.wait()?;
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn stop_timeout() -> Duration {
    let profiles = load_config()
        .ok()
        .and_then(|config| config["profiles"].as_array().map(Vec::len))
        .unwrap_or(1)
        .max(1);
    Duration::from_secs(15 + 120 * u64::try_from(profiles).unwrap_or(1))
}

fn invoke(args: &[&str], input: Option<&[u8]>) -> Result<Output, String> {
    let mut command = agent().map_err(|_| missing_agent())?;
    command.args(args);
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut process = command
        .spawn()
        .map_err(|_| "Could not start cfbrouter-agent".to_owned())?;
    if let Some(bytes) = input {
        let mut stdin = process
            .stdin
            .take()
            .ok_or_else(|| "Could not write agent settings".to_owned())?;
        stdin
            .write_all(bytes)
            .map_err(|_| "Could not write agent settings".to_owned())?;
    }
    process
        .wait_with_output()
        .map_err(|_| "cfbrouter-agent did not finish".to_owned())
}

fn agent() -> std::io::Result<Command> {
    let binary = format!("cfbrouter-agent{}", env::consts::EXE_SUFFIX);
    let mut command = Command::new(env::current_exe()?.with_file_name(binary));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

fn send_error(tx: &Sender<Update>, output: &Output, fallback: &str) {
    let _ = tx.send(Update::Message(command_error(output, fallback)));
}

fn command_error(output: &Output, fallback: &str) -> String {
    stderr_text(&output.stderr)
        .or_else(|| stderr_text(&output.stdout))
        .unwrap_or_else(|| fallback.to_owned())
}

fn stderr_text(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .rev()
        .find_map(public_line)
}

fn public_line(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let line = line.strip_prefix("cfbrouter-agent: ").unwrap_or(line);
    let lowered = line.to_ascii_lowercase();
    if lowered.contains("poll_token")
        || lowered.contains("\"credential\"")
        || lowered.contains("password=")
        || lowered.contains("secret=")
    {
        return Some("The agent command failed. Check the configuration and try again.".into());
    }
    Some(line.chars().take(240).collect())
}

fn missing_agent() -> String {
    "Could not find cfbrouter-agent next to the desktop app".into()
}
