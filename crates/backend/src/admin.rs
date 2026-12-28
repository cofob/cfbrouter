use crate::{
    App,
    api::{self, Api, Error},
    auth, store,
};
use axum::{
    Json, Router,
    extract::{OriginalUri, Path, State},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(RustEmbed)]
#[folder = "../../web/admin/dist/"]
struct Assets;

async fn asset(OriginalUri(uri): OriginalUri) -> Api<Response> {
    let path = uri
        .path()
        .trim_start_matches("/admin")
        .trim_start_matches('/');
    let name = if path.contains('.') || path.starts_with("assets/") {
        path
    } else {
        "index.html"
    };
    embedded_asset(name)
}

pub(crate) async fn auth_asset(OriginalUri(uri): OriginalUri) -> Api<Response> {
    embedded_asset(uri.path().trim_start_matches('/'))
}

fn embedded_asset(name: &str) -> Api<Response> {
    let resource = Assets::get(name).ok_or_else(Error::missing)?;
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    Ok((
        [
            ("content-type", mime.as_ref()),
            ("cache-control", "private, no-store"),
        ],
        resource.data.into_owned(),
    )
        .into_response())
}

async fn overview(State(app): State<App>) -> Api<Json<Value>> {
    let jobs = app.store.jobs(true).await?;
    let rows: Vec<_> = jobs
        .iter()
        .map(|j| {
            json!({
                "id":j.request_id,"app_id":j.app_id,"status":j.status,"model":j.model,
                "operation":j.operation,"accepted_at":j.accepted_at,"attempts":j.attempts
            })
        })
        .collect();
    let mut stats: HashMap<String, u64> = app.store.stats().await?;
    for j in app.store.jobs(false).await? {
        let bucket = if matches!(j.status.as_str(), "accepted" | "queued") {
            "queued"
        } else {
            "running"
        };
        *stats.entry(bucket.into()).or_default() += 1;
    }
    Ok(Json(
        json!({"agents":app.hub.overview(),"jobs":rows,"stats":stats}),
    ))
}

#[derive(Deserialize)]
struct Cancel {
    app_id: String,
}
async fn cancel(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(data): Json<Cancel>,
) -> Api<Json<Value>> {
    let job = app
        .store
        .get(&store::key(&data.app_id, id))
        .await?
        .ok_or_else(Error::missing)?;
    api::cancel_job(&app, job).await
}

pub fn routes(app: &App) -> Router<App> {
    Router::new()
        .route("/admin", get(asset))
        .route("/admin/", get(asset))
        .route("/admin/{*path}", get(asset))
        .route("/api/admin/v1/overview", get(overview))
        .route("/api/admin/v1/jobs/{id}/cancel", post(cancel))
        .route_layer(middleware::from_fn_with_state(
            app.auth.clone(),
            auth::admin_guard,
        ))
}
