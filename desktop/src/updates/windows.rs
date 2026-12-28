use super::{REPOSITORY, Schedule, copy_limited, provenance, selection};
use reqwest::blocking::Client;
use sigstore_verify::crypto::sha256_reader;
use std::{
    env,
    fs::{self, File},
    io::{self, Seek as _, Write},
    os::windows::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Storage::FileSystem::FILE_SHARE_READ, System::SystemInformation::GetSystemDirectoryW,
};

const RELEASES: &str = "https://api.github.com/repos/cofob/cfbrouter/releases?per_page=100";
const MIB: u64 = 1024 * 1024;

pub enum Command {
    Toggle,
    Check,
    Install(String),
}

pub enum Event {
    Enabled(bool),
    Available(String),
    Current,
    Installing,
    Message(String),
    Launched,
}

fn download(url: &str, output: &mut impl Write, limit: u64) -> io::Result<()> {
    let client = Client::builder()
        .user_agent("cfbrouter-desktop")
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(if limit > 8 * MIB { 300 } else { 30 }))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 4
                && matches!(
                    attempt.url().host_str(),
                    Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
                )
            {
                attempt.follow()
            } else {
                attempt.error("Unexpected release redirect")
            }
        }))
        .build()
        .map_err(io::Error::other)?;
    let response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(io::Error::other)?;
    copy_limited(response, output, limit)
}

fn check() -> io::Result<Option<(String, String)>> {
    let current = option_env!("CFBROUTER_VERSION")
        .filter(|v| !v.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    let mut json = Vec::new();
    download(RELEASES, &mut json, 8 * MIB)?;
    let releases: Vec<_> = serde_json::from_slice(&json)?;
    Ok(selection::select(current, &releases))
}

fn msiexec() -> io::Result<PathBuf> {
    let mut buffer = [0_u16; 260];
    // Use the OS directory, never PATH or the working directory.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), 260) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(io::Error::other("Windows system directory unavailable"));
    }
    let dir = String::from_utf16(&buffer[..len]).map_err(io::Error::other)?;
    Ok(PathBuf::from(dir).join("msiexec.exe"))
}

fn install(dir: &Path, tag: &str, url: &str) -> io::Result<File> {
    let base = format!("{REPOSITORY}/releases/download/{tag}");
    let mut bundle = Vec::new();
    download(&format!("{base}/cfbrouter.sigstore.json"), &mut bundle, MIB)?;
    let json = std::str::from_utf8(&bundle).map_err(io::Error::other)?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    download(url, &mut file, 256 * MIB)?;
    file.rewind()?;
    let digest = sha256_reader(&mut file)?;
    if !provenance::verified(tag, digest, json) {
        return Err(io::Error::other("Invalid release attestation"));
    }

    let path = dir.join("cfbrouter.msi");
    let _ = fs::remove_file(&path);
    drop(file.persist(&path)?);
    // Allow reads only. Recheck the file under this lock before handing it to Windows.
    let lock = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    if sha256_reader(&lock)? != digest {
        return Err(io::Error::other("Installer changed"));
    }
    std::process::Command::new(msiexec()?)
        .arg("/i")
        .arg(path)
        .spawn()?;
    Ok(lock)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn worker(rx: &Receiver<Command>, tx: &Sender<Event>, dir: &Path) {
    let mut schedule = Schedule::load(dir);
    let mut available = None;
    let _ = tx.send(Event::Enabled(schedule.enabled));
    loop {
        let action = match schedule.delay(now()) {
            Some(delay) => match rx.recv_timeout(delay) {
                Ok(command) => command,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => Command::Check,
            },
            None => match rx.recv() {
                Ok(command) => command,
                Err(_) => return,
            },
        };
        let approved = match action {
            Command::Toggle => {
                let next = Schedule {
                    enabled: !schedule.enabled,
                    ..schedule
                };
                if next.save(dir).is_ok() {
                    schedule = next;
                } else {
                    let _ = tx.send(Event::Message("Could not save update settings.".into()));
                }
                let _ = tx.send(Event::Enabled(schedule.enabled));
                continue;
            }
            Command::Check => {
                schedule.last_check = now();
                if schedule.enabled && schedule.save(dir).is_err() {
                    let _ = tx.send(Event::Message(
                        "Could not save the last update check.".into(),
                    ));
                    continue;
                }
                match check() {
                    Ok(Some((tag, url))) => {
                        let _ = tx.send(Event::Available(tag.clone()));
                        available = Some((tag, url));
                    }
                    Ok(None) => {
                        available = None;
                        let _ = tx.send(Event::Current);
                    }
                    Err(_) => {
                        let _ =
                            tx.send(Event::Message("Could not check GitHub for updates.".into()));
                    }
                }
                continue;
            }
            Command::Install(tag) => tag,
        };
        // A prompt may stay open past the next check. Consent only covers its tag.
        if let Some((tag, url)) = &available
            && tag == &approved
        {
            let _ = tx.send(Event::Installing);
            match install(dir, tag, url) {
                Ok(_lock) => {
                    let _ = tx.send(Event::Launched);
                    // Keep the verified file read-only until the desktop exits.
                    while rx.recv().is_ok() {}
                    return;
                }
                Err(_) => {
                    let _ = tx.send(Event::Message(
                        "Update failed. Could not download, verify or start the installer.".into(),
                    ));
                }
            }
        }
    }
}

#[must_use]
pub fn start() -> (Sender<Command>, Receiver<Event>) {
    let (commands, rx) = mpsc::channel();
    let (tx, events) = mpsc::channel();
    thread::spawn(move || {
        if let Some(local) = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            worker(&rx, &tx, &local.join("cfbrouter/updates"));
        } else {
            let _ = tx.send(Event::Message(
                "Windows application data folder unavailable.".into(),
            ));
        }
    });
    (commands, events)
}
