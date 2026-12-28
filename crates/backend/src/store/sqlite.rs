//! SQLite commits each transition, its counters and inbox entry together.
use super::{Job, TTL, inbox};
use crate::db::Sqlite;
use anyhow::Result;
use chrono::{TimeDelta, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

pub(super) async fn init(db: &Sqlite) -> Result<()> {
    db.call(|connection| {
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS jobs (
               job_key TEXT PRIMARY KEY, meta TEXT NOT NULL, body TEXT NOT NULL,
               revision INTEGER NOT NULL, created INTEGER NOT NULL,
               expires INTEGER, inbox TEXT, delivery TEXT UNIQUE, available INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS active ON jobs(created) WHERE expires IS NULL;
             CREATE INDEX IF NOT EXISTS expire_jobs ON jobs(expires) WHERE expires IS NOT NULL;
             CREATE INDEX IF NOT EXISTS inbox_order ON jobs(inbox, available, revision) WHERE inbox IS NOT NULL;
             CREATE TABLE IF NOT EXISTS acks (
               delivery TEXT PRIMARY KEY, inbox TEXT NOT NULL, expires INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS expire_acks ON acks(expires);
             CREATE TABLE IF NOT EXISTS stats (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS sequence (id INTEGER PRIMARY KEY, value INTEGER NOT NULL);
             INSERT OR IGNORE INTO sequence VALUES (1,0);",
        )?;
        Ok(())
    }).await
}

pub(super) async fn cleanup(db: &Sqlite) -> Result<()> {
    db.call(|connection| {
        let now = Utc::now().timestamp_millis();
        connection.execute("DELETE FROM jobs WHERE expires<=?", [now])?;
        connection.execute("DELETE FROM acks WHERE expires<=?", [now])?;
        connection.execute("DELETE FROM credentials WHERE expires<=unixepoch()", [])?;
        Ok(())
    })
    .await
}

fn next_revision(db: &Connection) -> Result<u64> {
    Ok(db.query_row(
        "UPDATE sequence SET value=value+1 WHERE id=1 RETURNING value",
        [],
        |row| row.get(0),
    )?)
}

pub(super) async fn get(db: &Sqlite, key: &str) -> Result<Option<Job>> {
    let key = key.to_owned();
    db.call(move |connection| {
        let raw: Option<String> = connection
            .query_row(
                "SELECT meta FROM jobs WHERE job_key=? AND (expires IS NULL OR expires>?)",
                params![key, Utc::now().timestamp_millis()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
    })
    .await
}

pub(super) async fn body(db: &Sqlite, key: &str) -> Result<String> {
    let key = key.to_owned();
    db.call(move |connection| {
        Ok(connection.query_row(
            "SELECT body FROM jobs WHERE job_key=? AND (expires IS NULL OR expires>?)",
            params![key, Utc::now().timestamp_millis()],
            |row| row.get(0),
        )?)
    })
    .await
}

pub(super) async fn create(db: &Sqlite, original: &mut Job, payload: &str) -> Result<bool> {
    let mut job = original.clone();
    let payload = payload.to_owned();
    // The submitter gets an acceptance receipt. The scheduler sees the job immediately.
    job.status = "queued".into();
    let revision = db
        .call(move |connection| {
            let tx = connection.transaction()?;
            tx.execute(
                "DELETE FROM jobs WHERE job_key=? AND expires<=?",
                params![job.key(), Utc::now().timestamp_millis()],
            )?;
            job.sequence = next_revision(&tx)?;
            let inserted = tx.execute(
                "INSERT INTO jobs(job_key,meta,body,revision,created) VALUES (?1,?2,?3,?4,?4)
             ON CONFLICT(job_key) DO NOTHING",
                params![
                    job.key(),
                    serde_json::to_string(&job)?,
                    payload,
                    job.sequence
                ],
            )?;
            tx.commit()?;
            Ok((inserted == 1).then_some(job.sequence))
        })
        .await?;
    if let Some(rev) = revision {
        original.sequence = rev;
    }
    Ok(revision.is_some())
}

pub(super) async fn save(db: &Sqlite, original: &mut Job, body: Option<&str>) -> Result<bool> {
    let mut job = original.clone();
    let mut response = body.map(str::to_owned);
    let updated = db
        .call(move |connection| {
            let tx = connection.transaction()?;
            let expected = job.sequence;
            job.sequence = next_revision(&tx)?;
            if job.process_before <= Utc::now() && job.status != "expired" {
                job.finish("expired", Some("deadline exceeded"));
                response = None;
            }
            let expires = job
                .finished_at
                .map(|time| (time + TimeDelta::seconds(TTL)).timestamp_millis());
            let target = expires.map(|_| inbox(&job.app_id, &job.reply_to));
            let changed = tx.execute(
                "UPDATE jobs SET meta=?1,revision=?2,expires=?3,inbox=?4,
               body=CASE WHEN ?3 IS NULL THEN body ELSE ?5 END
             WHERE job_key=?6 AND revision=?7 AND expires IS NULL",
                params![
                    serde_json::to_string(&job)?,
                    job.sequence,
                    expires,
                    target,
                    response.unwrap_or_default(),
                    job.key(),
                    expected
                ],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            if expires.is_some() {
                count(&tx, &job.status)?;
            }
            tx.commit()?;
            Ok(Some(job))
        })
        .await?;
    if let Some(job) = updated {
        *original = job;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub(super) async fn jobs(db: &Sqlite, history: bool) -> Result<Vec<Job>> {
    db.call(move |connection|{
        let query=if history {
            "SELECT meta FROM jobs WHERE expires IS NULL OR expires>?1 ORDER BY created DESC LIMIT 200"
        } else {
            "SELECT meta FROM jobs WHERE expires IS NULL ORDER BY created"
        };
        let mut statement=connection.prepare(query)?;
        if history {statement.raw_bind_parameter(1,Utc::now().timestamp_millis())?;}
        let mut rows=statement.raw_query();
        let mut jobs=Vec::new();
        while let Some(row)=rows.next()? {jobs.push(serde_json::from_str(&row.get::<_,String>(0)?)?);}
        Ok(jobs)
    }).await
}

pub(super) async fn reserve(db: &Sqlite, queue: &str, models: &[String]) -> Result<Option<Value>> {
    let queue = queue.to_owned();
    let models = serde_json::to_string(models)?;
    db.call(move |connection| {
        let now = Utc::now();
        let until = now + TimeDelta::seconds(60);
        let id = Uuid::new_v4().to_string();
        let tx = connection.transaction()?;
        let result: Option<(String, String)> = tx
            .query_row(
                "UPDATE jobs SET delivery=?1,available=?2 WHERE job_key=(
               SELECT job_key FROM jobs WHERE inbox=?3 AND expires>?4 AND available<=?4
               AND json_extract(meta,'$.model') IN (SELECT value FROM json_each(?5))
               ORDER BY available, revision LIMIT 1
             ) RETURNING meta,body",
                params![
                    id,
                    until.timestamp_millis(),
                    queue,
                    now.timestamp_millis(),
                    models
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((raw, body)) = result else {
            return Ok(None);
        };
        let job: Job = serde_json::from_str(&raw)?;
        let value = job.result(&body)?;
        tx.commit()?;
        Ok(Some(
            json!({"delivery_id":id,"ack_before":until,"result":value}),
        ))
    })
    .await
}

pub(super) async fn ack(db: &Sqlite, queue: &str, id: Uuid) -> Result<bool> {
    let queue = queue.to_owned();
    let id = id.to_string();
    db.call(move |connection| {
        let tx = connection.transaction()?;
        let now = Utc::now();
        let changed = tx.execute(
            "UPDATE jobs SET inbox=NULL,delivery=NULL WHERE delivery=?1 AND inbox=?2
             AND available>?3 AND expires>?3",
            params![id, queue, now.timestamp_millis()],
        )?;
        if changed == 0 {
            return Ok(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM acks WHERE delivery=? AND inbox=? AND expires>?)",
                params![id, queue, now.timestamp_millis()],
                |row| row.get(0),
            )?);
        }
        tx.execute(
            "INSERT INTO acks VALUES (?,?,?)",
            params![
                id,
                queue,
                (now + TimeDelta::seconds(TTL)).timestamp_millis()
            ],
        )?;
        tx.commit()?;
        Ok(true)
    })
    .await
}

fn count(connection: &Connection, name: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO stats VALUES (?,1) ON CONFLICT(name) DO UPDATE SET value=value+1",
        [name],
    )?;
    Ok(())
}

pub(super) async fn increment(db: &Sqlite, name: &'static str) -> Result<()> {
    db.call(move |connection| count(connection, name)).await
}

pub(super) async fn stats(db: &Sqlite) -> Result<HashMap<String, u64>> {
    db.call(|connection| {
        let mut statement = connection.prepare("SELECT name,value FROM stats")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
    .await
}
