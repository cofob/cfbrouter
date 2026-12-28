use crate::{
    App,
    auth::Access,
    store::{Job, inbox, key},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use tokio::time::{self, Duration, Instant};
use uuid::Uuid;

pub struct Error(pub StatusCode, pub &'static str);
pub type Api<T> = Result<T, Error>;
impl Error {
    pub fn unauthorized() -> Self {
        Self(StatusCode::UNAUTHORIZED, "invalid_token")
    }
    pub fn forbidden() -> Self {
        Self(StatusCode::FORBIDDEN, "permission_denied")
    }
    pub fn invalid() -> Self {
        Self(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request")
    }
    pub fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "not_found")
    }
    pub fn busy() -> Self {
        Self(StatusCode::SERVICE_UNAVAILABLE, "no_available_agent")
    }
    pub fn engine() -> Self {
        Self(StatusCode::BAD_GATEWAY, "engine_error")
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!(error=%e,"request failed");
        Self(StatusCode::SERVICE_UNAVAILABLE, "service_unavailable")
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let kind = if self.0.is_server_error() {
            "server_error"
        } else {
            "invalid_request_error"
        };
        (
            self.0,
            Json(json!({"error":{"message":self.1,"param":null,"code":self.1,"type":kind}})),
        )
            .into_response()
    }
}
pub fn bearer(h: &HeaderMap) -> Api<&str> {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(Error::unauthorized)
}
pub async fn access(app: &App, h: &HeaderMap, scope: &str) -> Api<Access> {
    let auth = app
        .auth
        .authorize(bearer(h)?)
        .await
        .map_err(|_| Error::unauthorized())?;
    if !auth.scopes.iter().any(|s| s == scope) {
        return Err(Error::forbidden());
    }
    Ok(auth)
}
#[derive(Deserialize)]
struct Submission {
    request_id: Uuid,
    thread_id: Uuid,
    reply_to: String,
    operation: String,
    process_before: DateTime<Utc>,
    payload: Box<RawValue>,
}
#[derive(Deserialize)]
pub struct Payload {
    pub model: String,
    #[serde(default)]
    pub stream: bool,
    messages: Option<Vec<Value>>,
    input: Option<Value>,
}
pub fn validate(input: &str, op: &str) -> Api<Payload> {
    let p: Payload = serde_json::from_str(input).map_err(|_| Error::invalid())?;
    let valid = match op {
        "chat.completions" => p
            .messages
            .as_ref()
            .is_some_and(|m| !m.is_empty() && m.iter().all(Value::is_object)),
        "embeddings" => {
            !p.stream
                && p.input.as_ref().is_some_and(|v| match v {
                    Value::String(s) => !s.is_empty(),
                    Value::Array(a) => {
                        !a.is_empty()
                            && (a.iter().all(Value::is_string)
                                || a.iter().all(Value::is_u64)
                                || a.iter().all(|i| {
                                    i.as_array().is_some_and(|vals| {
                                        !vals.is_empty() && vals.iter().all(Value::is_u64)
                                    })
                                }))
                    }
                    _ => false,
                })
        }
        _ => false,
    };
    if !valid || p.model.is_empty() {
        return Err(Error::invalid());
    }
    Ok(p)
}

async fn submit(State(app): State<App>, h: HeaderMap, bytes: Bytes) -> Api<Response> {
    let a = access(&app, &h, "jobs:submit").await?;
    let r: Submission = serde_json::from_slice(&bytes).map_err(|_| Error::invalid())?;
    if [r.request_id, r.thread_id]
        .iter()
        .any(|id| id.get_version_num() != 4 || id.get_variant() != uuid::Variant::RFC4122)
    {
        return Err(Error::invalid());
    }
    let raw = r.payload.get();
    let p = validate(raw, &r.operation)?;
    if p.stream {
        return Err(Error::invalid());
    }
    if !a.inboxes.contains(&r.reply_to) || !a.models.contains(&p.model) {
        return Err(Error::forbidden());
    }
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(
                r.thread_id,
                &r.reply_to,
                &r.operation,
                r.process_before,
                raw
            ))
            .map_err(|_| Error::invalid())?
        )
    );
    let now = Utc::now();
    let mut job = Job {
        request_id: r.request_id,
        thread_id: r.thread_id,
        reply_to: r.reply_to,
        app_id: a.app_id,
        model: p.model,
        operation: r.operation,
        process_before: r.process_before,
        accepted_at: now,
        attempts: 0,
        failures: 0,
        generation: Uuid::new_v4(),
        sequence: 0,
        status: "accepted".into(),
        fingerprint,
        attempt_id: None,
        lease_until: None,
        finished_at: None,
        reason: None,
        retry_after: None,
    };
    if job.process_before > now
        && job.process_before <= now + TimeDelta::days(7)
        && app.store.create(&mut job, raw).await?
    {
        return Ok((StatusCode::ACCEPTED, Json(job.status())).into_response());
    }
    let existing = app
        .store
        .get(&job.key())
        .await?
        .ok_or_else(Error::invalid)?;
    if existing.fingerprint != job.fingerprint {
        return Err(Error(StatusCode::CONFLICT, "request_id_conflict"));
    }
    Ok(Json(existing.status()).into_response())
}

async fn read_job(app: &App, h: &HeaderMap, id: Uuid, scope: &str) -> Api<Job> {
    let a = access(app, h, scope).await?;
    app.store
        .get(&key(&a.app_id, id))
        .await?
        .filter(|j| a.models.contains(&j.model) && a.inboxes.contains(&j.reply_to))
        .ok_or_else(Error::missing)
}
async fn status(State(app): State<App>, h: HeaderMap, Path(id): Path<Uuid>) -> Api<Json<Value>> {
    Ok(Json(read_job(&app, &h, id, "jobs:read").await?.status()))
}
#[derive(Deserialize, Default)]
struct Wait {
    #[serde(default)]
    wait: u8,
}
impl Wait {
    fn end(&self) -> Api<Instant> {
        if self.wait > 25 {
            return Err(Error::invalid());
        }
        Ok(Instant::now() + Duration::from_secs(u64::from(self.wait)))
    }
}
async fn result(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
    Query(wait): Query<Wait>,
) -> Api<Response> {
    let end = wait.end()?;
    loop {
        let j = read_job(&app, &h, id, "jobs:read").await?;
        if j.finished_at.is_some() {
            return Ok(Json(j.result(&app.store.body(&j.key()).await?)?).into_response());
        }
        if Instant::now() >= end {
            return Ok((StatusCode::ACCEPTED, Json(j.status())).into_response());
        }
        time::sleep(Duration::from_millis(250)).await;
    }
}
pub async fn cancel_job(app: &App, mut job: Job) -> Api<Json<Value>> {
    for _ in 0..5 {
        if job.finished_at.is_some() {
            return Ok(Json(job.status()));
        }
        job.finish("cancelled", None);
        if app.store.save(&mut job, None).await? {
            return Ok(Json(job.status()));
        }
        job = app
            .store
            .get(&job.key())
            .await?
            .ok_or_else(Error::missing)?;
    }
    Err(Error(StatusCode::CONFLICT, "state_changed"))
}
async fn cancel(State(app): State<App>, h: HeaderMap, Path(id): Path<Uuid>) -> Api<Json<Value>> {
    cancel_job(&app, read_job(&app, &h, id, "jobs:cancel").await?).await
}
async fn receive(
    State(app): State<App>,
    h: HeaderMap,
    Path(name): Path<String>,
    Query(wait): Query<Wait>,
) -> Api<Response> {
    let end = wait.end()?;
    loop {
        let a = access(&app, &h, "inbox:receive").await?;
        if !a.inboxes.contains(&name) {
            return Err(Error::forbidden());
        }
        if let Some(v) = app
            .store
            .reserve(&inbox(&a.app_id, &name), &a.models)
            .await?
        {
            return Ok(Json(v).into_response());
        }
        if Instant::now() >= end {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        time::sleep(Duration::from_millis(250)).await;
    }
}
#[derive(Deserialize)]
struct Ack {
    delivery_id: Uuid,
}
async fn ack(
    State(app): State<App>,
    h: HeaderMap,
    Path(name): Path<String>,
    Json(ack): Json<Ack>,
) -> Api<StatusCode> {
    let a = access(&app, &h, "inbox:ack").await?;
    if !a.inboxes.contains(&name) {
        return Err(Error::forbidden());
    }
    if !app
        .store
        .ack(&inbox(&a.app_id, &name), ack.delivery_id)
        .await?
    {
        return Err(Error(StatusCode::CONFLICT, "delivery_expired"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn models(State(app): State<App>, h: HeaderMap) -> Api<Json<Value>> {
    let a = access(&app, &h, "models:read").await?;
    Ok(Json(
        json!({"object":"list","data":app.hub.models(&a.models)}),
    ))
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/v1/jobs", post(submit))
        .route("/v1/jobs/{id}", get(status))
        .route("/v1/jobs/{id}/result", get(result))
        .route("/v1/jobs/{id}/cancel", post(cancel))
        .route("/v1/inboxes/{name}/receive", post(receive))
        .route("/v1/inboxes/{name}/ack", post(ack))
        .route("/v1/models", get(models))
        .route("/v1/agent", get(crate::hub::upgrade))
        .route("/v1/chat/completions", post(crate::direct::chat))
        .route("/v1/embeddings", post(crate::direct::embeddings))
}
