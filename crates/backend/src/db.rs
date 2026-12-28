use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow};
use rand::{TryRngCore, rngs::OsRng};
use rusqlite::Connection;

#[derive(Clone)]
pub enum Db {
    Redis(redis::aio::ConnectionManager),
    Sqlite(Sqlite),
}

#[derive(Clone)]
pub struct Sqlite(Arc<Mutex<Connection>>);

impl Sqlite {
    pub async fn signing_key(&self) -> Result<Vec<u8>> {
        self.call(|db| {
            let mut secret = [0; 32];
            OsRng.try_fill_bytes(&mut secret)?;
            db.execute(
                "INSERT OR IGNORE INTO credentials(key,value) VALUES ('hmac-key', ?)",
                [secret.as_slice()],
            )?;
            Ok(db.query_row(
                "SELECT value FROM credentials WHERE key='hmac-key'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
    }

    pub async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let handle = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = handle.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
            f(&mut connection)
        })
        .await?
    }
}

impl Db {
    pub async fn open_sqlite(path: &Path) -> Result<Self> {
        let path = path.to_owned();
        let db = tokio::task::spawn_blocking(move || -> Result<Connection> {
            #[cfg(unix)]
            if path != Path::new(":memory:") {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(&path)?;
            }
            let db = Connection::open(path)?;
            db.busy_timeout(Duration::from_secs(5))?;
            db.execute_batch(
                "PRAGMA journal_mode=WAL;
                PRAGMA synchronous=FULL;
                PRAGMA foreign_keys=ON;
                CREATE TABLE IF NOT EXISTS credentials (
                    key TEXT PRIMARY KEY, value TEXT NOT NULL, expires INTEGER
                );
                CREATE INDEX IF NOT EXISTS expiry ON credentials(expires) WHERE expires IS NOT NULL;
                CREATE TABLE IF NOT EXISTS device_flows (
                    digest TEXT PRIMARY KEY, started INTEGER NOT NULL, expires INTEGER NOT NULL
                );",
            )?;
            Ok(db)
        })
        .await??;
        Ok(Self::Sqlite(Sqlite(Arc::new(Mutex::new(db)))))
    }
}

impl Db {
    pub fn sqlite(&self) -> Result<&Sqlite> {
        match self {
            Self::Sqlite(db) => Ok(db),
            Self::Redis(_) => anyhow::bail!("SQLite database required"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn database_key_is_stable_and_unique() -> Result<()> {
        let first = Db::open_sqlite(Path::new(":memory:")).await?;
        let second = Db::open_sqlite(Path::new(":memory:")).await?;
        let key = first.sqlite()?.signing_key().await?;
        assert_eq!(key.len(), 32);
        assert_eq!(key, first.sqlite()?.signing_key().await?);
        assert_ne!(key, second.sqlite()?.signing_key().await?);
        Ok(())
    }
}
