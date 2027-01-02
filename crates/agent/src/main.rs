mod config;
mod discover;
mod engine;
mod host;
mod provider;
mod runtime;
mod storage;

use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use config::{Config, normalize_server_url};
use serde::{Deserialize, Serialize};
use storage::{Binding, Control, Paths};

#[derive(Debug, Parser)]
#[command(name = "cfbrouter-agent", about = "Run a cfbrouter inference agent")]
struct Cli {
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    #[arg(long, global = true, value_name = "URL")]
    server: Option<String>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    Login {
        #[arg(long)]
        non_interactive: bool,
        #[arg(long, value_name = "FILE")]
        enrollment_file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    Run {
        #[arg(long)]
        headless: bool,
        /// Skip idle and resource checks for this process.
        #[arg(long)]
        no_scheduling_checks: bool,
        /// Maximum concurrent requests across all profiles (1–32).
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=32))]
        max_parallelism: Option<u8>,
        #[arg(long)]
        non_interactive: bool,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Read settings as JSON, or validate and optionally save JSON from stdin.
    Settings {
        #[arg(long, required = true)]
        json: bool,
        #[arg(long, conflicts_with = "save")]
        check: bool,
        #[arg(long)]
        save: bool,
    },
    Pause,
    Resume {
        /// Accept jobs during user activity while keeping resource limits.
        #[arg(long)]
        while_active: bool,
        /// Accept jobs immediately, ignoring idle, CPU, GPU, RAM and VRAM limits.
        #[arg(long, conflicts_with = "while_active")]
        force: bool,
    },
    StopNow,
    Logout,
    /// List local Ollama and LM Studio engines without starting them.
    Discover {
        #[arg(long, required = true)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
struct DeviceFlowOutput<'a> {
    verification_uri: &'a str,
    verification_uri_complete: Option<&'a str>,
    user_code: &'a str,
}

#[derive(Debug, Deserialize)]
struct DeviceFlow {
    poll_token: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    user_code: String,
    interval: u64,
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct EnrollmentCredential {
    agent_id: String,
    credential: String,
}

#[tokio::main]
async fn main() {
    if let Err(error) = try_main().await {
        eprintln!("cfbrouter-agent: {error:#}");
        std::process::exit(1);
    }
}

async fn try_main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Settings { save, check, .. } => settings(cli.config, check, save),
        Commands::Discover { .. } => {
            let discovery = discover::discover().await?;
            println!("{}", serde_json::to_string(&discovery)?);
            Ok(())
        }
        _ => run(cli).await,
    }
}

fn settings(path: Option<PathBuf>, check: bool, save: bool) -> Result<()> {
    if !check && !save {
        let config = Config::load(path.as_ref())?;
        println!("{}", serde_json::to_string(&config)?);
        return Ok(());
    }

    let config: Config =
        serde_json::from_reader(std::io::stdin().lock()).context("invalid settings JSON")?;
    if save {
        config.save(path)
    } else {
        config.validate()
    }
}

fn print_status(paths: &Paths, config: &Config, json: bool) -> Result<()> {
    let binding = paths.load_binding()?;
    let status = paths.read_status(binding.map(|value| value.agent_id))?;
    let control = paths.load_control().unwrap_or_default();
    let checks = status.scheduling_checks.unwrap_or(config.scheduling_checks);
    if json {
        let mut status = status;
        status.paused = control.paused;
        status.stopping = control.stop_now;
        let mut value = serde_json::to_value(status)?;
        value["idle_policy"] = serde_json::to_value(config.idle_policy)?;
        value["while_active"] = control.while_active.into();
        value["force"] = control.force.into();
        value["scheduling_checks"] = checks.into();
        println!("{value}");
    } else {
        println!("running: {}", status.running);
        println!("paused: {}", control.paused);
        println!("while active: {}", control.while_active);
        println!("force: {}", control.force);
        println!("scheduling checks: {checks}");
        println!("reason: {}", status.reason);
        if let Some(profile) = status.active_profile {
            println!("profile: {profile}");
        }
        for attempt in status.active_attempts {
            println!("attempt: {attempt}");
        }
        println!("warm profiles: {}", status.warm_profiles.join(", "));
    }
    Ok(())
}

async fn run(cli: Cli) -> Result<()> {
    let config = Config::load(cli.config.as_ref())?;
    config.validate()?;
    let paths = Paths::new(config.state_dir());

    match cli.command {
        Commands::Login {
            non_interactive,
            enrollment_file,
            json,
        } => {
            login(
                &config,
                &paths,
                cli.server.as_deref(),
                non_interactive,
                enrollment_file.as_deref(),
                json,
            )
            .await
        }
        Commands::Run {
            headless: _,
            no_scheduling_checks,
            max_parallelism,
            non_interactive: _,
        } => {
            let mut config = config;
            if let Some(limit) = max_parallelism {
                config.max_parallelism = limit;
            }
            if no_scheduling_checks {
                config.scheduling_checks = false;
            }
            let binding = paths
                .load_binding()?
                .context("no saved agent binding; run `cfbrouter-agent login` first")?;
            let server_url = config
                .server_url(cli.server.as_deref(), Some(&binding.server_url))?
                .context("no server URL is available")?;
            runtime::run_agent(
                config,
                paths,
                server_url,
                binding.agent_id,
                binding.credential,
            )
            .await
        }
        Commands::Status { json } => print_status(&paths, &config, json),
        Commands::Settings { .. } | Commands::Discover { .. } => {
            unreachable!("handled before loading daemon config")
        }
        Commands::Pause => paths.save_control(&Control {
            paused: true,
            ..Control::default()
        }),
        Commands::Resume {
            while_active,
            force,
        } => paths.save_control(&Control {
            while_active,
            force,
            ..Control::default()
        }),
        Commands::StopNow => paths.save_control(&Control {
            paused: true,
            stop_now: true,
            ..Control::default()
        }),
        Commands::Logout => {
            paths.save_control(&Control {
                paused: true,
                stop_now: true,
                ..Control::default()
            })?;
            paths.remove_binding()
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn login(
    config: &Config,
    paths: &Paths,
    cli_server: Option<&str>,
    non_interactive: bool,
    enrollment_file: Option<&std::path::Path>,
    json_output: bool,
) -> Result<()> {
    paths.ensure_dir()?;
    let _lock = paths.acquire_lock()?;
    let bound_server = paths.load_binding()?.map(|binding| binding.server_url);
    let mut server_url = config.server_url(cli_server, None)?;
    if server_url.is_none() {
        if non_interactive || json_output || !std::io::stdin().is_terminal() {
            bail!("no server URL is configured; pass --server or set CFBROUTER_URL");
        }
        print!("Server URL: ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("could not read server URL")?;
        if line.trim().is_empty() {
            server_url = bound_server.clone();
        } else {
            server_url = Some(normalize_server_url(&line)?);
        }
    }
    let server_url = server_url
        .or(bound_server)
        .context("no server URL is available")?;
    let server_url = normalize_server_url(&server_url)?;
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("could not create enrollment HTTP client")?;
    let enrollment_url = format!("{server_url}/v1/agent/enrollment");

    let credential = if let Some(file) = enrollment_file {
        let invitation = tokio::fs::read_to_string(file).await.with_context(|| {
            format!(
                "could not read enrollment invitation file {}",
                file.display()
            )
        })?;
        let response = client
            .post(&enrollment_url)
            .json(&serde_json::json!({"invitation": invitation.trim()}))
            .send()
            .await
            .context("could not submit agent invitation")?;
        if !response.status().is_success() {
            bail!("agent invitation was rejected (HTTP {})", response.status());
        }
        response
            .json::<EnrollmentCredential>()
            .await
            .context("enrollment response did not contain agent credentials")?
    } else {
        if non_interactive && !json_output {
            bail!(
                "non-interactive login requires --enrollment-file; use `login --json` for device login"
            );
        }
        let response = client
            .post(&enrollment_url)
            .json(&serde_json::json!({}))
            .send()
            .await
            .context("could not start device enrollment")?;
        if !response.status().is_success() {
            bail!(
                "could not start device enrollment (HTTP {})",
                response.status()
            );
        }
        let flow: DeviceFlow = response
            .json()
            .await
            .context("device enrollment response was invalid")?;
        if json_output {
            let line = serde_json::to_string(&DeviceFlowOutput {
                verification_uri: &flow.verification_uri,
                verification_uri_complete: flow.verification_uri_complete.as_deref(),
                user_code: &flow.user_code,
            })?;
            println!("{line}");
            std::io::stdout().flush()?;
        } else {
            println!(
                "Open this URL to connect the agent: {}",
                flow.verification_uri
            );
            if let Some(url) = &flow.verification_uri_complete {
                println!("Complete verification URL: {url}");
            }
            println!("User code: {}", flow.user_code);
            println!("Waiting for approval...");
            std::io::stdout().flush()?;
        }
        let interval_seconds = flow.interval.clamp(1, 60);
        let expires_at =
            tokio::time::Instant::now() + std::time::Duration::from_secs(flow.expires_in);
        loop {
            if tokio::time::Instant::now() >= expires_at {
                bail!("device enrollment expired");
            }
            tokio::time::sleep(std::time::Duration::from_secs(interval_seconds)).await;
            let response = client
                .post(format!("{server_url}/v1/agent/enrollment/poll"))
                .json(&serde_json::json!({"poll_token": flow.poll_token}))
                .send()
                .await
                .context("could not poll device enrollment")?;
            if response.status() == reqwest::StatusCode::ACCEPTED {
                continue;
            }
            if response.status().is_success() {
                break response
                    .json::<EnrollmentCredential>()
                    .await
                    .context("approved enrollment response did not contain agent credentials")?;
            }
            bail!("device enrollment poll failed (HTTP {})", response.status());
        }
    };

    if credential.agent_id.trim().is_empty() || credential.credential.trim().is_empty() {
        bail!("enrollment response did not contain an agent ID and credential");
    }
    paths.save_binding(&Binding {
        server_url,
        agent_id: credential.agent_id.clone(),
        credential: credential.credential,
    })?;
    paths.save_control(&Control::default())?;
    eprintln!("Agent {} is connected.", credential.agent_id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn login_accepts_server_and_json_after_subcommand() {
        let cli = Cli::try_parse_from([
            "cfbrouter-agent",
            "login",
            "--server",
            "https://llm.example.org",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.server.as_deref(), Some("https://llm.example.org"));
        assert!(matches!(cli.command, Commands::Login { json: true, .. }));
    }

    #[test]
    fn unattended_login_requires_an_enrollment_file_option() {
        let cli = Cli::try_parse_from([
            "cfbrouter-agent",
            "--config",
            "/etc/cfbrouter/agent.toml",
            "login",
            "--non-interactive",
            "--enrollment-file",
            "/run/secrets/enrollment",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Login {
                non_interactive: true,
                enrollment_file: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn local_control_commands_are_available_without_a_gui() {
        for command in ["pause", "resume", "stop-now", "logout"] {
            assert!(Cli::try_parse_from(["cfbrouter-agent", command]).is_ok());
        }
        assert!(Cli::try_parse_from(["cfbrouter-agent", "status", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["cfbrouter-agent", "discover", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["cfbrouter-agent", "discover"]).is_err());
    }
}
