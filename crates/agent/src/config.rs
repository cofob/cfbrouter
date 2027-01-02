use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub server_url: Option<String>,
    pub idle_policy: IdlePolicy,
    pub scheduling_checks: bool,
    pub max_parallelism: u8,
    pub name: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub user_idle_minutes: u64,
    pub cpu_limit_percent: f32,
    pub gpu_limit_percent: f32,
    pub sample_window_seconds: u64,
    pub min_system_memory_mb: u64,
    pub profiles: Vec<ProfileConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_url: None,
            idle_policy: IdlePolicy::User,
            scheduling_checks: true,
            max_parallelism: 1,
            name: None,
            state_dir: None,
            user_idle_minutes: 15,
            cpu_limit_percent: 20.0,
            gpu_limit_percent: 10.0,
            sample_window_seconds: 60,
            min_system_memory_mb: 1024,
            profiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum IdlePolicy {
    #[default]
    User,
    Dedicated,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[default]
    Custom,
    Ollama,
    LmStudio,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileConfig {
    pub id: String,
    pub provider: ProviderKind,
    pub model: String,
    pub operation: String,
    pub resource_group: String,
    pub streaming: bool,
    pub base_url: String,
    pub path: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub stop_command: Option<String>,
    pub stop_args: Vec<String>,
    pub stop_timeout_seconds: u64,
    pub env: BTreeMap<String, String>,
    pub working_directory: Option<PathBuf>,
    pub readiness_path: String,
    pub startup_timeout_seconds: u64,
    pub unload_after_seconds: u64,
    pub min_vram_mb: u64,
    pub min_system_memory_mb: u64,
    pub requires_gpu: bool,
    pub local_bearer_token_file: Option<PathBuf>,
    pub inherit_output: bool,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            provider: ProviderKind::Custom,
            model: String::new(),
            operation: String::new(),
            resource_group: String::new(),
            streaming: false,
            base_url: String::new(),
            path: None,
            command: String::new(),
            args: Vec::new(),
            stop_command: None,
            stop_args: Vec::new(),
            stop_timeout_seconds: 10,
            env: BTreeMap::new(),
            working_directory: None,
            readiness_path: "/health".to_owned(),
            startup_timeout_seconds: 60,
            unload_after_seconds: 300,
            min_vram_mb: 0,
            min_system_memory_mb: 1024,
            requires_gpu: true,
            local_bearer_token_file: None,
            inherit_output: false,
        }
    }
}

impl Config {
    pub fn load(path: Option<&PathBuf>) -> Result<Self> {
        let path = path.cloned().or_else(default_config_path);
        let Some(path) = path else {
            return Ok(Self::default());
        };
        match std::fs::read_to_string(&path) {
            Ok(contents) => toml::from_str(&contents)
                .with_context(|| format!("could not parse agent config {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
        }
    }

    pub fn save(&self, path: Option<PathBuf>) -> Result<()> {
        self.validate()?;
        let path = path
            .or_else(default_config_path)
            .context("no config directory available; use --config")?;
        let contents = toml::to_string_pretty(self)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::storage::atomic_write(&path, contents.as_bytes(), 0o600)
            .with_context(|| format!("could not write {}", path.display()))
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(server_url) = &self.server_url {
            normalize_server_url(server_url)?;
        }
        if !(1..=cfbrouter_protocol::MAX_PARALLELISM).contains(&self.max_parallelism) {
            bail!(
                "max_parallelism must be between 1 and {}",
                cfbrouter_protocol::MAX_PARALLELISM
            );
        }
        if self.user_idle_minutes == 0 {
            bail!("user_idle_minutes must be at least one");
        }
        if self.sample_window_seconds == 0 {
            bail!("sample_window_seconds must be at least one");
        }
        if !self.cpu_limit_percent.is_finite()
            || !(0.0..=100.0).contains(&self.cpu_limit_percent)
            || !self.gpu_limit_percent.is_finite()
            || !(0.0..=100.0).contains(&self.gpu_limit_percent)
        {
            bail!("CPU and GPU limits must be between 0 and 100 percent");
        }

        let mut ids = std::collections::BTreeSet::new();
        for profile in &self.profiles {
            for (name, value) in [
                ("id", &profile.id),
                ("model", &profile.model),
                ("operation", &profile.operation),
                ("resource_group", &profile.resource_group),
            ] {
                if value.trim().is_empty() {
                    bail!("profile {} has an empty {name}", profile.id);
                }
            }
            if !ids.insert(profile.id.as_str()) {
                bail!("duplicate profile id {}", profile.id);
            }
            validate_local_url(&profile.base_url, "profile base_url")?;
            if profile.provider == ProviderKind::Custom && profile.command.trim().is_empty() {
                bail!("profile {} has an empty command", profile.id);
            }
            if profile.provider != ProviderKind::Custom
                && !matches!(
                    profile.operation.as_str(),
                    "chat.completions" | "embeddings"
                )
            {
                bail!(
                    "profile {} uses an operation that is not supported by its local provider",
                    profile.id
                );
            }
            #[cfg(not(target_os = "macos"))]
            if profile.provider == ProviderKind::LmStudio {
                bail!("LM Studio profiles are supported on macOS only");
            }
            if profile.startup_timeout_seconds == 0 {
                bail!(
                    "profile {} startup timeout must be at least one second",
                    profile.id
                );
            }
            if profile.stop_timeout_seconds == 0 || profile.stop_timeout_seconds > 120 {
                bail!(
                    "profile {} stop timeout must be between 1 and 120 seconds",
                    profile.id
                );
            }
            if profile
                .stop_command
                .as_ref()
                .is_some_and(|command| command.trim().is_empty())
            {
                bail!("profile {} stop_command must not be empty", profile.id);
            }
            if profile.stop_command.is_none() && !profile.stop_args.is_empty() {
                bail!("profile {} has stop_args without stop_command", profile.id);
            }
            if profile.readiness_path.is_empty() || !profile.readiness_path.starts_with('/') {
                bail!("profile {} readiness_path must start with /", profile.id);
            }
            if let Some(path) = &profile.path
                && (path.is_empty() || !path.starts_with('/'))
            {
                bail!("profile {} path must start with /", profile.id);
            }
            if profile.path.is_none()
                && !matches!(
                    profile.operation.as_str(),
                    "chat.completions" | "embeddings"
                )
            {
                bail!(
                    "profile {} uses an unsupported operation without a custom path",
                    profile.id
                );
            }
        }
        Ok(())
    }

    pub fn state_dir(&self) -> PathBuf {
        self.state_dir.clone().unwrap_or_else(default_state_dir)
    }

    pub fn server_url(
        &self,
        cli_server: Option<&str>,
        bound_server: Option<&str>,
    ) -> Result<Option<String>> {
        let environment = std::env::var("CFBROUTER_URL").ok();
        self.resolve_server_url(cli_server, environment.as_deref(), bound_server)
    }

    fn resolve_server_url(
        &self,
        cli_server: Option<&str>,
        environment: Option<&str>,
        bound_server: Option<&str>,
    ) -> Result<Option<String>> {
        let candidate = cli_server
            .map(str::to_owned)
            .or_else(|| environment.map(str::to_owned))
            .or_else(|| self.server_url.clone())
            .or_else(|| bound_server.map(str::to_owned));
        let Some(candidate) = candidate else {
            return Ok(None);
        };
        let normalized = normalize_server_url(&candidate)?;
        if let Some(bound_server) = bound_server {
            let bound = normalize_server_url(bound_server)?;
            if bound != normalized {
                bail!(
                    "configured server differs from the saved binding; run login to bind this server"
                );
            }
        }
        Ok(Some(normalized))
    }
}

pub fn normalize_server_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw.trim())
        .context("server URL must include https:// or a loopback http:// URL")?;
    validate_transport(&url, "server")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("server URL must not contain credentials, a query, or a fragment");
    }
    Ok(url.origin().ascii_serialization())
}

pub fn validate_local_url(raw: &str, label: &str) -> Result<()> {
    let url = Url::parse(raw).with_context(|| format!("{label} must be an absolute URL"))?;
    validate_transport(&url, label)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("{label} must not contain credentials, a query, or a fragment");
    }
    Ok(())
}

fn validate_transport(url: &Url, label: &str) -> Result<()> {
    let secure = url.scheme() == "https";
    let local_http = url.scheme() == "http" && is_loopback_host(url.host_str());
    if !secure && !local_http {
        bail!("{label} must use HTTPS; HTTP is allowed only for loopback development");
    }
    if url.host_str().is_none() {
        bail!("{label} URL must have a host");
    }
    Ok(())
}

fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

pub fn endpoint(base: &str, path: &str) -> Result<Url> {
    let mut url = Url::parse(base).context("invalid server URL")?;
    if url.scheme() == "http" {
        url.set_scheme("ws")
            .map_err(|()| anyhow::anyhow!("could not create WebSocket URL"))?;
    } else if url.scheme() == "https" {
        url.set_scheme("wss")
            .map_err(|()| anyhow::anyhow!("could not create WebSocket URL"))?;
    }
    url.set_path(path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn default_config_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(path).join("cfbrouter/agent.toml"));
    }
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("APPDATA") {
        return Some(PathBuf::from(path).join("cfbrouter/agent.toml"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return Some(macos_config_path(std::path::Path::new(&home)));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/cfbrouter/agent.toml"))
}

fn default_state_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(path).join("cfbrouter");
    }
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(path).join("cfbrouter/state");
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return macos_state_dir(std::path::Path::new(&home));
    }
    std::env::var_os("HOME").map_or_else(
        || PathBuf::from(".cfbrouter"),
        |home| PathBuf::from(home).join(".local/state/cfbrouter"),
    )
}

#[cfg(any(target_os = "macos", test))]
fn macos_config_path(home: &std::path::Path) -> PathBuf {
    home.join("Library/Application Support/cfbrouter/agent.toml")
}

#[cfg(any(target_os = "macos", test))]
fn macos_state_dir(home: &std::path::Path) -> PathBuf {
    home.join("Library/Application Support/cfbrouter/state")
}

#[cfg(test)]
mod tests {
    use super::{
        Config, ProfileConfig, ProviderKind, endpoint, macos_config_path, macos_state_dir,
        normalize_server_url,
    };

    fn valid_profile() -> ProfileConfig {
        ProfileConfig {
            id: "local-chat".to_owned(),
            model: "local-model".to_owned(),
            operation: "chat.completions".to_owned(),
            resource_group: "cpu".to_owned(),
            base_url: "http://127.0.0.1:8000".to_owned(),
            command: "python3".to_owned(),
            requires_gpu: false,
            ..ProfileConfig::default()
        }
    }

    #[test]
    fn server_url_precedence_is_cli_then_environment_then_config_then_binding() {
        let config = Config {
            server_url: Some("https://config.example".to_owned()),
            ..Config::default()
        };
        let resolved = config
            .resolve_server_url(
                Some("http://127.0.0.1:8080"),
                Some("https://environment.example"),
                Some("http://127.0.0.1:8080"),
            )
            .unwrap();
        assert_eq!(resolved.as_deref(), Some("http://127.0.0.1:8080"));

        let resolved = config
            .resolve_server_url(None, Some("https://environment.example"), None)
            .unwrap();
        assert_eq!(resolved.as_deref(), Some("https://environment.example"));
        assert_eq!(
            config
                .resolve_server_url(None, None, None)
                .unwrap()
                .as_deref(),
            Some("https://config.example")
        );
        let no_config = Config::default();
        assert_eq!(
            no_config
                .resolve_server_url(None, None, Some("https://bound.example"))
                .unwrap()
                .as_deref(),
            Some("https://bound.example")
        );
    }

    #[test]
    fn saved_binding_blocks_sending_credentials_to_another_server() {
        let config = Config::default();
        let error = config
            .resolve_server_url(
                Some("https://other.example"),
                None,
                Some("https://bound.example"),
            )
            .unwrap_err();
        assert!(error.to_string().contains("differs from the saved binding"));
    }

    #[test]
    fn server_transport_allows_https_and_loopback_http_only() {
        assert_eq!(
            normalize_server_url("https://llm.example.org/path").unwrap(),
            "https://llm.example.org"
        );
        assert_eq!(
            normalize_server_url("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            normalize_server_url("http://[::1]:8080").unwrap(),
            "http://[::1]:8080"
        );
        assert!(normalize_server_url("http://llm.example.org").is_err());
        assert!(normalize_server_url("wss://llm.example.org").is_err());
    }

    #[test]
    fn websocket_endpoint_uses_secure_or_loopback_scheme() {
        assert_eq!(
            endpoint("https://llm.example.org", "/v1/agent")
                .unwrap()
                .as_str(),
            "wss://llm.example.org/v1/agent"
        );
        assert_eq!(
            endpoint("http://127.0.0.1:8080", "/v1/agent")
                .unwrap()
                .as_str(),
            "ws://127.0.0.1:8080/v1/agent"
        );
    }

    #[test]
    fn macos_defaults_use_application_support() {
        let home = std::path::Path::new("/Users/test");
        assert_eq!(
            macos_config_path(home),
            home.join("Library/Application Support/cfbrouter/agent.toml")
        );
        assert_eq!(
            macos_state_dir(home),
            home.join("Library/Application Support/cfbrouter/state")
        );
    }

    #[test]
    fn profile_stop_command_configuration_is_validated() {
        let valid = Config {
            profiles: vec![ProfileConfig {
                stop_command: Some("engine-control".to_owned()),
                stop_args: vec!["stop".to_owned()],
                ..valid_profile()
            }],
            ..Config::default()
        };
        assert!(valid.validate().is_ok());

        let args_without_command = Config {
            profiles: vec![ProfileConfig {
                stop_args: vec!["stop".to_owned()],
                ..valid_profile()
            }],
            ..Config::default()
        };
        assert!(args_without_command.validate().is_err());
        let empty_command = Config {
            profiles: vec![ProfileConfig {
                stop_command: Some("  ".to_owned()),
                ..valid_profile()
            }],
            ..Config::default()
        };
        assert!(empty_command.validate().is_err());
        let too_long = Config {
            profiles: vec![ProfileConfig {
                stop_timeout_seconds: 121,
                ..valid_profile()
            }],
            ..Config::default()
        };
        assert!(too_long.validate().is_err());
    }

    #[test]
    fn local_provider_profiles_do_not_require_a_custom_command() {
        let profile = ProfileConfig {
            id: "ollama-chat".to_owned(),
            provider: ProviderKind::Ollama,
            model: "llama3.2".to_owned(),
            operation: "chat.completions".to_owned(),
            resource_group: "gpu".to_owned(),
            base_url: "http://127.0.0.1:11434".to_owned(),
            readiness_path: "/api/tags".to_owned(),
            ..ProfileConfig::default()
        };
        assert!(
            Config {
                profiles: vec![profile],
                ..Config::default()
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn custom_provider_remains_the_default_and_requires_its_command() {
        let profile: ProfileConfig = toml::from_str(
            r#"
                id = "custom-chat"
                model = "test-model"
                operation = "chat.completions"
                resource_group = "gpu"
                base_url = "http://127.0.0.1:8000"
            "#,
        )
        .unwrap();
        assert_eq!(profile.provider, ProviderKind::Custom);
        assert!(
            Config {
                profiles: vec![profile],
                ..Config::default()
            }
            .validate()
            .is_err()
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn lm_studio_profiles_are_rejected_outside_macos() {
        let profile = ProfileConfig {
            id: "lm-studio".to_owned(),
            provider: ProviderKind::LmStudio,
            model: "publisher/model".to_owned(),
            operation: "chat.completions".to_owned(),
            resource_group: "gpu".to_owned(),
            base_url: "http://127.0.0.1:1234".to_owned(),
            ..ProfileConfig::default()
        };
        let error = Config {
            profiles: vec![profile],
            ..Config::default()
        }
        .validate()
        .unwrap_err();
        assert!(error.to_string().contains("macOS only"));
    }
}
