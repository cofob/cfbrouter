mod admin;
mod api;
mod auth;
mod broker;
mod direct;
mod hub;
mod scheduler;
mod store;

use anyhow::{Context, Result, ensure};
use axum::{Router, extract::DefaultBodyLimit};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf, time::Duration};
use tokio::signal;

#[derive(Clone)]
struct App {
    store: store::Store,
    hub: hub::Hub,
    auth: auth::Auth,
    startup: Duration,
}

#[derive(Parser)]
struct Cli {
    #[arg(long, global = true, default_value = "/etc/cfbrouter/config.toml")]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Action,
}
#[derive(Subcommand)]
enum Action {
    Check,
    Serve,
    /// Create a single-use invitation on a trusted server console.
    Invite,
    /// Issue a scoped token for a local application owner.
    Issue {
        #[arg(long)]
        app_id: String,
        #[arg(long, value_delimiter = ',', required = true)]
        models: Vec<String>,
        #[arg(long, value_delimiter = ',', required = true)]
        inboxes: Vec<String>,
        #[arg(long, value_delimiter = ',', required = true)]
        scopes: Vec<String>,
    },
}
#[derive(Deserialize)]
struct Config {
    server: Server,
    storage: Storage,
    oidc: auth::OidcConfig,
    #[serde(default)]
    direct: Direct,
}
#[derive(Default, Deserialize)]
struct Direct {
    engine_start_timeout_seconds: Option<u64>,
}
#[derive(Deserialize)]
struct Server {
    public_url: String,
    listen: SocketAddr,
}
#[derive(Deserialize)]
struct Storage {
    #[serde(rename = "redis_url_file")]
    redis: PathBuf,
    rabbitmq_url_file: PathBuf,
    token_hmac_key_file: PathBuf,
}

fn secret(path: &PathBuf) -> Result<String> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    ensure!(!text.trim().is_empty(), "empty secret: {}", path.display());
    Ok(text.trim().to_owned())
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut term) = signal::unix::signal(signal::unix::SignalKind::terminate()) {
        tokio::select! {_=signal::ctrl_c()=>(),_=term.recv()=>()}
        return;
    }
    let _ = signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let cfg: Config = toml::from_str(&std::fs::read_to_string(&cli.config)?)?;
    let db = redis::Client::open(secret(&cfg.storage.redis)?)?
        .get_connection_manager()
        .await?;
    let amqp = secret(&cfg.storage.rabbitmq_url_file)?;
    let key = secret(&cfg.storage.token_hmac_key_file)?;
    ensure!(key.len() >= 32, "HMAC key must contain at least 32 bytes");
    let auth = auth::Auth::new(
        cfg.oidc,
        cfg.server.public_url,
        key.into_bytes(),
        db.clone(),
    )
    .await?;
    match cli.cmd {
        Action::Check => {
            broker::connect(&amqp).await?.close(200, "check").await?;
            println!("OK");
        }
        Action::Invite => println!("{}", auth.invite().await?),
        Action::Issue {
            app_id,
            models,
            inboxes,
            scopes,
        } => println!(
            "{}",
            auth.issue(auth::Access {
                app_id,
                scopes,
                models,
                inboxes
            })
            .await?
        ),
        Action::Serve => {
            let timeout = cfg.direct.engine_start_timeout_seconds.unwrap_or(60);
            ensure!(
                (1..=3600).contains(&timeout),
                "invalid engine start timeout"
            );
            let app = App {
                store: store::Store(db),
                hub: hub::Hub::default(),
                auth,
                startup: Duration::from_secs(timeout),
            };
            let routes = Router::new()
                .merge(api::routes())
                .merge(admin::routes(&app))
                .with_state(app.clone())
                .merge(auth::routes(app.auth.clone()))
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024));
            let listener = tokio::net::TcpListener::bind(cfg.server.listen).await?;
            tracing::info!("listening on {}", listener.local_addr()?);
            let bus = tokio::spawn(broker::run(amqp, app.store.clone()));
            let scheduler = tokio::spawn(scheduler::scheduler(app));
            tokio::select! {
                result=axum::serve(listener,routes).with_graceful_shutdown(shutdown())=>result?,
                _=bus=>anyhow::bail!("AMQP worker stopped"),
                _=scheduler=>anyhow::bail!("scheduler stopped"),
            }
        }
    }
    Ok(())
}
