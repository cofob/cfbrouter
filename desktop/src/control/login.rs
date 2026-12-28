use super::{
    Status, Update, agent, load_config, missing_agent, public_line, restart_if_bound,
    restore_pause, start_daemon, stop_daemon,
};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};
use url::{Host, Url};

pub(super) struct Login {
    child: Child,
    lines: Receiver<String>,
    errors: Receiver<String>,
    stderr: Vec<String>,
    pub(super) paused: bool,
    bound: bool,
}

pub(super) fn begin_login(
    server: &str,
    invitation: Option<&str>,
    child: &mut Option<Child>,
    login: &mut Option<Login>,
    state: &Status,
    tx: &Sender<Update>,
) -> std::io::Result<()> {
    if login.is_some() {
        let _ = tx.send(Update::Message("Login is already in progress".into()));
        return Ok(());
    }
    let configured = load_config()
        .ok()
        .and_then(|config| config["server_url"].as_str().map(str::to_owned));
    let server = match login_server(server, configured.as_deref()) {
        Ok(server) => server,
        Err(error) => {
            let _ = tx.send(Update::Message(error));
            let _ = tx.send(Update::Login(false));
            return Ok(());
        }
    };
    stop_daemon(child)?;
    match spawn_login(&server, invitation, state.paused, state.bound()) {
        Ok(job) => *login = Some(job),
        Err(error) => {
            restore_pause(state.paused);
            let _ = tx.send(Update::Message(error));
            let _ = tx.send(Update::Login(false));
            restart_if_bound(child, state.bound())?;
        }
    }
    Ok(())
}

fn spawn_login(
    server: &str,
    invitation: Option<&str>,
    paused: bool,
    bound: bool,
) -> Result<Login, String> {
    let mut command = agent().map_err(|_| missing_agent())?;
    command.args(["login", "--server", server]);
    if let Some(path) = invitation.filter(|path| !path.trim().is_empty()) {
        command.args(["--non-interactive", "--enrollment-file", path]);
    } else {
        command.arg("--json");
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start login".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read login output".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Could not read login errors".to_owned())?;
    let (line_tx, lines) = mpsc::channel();
    let (error_tx, errors) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = line_tx.send(line);
        }
    });
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = error_tx.send(line);
        }
    });
    Ok(Login {
        child,
        lines,
        errors,
        stderr: Vec::new(),
        paused,
        bound,
    })
}

pub(super) fn poll_login(
    login: &mut Option<Login>,
    child: &mut Option<Child>,
    tx: &Sender<Update>,
) {
    let Some(job) = login.as_mut() else {
        return;
    };
    drain_login(job, tx);
    let finished = match job.child.try_wait() {
        Ok(Some(status)) => Some(status.success()),
        Ok(None) => None,
        Err(_) => Some(false),
    };
    let Some(success) = finished else {
        return;
    };
    drain_login(job, tx);
    let paused = job.paused;
    let bound = job.bound;
    let stderr = std::mem::take(&mut job.stderr);
    *login = None;
    if success {
        let _ = start_daemon(child);
    } else {
        restore_pause(paused);
        let message = stderr
            .iter()
            .rev()
            .find_map(|line| public_line(line))
            .unwrap_or_else(|| "Login failed. Check the server URL and access rights.".into());
        let _ = tx.send(Update::Message(message));
        if bound {
            let _ = start_daemon(child);
        }
    }
    let _ = tx.send(Update::Login(success));
}

fn drain_login(job: &mut Login, tx: &Sender<Update>) {
    while let Ok(line) = job.lines.try_recv() {
        if let Some((url, code)) = device_code(&line) {
            let _ = tx.send(Update::Code(url, code));
        }
    }
    while let Ok(line) = job.errors.try_recv() {
        job.stderr.push(line);
    }
}

pub(super) fn cancel_login(login: &mut Option<Login>) {
    if let Some(mut job) = login.take() {
        let _ = job.child.kill();
        let _ = job.child.wait();
    }
}

fn login_server(requested: &str, configured: Option<&str>) -> Result<String, String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err("Enter a server URL".into());
    }
    let requested = normalize_server_url(requested)?;
    if let Some(configured) = configured.filter(|value| !value.trim().is_empty()) {
        let configured = normalize_server_url(configured)?;
        if configured != requested {
            return Err(
                "The server URL differs from Settings. Change the server URL in Settings first."
                    .into(),
            );
        }
    }
    Ok(requested)
}

fn normalize_server_url(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw.trim())
        .map_err(|_| "Server URL must include https:// or a loopback http:// URL".to_owned())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Server URL must not contain credentials, a query, or a fragment".into());
    }
    if !allowed_http_url(&url) {
        return Err(
            "Server URL must use HTTPS; HTTP is allowed only for loopback development".into(),
        );
    }
    Ok(url.origin().ascii_serialization())
}

fn device_code(line: &str) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(line).ok()?;
    let code = value["user_code"].as_str()?.trim();
    let url = value["verification_uri_complete"]
        .as_str()
        .or(value["verification_uri"].as_str())?
        .trim();
    if code.is_empty() || !allowed_verification_url(url) {
        return None;
    }
    Some((url.to_owned(), code.to_owned()))
}

fn allowed_verification_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    url.username().is_empty() && url.password().is_none() && allowed_http_url(&url)
}

fn allowed_http_url(url: &Url) -> bool {
    match url.scheme() {
        "https" => url.host().is_some(),
        "http" => is_loopback(url),
        _ => false,
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{allowed_verification_url, device_code, login_server, normalize_server_url};

    #[test]
    fn verification_urls_allow_https_and_loopback_http() {
        assert!(allowed_verification_url(
            "https://llm.example.org/auth/device?user_code=ABCD"
        ));
        assert!(allowed_verification_url(
            "http://127.0.0.1:8080/auth/device"
        ));
        assert!(allowed_verification_url(
            "http://localhost:8080/auth/device"
        ));
        assert!(allowed_verification_url("http://[::1]:8080/auth/device"));
        assert!(!allowed_verification_url(
            "http://llm.example.org/auth/device"
        ));
        assert!(!allowed_verification_url(
            "http://user:pass@127.0.0.1:8080/auth/device"
        ));
    }

    #[test]
    fn device_code_reads_json_login_output() {
        let line = r#"{"verification_uri":"http://127.0.0.1:8080/auth/device","verification_uri_complete":"http://[::1]:8080/auth/device?user_code=WXYZ","user_code":"WXYZ"}"#;
        assert_eq!(
            device_code(line),
            Some((
                "http://[::1]:8080/auth/device?user_code=WXYZ".into(),
                "WXYZ".into()
            ))
        );
    }

    #[test]
    fn login_rejects_a_server_that_differs_from_settings() {
        assert_eq!(
            normalize_server_url("https://llm.example.org/path").unwrap(),
            "https://llm.example.org"
        );
        assert_eq!(
            login_server("http://[::1]:8080", Some("http://[::1]:8080")).unwrap(),
            "http://[::1]:8080"
        );
        let error =
            login_server("https://other.example", Some("https://llm.example.org")).unwrap_err();
        assert!(error.contains("Change the server URL in Settings"));
        assert!(login_server("http://llm.example.org", None).is_err());
    }
}
