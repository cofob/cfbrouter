mod admin;
mod api;
mod auth;
mod broker;
mod db;
mod direct;
mod hub;
mod scheduler;
mod store;

use anyhow::{Context, Result, ensure};
use axum::{Router, extract::DefaultBodyLimit};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use std::{io::IsTerminal, net::SocketAddr, path::PathBuf, time::Duration};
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
    /// Print a salted Argon2id hash of the password read from stdin.
    HashPassword,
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
    #[serde(default)]
    storage: Storage,
    oidc: Option<auth::OidcConfig>,
    admin: Option<auth::PasswordConfig>,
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
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Storage {
    sqlite_path: Option<PathBuf>,
    redis_url_file: Option<PathBuf>,
    rabbitmq_url_file: Option<PathBuf>,
    token_hmac_key_file: Option<PathBuf>,
}

impl Storage {
    async fn connect(&self) -> Result<(db::Db, Option<String>, Vec<u8>)> {
        let key = self.token_hmac_key_file.as_ref().map(secret).transpose()?;
        match (&self.redis_url_file, &self.rabbitmq_url_file) {
            (None, None) => {
                let file = self
                    .sqlite_path
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("cfbrouter.sqlite3"));
                ensure!(
                    !file.as_os_str().is_empty() && file != std::path::Path::new(":memory:"),
                    "expected persistent SQLite file"
                );
                let db = db::Db::open_sqlite(&file)
                    .await
                    .with_context(|| format!("open {}", file.display()))?;
                let key = if let Some(key) = key {
                    key.into_bytes()
                } else {
                    db.sqlite()?.signing_key().await?
                };
                Ok((db, None, key))
            }
            (Some(redis), Some(amqp)) => {
                ensure!(
                    self.sqlite_path.is_none(),
                    "choose SQLite or Redis with RabbitMQ"
                );
                let key = key.context("token_hmac_key_file is required with Redis")?;
                let db = redis::Client::open(secret(redis)?)?
                    .get_connection_manager()
                    .await?;
                Ok((db::Db::Redis(db), Some(secret(amqp)?), key.into_bytes()))
            }
            _ => anyhow::bail!("configure both redis_url_file and rabbitmq_url_file or neither"),
        }
    }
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
    if matches!(cli.cmd, Action::HashPassword) {
        let line = if std::io::stdin().is_terminal() {
            rpassword::prompt_password("Administrator password: ")?
        } else {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            line
        };
        println!(
            "{}",
            auth::hash_password(line.trim_end_matches(['\r', '\n']))?
        );
        return Ok(());
    }
    let text = std::fs::read_to_string(&cli.config)
        .with_context(|| format!("read {}", cli.config.display()))?;
    let cfg: Config =
        toml::from_str(&text).map_err(|e| anyhow::anyhow!("invalid config: {}", e.message()))?;
    let (db, amqp, key) = cfg.storage.connect().await?;
    let auth = auth::Auth::new(cfg.oidc, cfg.admin, cfg.server.public_url, key, db.clone()).await?;
    match cli.cmd {
        Action::HashPassword => unreachable!(),
        Action::Check => {
            store::Store::new(db).await?;
            if let Some(amqp) = amqp {
                broker::connect(&amqp).await?.close(200, "check").await?;
            }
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
                store: store::Store::new(db).await?,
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
