use super::{Auth, now, token_key};
use crate::db::Db;
use anyhow::{Context, Result};
use redis::AsyncCommands;
use rusqlite::{OptionalExtension, params};

impl Auth {
    pub(super) async fn read_record(&self, key: &str) -> Result<Option<String>> {
        self.read_value(key, false).await
    }

    pub(super) async fn get_del(&self, key: &str) -> Result<Option<String>> {
        self.read_value(key, true).await
    }

    async fn read_value(&self, key: &str, consume: bool) -> Result<Option<String>> {
        match &self.inner.db {
            Db::Redis(db) => Ok(redis::cmd(if consume { "GETDEL" } else { "GET" })
                .arg(key)
                .query_async(&mut db.clone())
                .await?),
            Db::Sqlite(db) => {
                let key = key.to_owned();
                db.call(move |db| {
                    let query = if consume {
                        "DELETE FROM credentials WHERE key=? AND (expires IS NULL OR expires>unixepoch()) RETURNING value"
                    } else {
                        "SELECT value FROM credentials WHERE key=? AND (expires IS NULL OR expires>unixepoch())"
                    };
                    Ok(db.query_row(query, [key], |row| row.get(0)).optional()?)
                }).await
            }
        }
    }

    pub(super) async fn insert_record(&self, key: &str, value: &str, ttl: u64) -> Result<bool> {
        self.write_value(key, value, ttl, true).await
    }
    pub(super) async fn put_record(&self, key: &str, value: &str, ttl: u64) -> Result<()> {
        self.write_value(key, value, ttl.max(1), false).await?;
        Ok(())
    }
    async fn write_value(&self, key: &str, value: &str, ttl: u64, unique: bool) -> Result<bool> {
        match &self.inner.db {
            Db::Redis(db) => {
                let mut cmd = redis::cmd("SET");
                cmd.arg(key).arg(value);
                if unique {
                    cmd.arg("NX");
                }
                if ttl > 0 {
                    cmd.arg("EX").arg(ttl);
                }
                let result: Option<String> = cmd.query_async(&mut db.clone()).await?;
                Ok(result.is_some())
            }
            Db::Sqlite(db) => {
                let key = key.to_owned();
                let value = value.to_owned();
                db.call(move |db| {
                    let tx = db.transaction()?;
                    tx.execute("DELETE FROM credentials WHERE expires<=unixepoch()", [])?;
                    let changed = tx.execute("INSERT INTO credentials VALUES (?1,?2,unixepoch()+nullif(?3,0))
                        ON CONFLICT(key) DO UPDATE SET value=excluded.value, expires=excluded.expires WHERE NOT ?4",
                        params![key, value, ttl, unique])?;
                    tx.commit()?;
                    Ok(changed == 1)
                }).await
            }
        }
    }

    pub(super) async fn delete_record(&self, key: &str) -> Result<()> {
        self.remove(key).await?;
        Ok(())
    }

    pub(super) async fn remove(&self, key: &str) -> Result<bool> {
        match &self.inner.db {
            Db::Redis(db) => Ok(db.clone().del::<_, usize>(key).await? != 0),
            Db::Sqlite(db) => {
                let key = key.to_owned();
                db.call(
                    move |db| Ok(db.execute("DELETE FROM credentials WHERE key=?", [key])? != 0),
                )
                .await
            }
        }
    }

    // Redis needs a secondary index. SQLite can list token keys directly.
    pub(super) async fn index_record(&self, key: &str, id: &str) -> Result<()> {
        if let Db::Redis(db) = &self.inner.db {
            db.clone().sadd::<_, _, usize>(key, id).await?;
        }
        Ok(())
    }
    pub(super) async fn unindex_record(&self, key: &str, id: &str) -> Result<()> {
        if let Db::Redis(db) = &self.inner.db {
            db.clone().srem::<_, _, usize>(key, id).await?;
        }
        Ok(())
    }

    pub(super) async fn token_ids(&self) -> Result<Vec<String>> {
        match &self.inner.db {
            Db::Redis(db) => Ok(db.clone().smembers("cfbrouter:v1:tokens").await?),
            Db::Sqlite(db) => {
                db.call(|db| {
                    let prefix = token_key("");
                    let mut stmt = db.prepare(
                        "SELECT substr(key,length(?1)+1) FROM credentials WHERE key GLOB ?2",
                    )?;
                    let rows =
                        stmt.query_map(params![prefix, format!("{prefix}*")], |row| row.get(0))?;
                    Ok(rows.collect::<rusqlite::Result<_>>()?)
                })
                .await
            }
        }
    }
    pub(super) async fn reserve_device_flow(&self, digest: &str) -> Result<bool> {
        const SCRIPT: &str = r"
            local now = tonumber(ARGV[1])
            local member = ARGV[2]
            redis.call('ZREMRANGEBYSCORE', KEYS[2], '-inf', now - 60)
            if redis.call('ZCARD', KEYS[2]) >= 60 then
                return -1
            end
            redis.call('ZADD', KEYS[2], now, member)
            redis.call('EXPIRE', KEYS[2], 120)
            redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now)
            if redis.call('ZCARD', KEYS[1]) >= 1000 then
                return 0
            end
            redis.call('ZADD', KEYS[1], now + 3600, member)
            redis.call('EXPIRE', KEYS[1], 3600)
            return 1
        ";
        let Db::Redis(redis) = &self.inner.db else {
            let digest = digest.to_owned();
            return self.inner.db.sqlite()?.call(move |db| {
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute("DELETE FROM device_flows WHERE started<=unixepoch()-60 AND expires<=unixepoch()", [])?;
                let added = tx.execute("INSERT INTO device_flows(digest, started, expires)
                    SELECT ?1, unixepoch(), unixepoch()+3600
                    WHERE (SELECT count(*) FROM device_flows WHERE started>unixepoch()-60)<60
                    AND (SELECT count(*) FROM device_flows WHERE expires>unixepoch())<1000", [digest])?;
                tx.commit()?;
                Ok(added == 1)
            }).await;
        };
        let result: i64 = redis::cmd("EVAL")
            .arg(SCRIPT)
            .arg(2)
            .arg("cfbrouter:v1:device-active")
            .arg("cfbrouter:v1:device-start-rate")
            .arg(now())
            .arg(digest)
            .query_async(&mut redis.clone())
            .await
            .context("could not reserve device enrollment")?;
        Ok(result == 1)
    }

    pub(super) async fn release_device_flow(&self, digest: &str) -> Result<()> {
        let Db::Redis(redis) = &self.inner.db else {
            return self.set_device_flow_expiry(digest, 0).await;
        };
        let _: i64 = redis::cmd("ZREM")
            .arg("cfbrouter:v1:device-active")
            .arg(digest)
            .query_async(&mut redis.clone())
            .await
            .context("could not release device enrollment")?;
        Ok(())
    }

    pub(super) async fn set_device_flow_expiry(&self, digest: &str, expires_in: u64) -> Result<()> {
        let expiry = now() + i64::try_from(expires_in).context("invalid device flow expiry")?;
        let Db::Redis(redis) = &self.inner.db else {
            let digest = digest.to_owned();
            return self
                .inner
                .db
                .sqlite()?
                .call(move |db| {
                    db.execute(
                        "UPDATE device_flows SET expires=?1 WHERE digest=?2",
                        params![expiry, digest],
                    )?;
                    Ok(())
                })
                .await;
        };
        let _: i64 = redis::cmd("ZADD")
            .arg("cfbrouter:v1:device-active")
            .arg(expiry)
            .arg(digest)
            .query_async(&mut redis.clone())
            .await
            .context("could not set device flow expiry")?;
        Ok(())
    }
}
