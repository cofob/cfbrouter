use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Binding {
    pub server_url: String,
    pub agent_id: String,
    pub credential: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct Control {
    pub paused: bool,
    pub stop_now: bool,
    #[serde(default)]
    pub while_active: bool,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct AgentStatus {
    pub running: bool,
    #[serde(default)]
    pub scheduling_checks: Option<bool>,
    pub paused: bool,
    pub stopping: bool,
    pub agent_id: Option<String>,
    pub active_attempt: Option<String>,
    #[serde(default)]
    pub active_attempts: Vec<String>,
    pub active_profile: Option<String>,
    pub warm_profiles: Vec<String>,
    pub idle: bool,
    pub reason: String,
    pub updated_at_unix_ms: u128,
}

impl AgentStatus {
    pub fn stopped(agent_id: Option<String>) -> Self {
        Self {
            running: false,
            scheduling_checks: None,
            paused: false,
            stopping: false,
            agent_id,
            active_attempt: None,
            active_attempts: Vec::new(),
            active_profile: None,
            warm_profiles: Vec::new(),
            idle: false,
            reason: "stopped".to_owned(),
            updated_at_unix_ms: now_ms(),
        }
    }
}

pub struct AgentLock {
    _file: File,
}

#[derive(Clone)]
pub struct Paths {
    pub dir: PathBuf,
    pub binding: PathBuf,
    pub control: PathBuf,
    pub status: PathBuf,
    pub lock: PathBuf,
}

impl Paths {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            binding: dir.join("binding.json"),
            control: dir.join("control.json"),
            status: dir.join("status.json"),
            lock: dir.join("agent.lock"),
            dir,
        }
    }

    pub fn ensure_dir(&self) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create state directory {}", self.dir.display()))?;
        set_private_dir(&self.dir)?;
        Ok(())
    }

    pub fn load_binding(&self) -> Result<Option<Binding>> {
        match fs::read(&self.binding) {
            Ok(data) => serde_json::from_slice(&data)
                .context("saved agent binding is invalid")
                .map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("could not read {}", self.binding.display()))
            }
        }
    }

    pub fn save_binding(&self, binding: &Binding) -> Result<()> {
        self.ensure_dir()?;
        let bytes = serde_json::to_vec(binding).context("could not encode agent binding")?;
        atomic_write(&self.binding, &bytes, 0o600)
            .with_context(|| format!("could not store binding in {}", self.binding.display()))
    }

    pub fn load_control(&self) -> Result<Control> {
        match fs::read(&self.control) {
            Ok(data) => serde_json::from_slice(&data).context("agent control state is invalid"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Control::default()),
            Err(error) => {
                Err(error).with_context(|| format!("could not read {}", self.control.display()))
            }
        }
    }

    pub fn save_control(&self, control: &Control) -> Result<()> {
        self.ensure_dir()?;
        let bytes = serde_json::to_vec(control).context("could not encode agent control state")?;
        atomic_write(&self.control, &bytes, 0o600)
            .with_context(|| format!("could not write {}", self.control.display()))
    }

    pub fn save_status(&self, status: &AgentStatus) -> Result<()> {
        self.ensure_dir()?;
        let bytes = serde_json::to_vec_pretty(status).context("could not encode agent status")?;
        atomic_write(&self.status, &bytes, 0o600)
            .with_context(|| format!("could not write {}", self.status.display()))
    }

    pub fn read_status(&self, agent_id: Option<String>) -> Result<AgentStatus> {
        match fs::read(&self.status) {
            Ok(data) => {
                let status: AgentStatus =
                    serde_json::from_slice(&data).context("agent status file is invalid")?;
                // A stopped daemon may have written this before logout or re-enrollment.
                if status.agent_id == agent_id {
                    Ok(status)
                } else {
                    Ok(AgentStatus::stopped(agent_id))
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(AgentStatus::stopped(agent_id))
            }
            Err(error) => {
                Err(error).with_context(|| format!("could not read {}", self.status.display()))
            }
        }
    }

    pub fn acquire_lock(&self) -> Result<AgentLock> {
        self.ensure_dir()?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lock)
            .with_context(|| format!("could not open {}", self.lock.display()))?;
        file.try_lock_exclusive()
            .context("another cfbrouter-agent process is already running")?;
        file.set_len(0)?;
        writeln!(file, "{}", std::process::id())?;
        file.sync_all()?;
        Ok(AgentLock { _file: file })
    }

    pub fn remove_binding(&self) -> Result<()> {
        match fs::remove_file(&self.binding) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("could not remove {}", self.binding.display()))
            }
        }
    }
}

pub(crate) fn atomic_write(path: &Path, contents: &[u8], unix_mode: u32) -> Result<()> {
    #[cfg(not(unix))]
    let _ = unix_mode;
    let temp_path = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(unix_mode);
    }
    let mut file = options.open(&temp_path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    fs::rename(&temp_path, path)?;
    set_private_file(path)?;
    Ok(())
}

fn set_private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn set_private_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis())
}
