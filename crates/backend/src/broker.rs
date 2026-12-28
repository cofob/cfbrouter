use crate::store::{OUTBOX, Store};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use futures_util::StreamExt;
use lapin::{
    BasicProperties, Connection, ConnectionProperties,
    options::{
        BasicAckOptions, BasicConsumeOptions, BasicPublishOptions, BasicQosOptions,
        BasicRejectOptions, ConfirmSelectOptions, QueueDeclareOptions,
    },
    publisher_confirm::Confirmation,
    types::FieldTable,
};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use tokio::time::{self, Duration};
use uuid::Uuid;

const REQUESTS: &str = "cfbrouter.jobs.v1";
const REPLIES: &str = "cfbrouter.replies.v1";

#[derive(Serialize, Deserialize)]
struct Message {
    key: String,
    generation: Uuid,
    reply: bool,
}

pub async fn connect(url: &str) -> Result<Connection> {
    let con = Connection::connect(url, ConnectionProperties::default()).await?;
    let ch = con.create_channel().await?;
    for name in [REQUESTS, REPLIES] {
        ch.queue_declare(
            name,
            QueueDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    }
    ch.close(200, "queues declared").await?;
    Ok(con)
}

pub async fn run(url: Option<String>, store: Store) {
    let Some(url) = url else {
        let mut tick = time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(error) = store.cleanup().await {
                tracing::warn!(%error, "SQLite cleanup failed");
            }
        }
    };
    loop {
        if session(&url, &store).await.is_err() {
            tracing::warn!("Queue connection interrupted, retrying");
        }
        time::sleep(Duration::from_secs(2)).await;
    }
}

async fn session(url: &str, store: &Store) -> Result<()> {
    let con = connect(url).await?;
    let publisher = con.create_channel().await?;
    publisher
        .confirm_select(ConfirmSelectOptions::default())
        .await?;
    let receiver = con.create_channel().await?;
    receiver.basic_qos(50, BasicQosOptions::default()).await?;
    let mut tasks = receiver
        .basic_consume(
            REQUESTS,
            "",
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await?;
    let mut replies = receiver
        .basic_consume(
            REPLIES,
            "",
            BasicConsumeOptions::default(),
            FieldTable::default(),
        )
        .await?;
    let mut tick = time::interval(Duration::from_millis(100));
    // Keep an outbox entry until the consumer has committed it. A lost
    // confirmation or lost delivery therefore only causes an idempotent retry.
    loop {
        tokio::select! {
            _ = tick.tick() => publish_batch(&publisher, store).await?,
            msg=tasks.next()=>consume(store,msg.context("consumer closed")??,false).await?,
            msg=replies.next()=>consume(store,msg.context("consumer closed")??,true).await?,
        }
    }
}

async fn publish_batch(publisher: &lapin::Channel, store: &Store) -> Result<()> {
    let mut db = store.redis()?;
    let now = Utc::now().timestamp_millis();
    let keys: Vec<String> = db.zrangebyscore_limit(OUTBOX, 0, now, 0, 32).await?;
    for key in keys {
        let Some(job) = store.get(&key).await? else {
            db.zrem::<_, _, usize>(OUTBOX, &key).await?;
            continue;
        };
        let reply = job.finished_at.is_some();
        let queue = if reply { REPLIES } else { REQUESTS };
        let body = serde_json::to_vec(&Message {
            key: key.clone(),
            generation: job.generation,
            reply,
        })?;
        let props = BasicProperties::default()
            .with_delivery_mode(2)
            .with_message_id(format!("{}:{reply}", job.generation).into())
            .with_correlation_id(job.request_id.to_string().into());
        let opts = BasicPublishOptions {
            mandatory: true,
            ..Default::default()
        };
        let confirm = publisher
            .basic_publish("", queue, opts, &body, props)
            .await?
            .await?;
        ensure!(
            matches!(confirm, Confirmation::Ack(None)),
            "AMQP publish failed"
        );
        // A concurrent cancellation replaces an admission with a result.
        // Leave the new outbox entry immediately eligible for publication.
        redis::Script::new(
            r"
            if redis.call('HGET',KEYS[1],'rev')==ARGV[1] then
                redis.call('ZADD',KEYS[2],'XX',ARGV[2],KEYS[1])
            end
            return 1",
        )
        .key(&key)
        .key(OUTBOX)
        .arg(job.sequence)
        .arg(now + 10_000)
        .invoke_async::<i32>(&mut db)
        .await?;
    }
    Ok(())
}

async fn consume(store: &Store, d: lapin::message::Delivery, reply: bool) -> Result<()> {
    let Ok(m) = serde_json::from_slice::<Message>(&d.data) else {
        d.reject(BasicRejectOptions { requeue: false }).await?;
        return Ok(());
    };
    if m.key.starts_with("cfb:job:")
        && m.reply == reply
        && let Some(mut job) = store.get(&m.key).await?
        && job.generation == m.generation
    {
        if reply && job.finished_at.is_some() {
            store.notify_inbox(&job).await?;
        } else if !reply && job.status == "accepted" {
            job.status = "queued".into();
            store.save(&mut job, None).await?;
        }
    }
    d.ack(BasicAckOptions::default()).await?;
    Ok(())
}
