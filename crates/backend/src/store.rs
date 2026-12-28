//! Persist queue state in SQLite or Redis. AMQP messages carry references only.
use crate::db::Db;
use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use redis::{AsyncCommands, Script};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
mod sqlite;

const TTL: i64 = 7 * 86400;
pub const ACTIVE: &str = "cfb:active";
pub const OUTBOX: &str = "cfb:outbox";
pub const HISTORY: &str = "cfb:history";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub request_id: Uuid,
    pub thread_id: Uuid,
    pub app_id: String,
    pub reply_to: String,
    pub operation: String,
    pub model: String,
    pub process_before: DateTime<Utc>,
    pub accepted_at: DateTime<Utc>,
    pub attempts: u32,
    pub status: String,
    pub fingerprint: String,
    pub generation: Uuid,
    pub attempt_id: Option<String>,
    pub lease_until: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub retry_after: Option<DateTime<Utc>>,
    pub failures: u32,
    pub sequence: u64,
}

pub fn key(app: &str, id: Uuid) -> String {
    format!("cfb:job:{}:{app}:{id}", app.len())
}
pub fn inbox(app: &str, name: &str) -> String {
    format!("cfb:inbox:{}:{app}:{name}", app.len())
}
impl Job {
    pub fn key(&self) -> String {
        key(&self.app_id, self.request_id)
    }
    pub fn status(&self) -> Value {
        let mut v = json!({"request_id":self.request_id,"status":self.status,"accepted_at":self.accepted_at,"attempts":self.attempts,"process_before":self.process_before});
        if let Some(reason) = &self.reason {
            v["reason"] = json!(reason);
        }
        v
    }
    pub fn finish(&mut self, status: &str, reason: Option<&str>) {
        self.status = status.into();
        self.reason = reason.map(str::to_owned);
        self.finished_at = Some(Utc::now());
        self.lease_until = None;
    }
    pub fn retry(&mut self, reason: &str, charge: bool) {
        if charge {
            self.failures += 1;
        }
        if self.failures >= 3 {
            self.finish("failed", Some(reason));
        } else {
            self.status = "queued".into();
            self.reason = Some(reason.into());
            self.retry_after = Some(Utc::now() + TimeDelta::seconds(1_i64 << self.failures));
            self.lease_until = None;
            self.attempt_id = None;
        }
    }
    pub fn result(&self, body: &str) -> Result<Value> {
        let finished = self.finished_at.context("missing result timestamp")?;
        let mut r = json!({"request_id":self.request_id,"thread_id":self.thread_id,"operation":self.operation,
            "status":self.status,"finished_at":finished,"expires_at":finished+TimeDelta::seconds(TTL)});
        if self.status == "succeeded" {
            r["response"] = serde_json::from_str(body)?;
        } else {
            r["error"] = json!({"message":self.reason.as_deref().unwrap_or(&self.status),"type":"job_error","code":self.status,"param":null});
        }
        Ok(r)
    }
}

#[derive(Clone)]
pub struct Store(pub Db);
impl Store {
    pub async fn new(db: Db) -> Result<Self> {
        if let Db::Sqlite(sqlite) = &db {
            sqlite::init(sqlite).await?;
        }
        Ok(Self(db))
    }

    pub fn redis(&self) -> Result<redis::aio::ConnectionManager> {
        match &self.0 {
            Db::Redis(db) => Ok(db.clone()),
            Db::Sqlite(_) => anyhow::bail!("AMQP requires Redis"),
        }
    }

    pub async fn stats(&self) -> Result<std::collections::HashMap<String, u64>> {
        match &self.0 {
            Db::Sqlite(db) => sqlite::stats(db).await,
            Db::Redis(db) => Ok(db.clone().hgetall("cfb:stats").await?),
        }
    }
    pub async fn increment_stat(&self, name: &'static str) -> Result<()> {
        match &self.0 {
            Db::Sqlite(db) => sqlite::increment(db, name).await?,
            Db::Redis(db) => {
                db.clone()
                    .hincr::<_, _, _, usize>("cfb:stats", name, 1)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn cleanup(&self) -> Result<()> {
        sqlite::cleanup(self.0.sqlite()?).await
    }

    pub async fn get(&self, k: &str) -> Result<Option<Job>> {
        if let Db::Sqlite(db) = &self.0 {
            return sqlite::get(db, k).await;
        }
        let text: Option<String> = self.redis()?.hget(k, "meta").await?;
        Ok(text.map(|v| serde_json::from_str(&v)).transpose()?)
    }
    pub async fn body(&self, k: &str) -> Result<String> {
        if let Db::Sqlite(db) = &self.0 {
            return sqlite::body(db, k).await;
        }
        Ok(self.redis()?.hget(k, "body").await?)
    }
    pub async fn create(&self, j: &mut Job, payload: &str) -> Result<bool> {
        if let Db::Sqlite(db) = &self.0 {
            return sqlite::create(db, j, payload).await;
        }
        j.sequence = self.redis()?.incr("cfb:seq", 1).await?;
        let inserted: bool = Script::new(
            r"
            if redis.call('EXISTS',KEYS[1])==1 then return 0 end
            redis.call('HSET',KEYS[1],'meta',ARGV[1],'body',ARGV[2],'rev',ARGV[3])
            redis.call('ZADD',KEYS[2],ARGV[4],KEYS[1])
            redis.call('ZADD',KEYS[3],0,KEYS[1])
            redis.call('ZADD',KEYS[4],ARGV[4],KEYS[1])
            redis.call('ZREMRANGEBYRANK',KEYS[4],0,-201)
            return 1",
        )
        .key(j.key())
        .key(ACTIVE)
        .key(OUTBOX)
        .key(HISTORY)
        .arg(serde_json::to_string(j)?)
        .arg(payload)
        .arg(j.sequence)
        .arg(j.accepted_at.timestamp_millis())
        .invoke_async(&mut self.redis()?)
        .await?;
        Ok(inserted)
    }
    // A caller that loses a race reads the new state before trying again.
    pub async fn save(&self, j: &mut Job, body: Option<&str>) -> Result<bool> {
        if let Db::Sqlite(db) = &self.0 {
            return sqlite::save(db, j, body).await;
        }
        let rev = j.sequence;
        j.sequence = self.redis()?.incr("cfb:seq", 1).await?;
        let result:i32=Script::new(r"
            if redis.call('HGET',KEYS[1],'rev')~=ARGV[1] then return 0 end
            local t=redis.call('TIME')
            if ARGV[7]~='expired' and t[1]*1000+math.floor(t[2]/1000)>=tonumber(ARGV[6]) then return -1 end
            redis.call('HSET',KEYS[1],'meta',ARGV[2],'rev',ARGV[3])
            if ARGV[4]=='final' then
                redis.call('HSET',KEYS[1],'body',ARGV[5])
                redis.call('EXPIRE',KEYS[1],ARGV[8])
                redis.call('ZREM',KEYS[2],KEYS[1])
                redis.call('ZADD',KEYS[3],0,KEYS[1])
                redis.call('HINCRBY','cfb:stats',ARGV[7],1)
            elseif ARGV[7]=='queued' then
                redis.call('ZREM',KEYS[3],KEYS[1])
            end
            return 1")
            .key(j.key()).key(ACTIVE).key(OUTBOX)
            .arg(rev).arg(serde_json::to_string(j)?).arg(j.sequence)
            .arg(if j.finished_at.is_some() {"final"}else{"active"})
            .arg(body.unwrap_or("")).arg(j.process_before.timestamp_millis()).arg(&j.status).arg(TTL)
            .invoke_async(&mut self.redis()?).await?;
        if result == -1 {
            j.sequence = rev;
            j.finish("expired", Some("deadline exceeded"));
            return Box::pin(self.save(j, None)).await;
        }
        Ok(result == 1)
    }
    pub async fn jobs(&self, history: bool) -> Result<Vec<Job>> {
        if let Db::Sqlite(db) = &self.0 {
            return sqlite::jobs(db, history).await;
        }
        let mut con = self.redis()?;
        let keys: Vec<String> = if history {
            con.zrevrange(HISTORY, 0, 199).await?
        } else {
            con.zrange(ACTIVE, 0, -1).await?
        };
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for k in &keys {
            pipe.hget(k, "meta");
        }
        let rows: Vec<Option<String>> = pipe.query_async(&mut con).await?;
        Ok(rows
            .into_iter()
            .flatten()
            .map(|s| serde_json::from_str(&s))
            .collect::<serde_json::Result<_>>()?)
    }
    pub async fn notify_inbox(&self, j: &Job) -> Result<()> {
        Script::new(
            r"
            if redis.call('HGET',KEYS[1],'rev')==ARGV[1] then
                if redis.call('HSETNX',KEYS[1],'delivered','1')==1 then
                    redis.call('ZADD',KEYS[2],0,KEYS[1])
                    redis.call('EXPIRE',KEYS[2],ARGV[2])
                end
                redis.call('ZREM',KEYS[3],KEYS[1])
            end
            return 1",
        )
        .key(j.key())
        .key(inbox(&j.app_id, &j.reply_to))
        .key(OUTBOX)
        .arg(j.sequence)
        .arg(TTL)
        .invoke_async::<i32>(&mut self.redis()?)
        .await?;
        Ok(())
    }
    pub async fn reserve(&self, queue: &str, models: &[String]) -> Result<Option<Value>> {
        if let Db::Sqlite(db) = &self.0 {
            return sqlite::reserve(db, queue, models).await;
        }
        let delivery = Uuid::new_v4().to_string();
        let now = Utc::now();
        let until = now + TimeDelta::seconds(60);
        let keys: Vec<String> = self
            .redis()?
            .zrangebyscore(queue, 0, now.timestamp_millis())
            .await?;
        for key in keys {
            let Some(job) = self.get(&key).await? else {
                self.redis()?.zrem::<_, _, usize>(queue, &key).await?;
                continue;
            };
            // The same request ID may be used again after retention expires.
            // A stale member cannot deliver a later generation or another inbox.
            if job.finished_at.is_none()
                || inbox(&job.app_id, &job.reply_to) != queue
                || !models.contains(&job.model)
            {
                continue;
            }
            let body:Option<String>=Script::new(r"
                if redis.call('HGET',KEYS[2],'delivered')~='1' then return nil end
                local score=redis.call('ZSCORE',KEYS[1],KEYS[2])
                if not score or tonumber(score)>tonumber(ARGV[1]) or redis.call('HGET',KEYS[2],'rev')~=ARGV[4] then return nil end
                redis.call('ZADD',KEYS[1],ARGV[2],KEYS[2])
                redis.call('HSET',KEYS[2],'delivery',ARGV[3])
                redis.call('SET',KEYS[3],KEYS[2],'EX',60)
                return redis.call('HGET',KEYS[2],'body')")
                .key(queue).key(&key).key(format!("cfb:delivery:{queue}:{delivery}"))
                .arg(now.timestamp_millis()).arg(until.timestamp_millis()).arg(&delivery).arg(job.sequence)
                .invoke_async(&mut self.redis()?).await?;
            if let Some(body) = body {
                return Ok(Some(
                    json!({"delivery_id":delivery,"ack_before":until,"result":job.result(&body)?}),
                ));
            }
        }
        Ok(None)
    }
    pub async fn ack(&self, queue: &str, id: Uuid) -> Result<bool> {
        if let Db::Sqlite(db) = &self.0 {
            return sqlite::ack(db, queue, id).await;
        }
        let ok = Script::new(
            r"
            local job=redis.call('GET',KEYS[2])
            if job=='acked' then return 1 end
            if not job or redis.call('HGET',job,'delivery')~=ARGV[2] then return 0 end
            if redis.call('ZREM',KEYS[1],job)==0 then return 0 end
            redis.call('SET',KEYS[2],'acked','EX',ARGV[1])
            return 1",
        )
        .key(queue)
        .key(format!("cfb:delivery:{queue}:{id}"))
        .arg(TTL)
        .arg(id.to_string())
        .invoke_async(&mut self.redis()?)
        .await?;
        Ok(ok)
    }
}

#[cfg(test)]
mod sqlite_tests {
    use super::*;

    #[tokio::test]
    async fn sqlite_queue_round_trip_and_ack_are_idempotent() {
        let db = Db::open_sqlite(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let store = Store::new(db).await.unwrap();
        let now = Utc::now();
        let mut job = Job {
            request_id: Uuid::new_v4(),
            thread_id: Uuid::new_v4(),
            app_id: "test-app".into(),
            reply_to: "results".into(),
            operation: "chat.completions".into(),
            model: "chat".into(),
            process_before: now + TimeDelta::hours(1),
            accepted_at: now,
            attempts: 0,
            status: "accepted".into(),
            fingerprint: "fingerprint".into(),
            generation: Uuid::new_v4(),
            attempt_id: None,
            lease_until: None,
            finished_at: None,
            reason: None,
            retry_after: None,
            failures: 0,
            sequence: 0,
        };
        assert!(store.create(&mut job, r#"{"model":"chat"}"#).await.unwrap());
        assert_eq!(store.body(&job.key()).await.unwrap(), r#"{"model":"chat"}"#);
        job.status = "queued".into();
        assert!(store.save(&mut job, None).await.unwrap());
        assert!(
            store
                .jobs(false)
                .await
                .unwrap()
                .iter()
                .any(|entry| entry.status == "queued")
        );
        job.finish("succeeded", None);
        assert!(
            store
                .save(&mut job, Some(r#"{"choices":[]}"#))
                .await
                .unwrap()
        );
        let queue = inbox("test-app", "results");
        let delivery = store
            .reserve(&queue, &["chat".into()])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivery["result"]["status"], "succeeded");
        let id = Uuid::parse_str(delivery["delivery_id"].as_str().unwrap()).unwrap();
        assert!(store.ack(&queue, id).await.unwrap());
        assert!(store.ack(&queue, id).await.unwrap());
        assert!(
            store
                .reserve(&queue, &["chat".into()])
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(store.stats().await.unwrap().get("succeeded"), Some(&1));
    }

    #[tokio::test]
    async fn sqlite_rejects_late_success_and_expired_ack() {
        let db = Db::open_sqlite(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let store = Store::new(db.clone()).await.unwrap();
        let now = Utc::now();
        let mut job = Job {
            request_id: Uuid::new_v4(),
            thread_id: Uuid::new_v4(),
            app_id: "test-app".into(),
            reply_to: "results".into(),
            operation: "chat.completions".into(),
            model: "chat".into(),
            process_before: now - TimeDelta::seconds(1),
            accepted_at: now,
            attempts: 0,
            status: "accepted".into(),
            fingerprint: "fingerprint".into(),
            generation: Uuid::new_v4(),
            attempt_id: None,
            lease_until: None,
            finished_at: None,
            reason: None,
            retry_after: None,
            failures: 0,
            sequence: 0,
        };
        assert!(store.create(&mut job, r#"{"model":"chat"}"#).await.unwrap());
        job.finish("succeeded", None);
        assert!(
            store
                .save(&mut job, Some(r#"{"choices":[]}"#))
                .await
                .unwrap()
        );
        assert_eq!(job.status, "expired");
        let queue = inbox("test-app", "results");
        let delivery = store
            .reserve(&queue, &["chat".into()])
            .await
            .unwrap()
            .unwrap();
        let id = delivery["delivery_id"].as_str().unwrap().to_owned();
        let Db::Sqlite(sqlite) = db else {
            panic!("expected SQLite")
        };
        sqlite
            .call(move |connection| {
                connection.execute("UPDATE jobs SET available=0 WHERE delivery=?1", [id])?;
                Ok(())
            })
            .await
            .unwrap();
        let stale = Uuid::parse_str(delivery["delivery_id"].as_str().unwrap()).unwrap();
        assert!(!store.ack(&queue, stale).await.unwrap());
    }
}
