use std::sync::atomic::{AtomicUsize, Ordering};

use super::{
    LM_STUDIO_URL, MAX_BODY_BYTES, MAX_SHOW_PROBES, OLLAMA_URL, Status, lm_studio_models,
    local_client, ollama_manifest_models, operation_from_name, operation_from_show,
    probe_lm_studio, probe_ollama,
};
use crate::config::ProviderKind;
use axum::{
    Json, Router,
    response::Redirect,
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[test]
fn known_loopback_endpoints_are_fixed() {
    assert_eq!(OLLAMA_URL, "http://127.0.0.1:11434");
    assert_eq!(LM_STUDIO_URL, "http://127.0.0.1:1234");
}

#[test]
fn show_capabilities_select_chat_and_embeddings() {
    let both = operation_from_show(&json!({"capabilities": ["completion", "embedding"]}))
        .expect("capabilities");
    assert_eq!(both, super::Operation::ChatCompletions);
    assert!(operation_from_show(&json!({"capabilities": ["vision"]})).is_none());
    assert_eq!(
        operation_from_name("nomic-embed-text"),
        super::Operation::Embeddings
    );
    assert_eq!(
        operation_from_name("qwen:latest"),
        super::Operation::ChatCompletions
    );
}

#[test]
fn lm_studio_uses_key_and_type() {
    let models = lm_studio_models(&json!({
        "models": [
            {"type": "llm", "key": "qwen"},
            {"type": "embedding", "key": "nomic-embed-text"},
            {"type": "decision", "key": "router"},
            {"key": "text-embed-fallback"}
        ]
    }));
    assert_eq!(models.len(), 3);
    assert_eq!(models[0].name, "qwen");
    assert_eq!(models[0].operation, super::Operation::ChatCompletions);
    assert_eq!(models[1].operation, super::Operation::Embeddings);
    assert_eq!(models[2].name, "text-embed-fallback");
    assert_eq!(models[2].operation, super::Operation::Embeddings);
}

#[test]
fn offline_manifests_name_models_without_reading_blobs() {
    let root = temp_dir("manifests");
    write_manifest(&root.join("manifests/registry.ollama.ai/library/qwen/latest"));
    write_manifest(&root.join("manifests/registry.ollama.ai/library/nomic-embed-text/latest"));
    write_manifest(&root.join("manifests-v2/example.com%3A443/library/extra/Q4"));
    write_manifest(&root.join("blobs/sha256-unused"));
    let models = ollama_manifest_models(&root);
    assert_eq!(
        models
            .iter()
            .map(|model| (model.name.as_str(), model.operation))
            .collect::<Vec<_>>(),
        vec![
            (
                "example.com:443/library/extra:Q4",
                super::Operation::ChatCompletions
            ),
            ("nomic-embed-text:latest", super::Operation::Embeddings),
            ("qwen:latest", super::Operation::ChatCompletions),
        ]
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn online_ollama_json_uses_show_capabilities() {
    let shows = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = shows.clone();
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                Json(json!({"models": [
                    {"name": "qwen:latest"},
                    {"model": "nomic-embed-text:latest"}
                ]}))
            }),
        )
        .route(
            "/api/show",
            post(move |Json(body): Json<Value>| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let name = body["model"].as_str().unwrap_or_default();
                    let capabilities = if name.contains("embed") {
                        json!(["embedding"])
                    } else {
                        json!(["completion", "vision"])
                    };
                    Json(json!({"capabilities": capabilities}))
                }
            }),
        );
    let url = serve(app).await;
    let client = local_client().unwrap();
    let engine = probe_ollama(&client, &url, false, None).await;
    assert_eq!(shows.load(Ordering::SeqCst), 2);
    assert_eq!(
        serde_json::to_value(&engine).unwrap(),
        json!({
            "provider": "ollama",
            "base_url": url,
            "status": "online",
            "models": [
                {"model": "qwen:latest", "operation": "chat.completions"},
                {"model": "nomic-embed-text:latest", "operation": "embeddings"}
            ]
        })
    );
    assert_eq!(engine.provider, ProviderKind::Ollama);
}

#[tokio::test]
async fn show_failure_uses_the_name_heuristic_and_stops_after_the_probe_limit() {
    let shows = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = shows.clone();
    let mut listed = Vec::new();
    for index in 0..MAX_SHOW_PROBES + 2 {
        listed.push(json!({"name": format!("model-{index}")}));
    }
    listed.push(json!({"name": "late-embed-model"}));
    let app = Router::new()
        .route(
            "/api/tags",
            get(move || async move { Json(json!({"models": listed})) }),
        )
        .route(
            "/api/show",
            post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::NOT_FOUND
                }
            }),
        );
    let url = serve(app).await;
    let client = local_client().unwrap();
    let engine = probe_ollama(&client, &url, false, None).await;
    assert_eq!(engine.status, Status::Online);
    assert_eq!(shows.load(Ordering::SeqCst), MAX_SHOW_PROBES);
    assert_eq!(engine.models.len(), MAX_SHOW_PROBES + 3);
    assert_eq!(
        engine.models[0].operation,
        super::Operation::ChatCompletions
    );
    assert_eq!(
        engine.models.last().expect("last model").operation,
        super::Operation::Embeddings
    );
}

#[tokio::test]
async fn installed_ollama_without_a_server_is_offline_and_keeps_local_models() {
    let root = temp_dir("offline");
    write_manifest(&root.join("manifests/registry.ollama.ai/library/qwen/latest"));
    let url = format!("http://127.0.0.1:{}", closed_port().await);
    let client = local_client().unwrap();
    let engine = probe_ollama(&client, &url, true, Some(&root)).await;
    assert_eq!(engine.status, Status::Offline);
    assert_eq!(engine.models[0].name, "qwen:latest");
    let missing = probe_ollama(&client, &url, false, None).await;
    assert_eq!(missing.status, Status::Missing);
    assert_eq!(missing.models.len(), 0);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn redirect_and_oversized_responses_are_unavailable() {
    let redirect = serve(Router::new().route(
        "/api/tags",
        get(|| async { Redirect::temporary("http://127.0.0.1:9/elsewhere") }),
    ))
    .await;
    let huge = "x".repeat(MAX_BODY_BYTES + 64);
    let oversized = serve(Router::new().route(
        "/api/tags",
        get(move || {
            let huge = huge.clone();
            async move { format!(r#"{{"models":[],"pad":"{huge}"}}"#) }
        }),
    ))
    .await;
    let client = local_client().unwrap();
    assert_eq!(
        probe_ollama(&client, &redirect, true, None).await.status,
        Status::Unavailable
    );
    assert_eq!(
        probe_ollama(&client, &oversized, true, None).await.status,
        Status::Unavailable
    );
}

#[tokio::test]
async fn lm_studio_online_models_come_from_the_v1_list() {
    let app = Router::new().route(
        "/api/v1/models",
        get(|| async {
            Json(json!({"models": [
                {"type": "llm", "key": "publisher/model"},
                {"type": "embedding", "key": "nomic-embed"}
            ]}))
        }),
    );
    let url = serve(app).await;
    let client = local_client().unwrap();
    let engine = probe_lm_studio(&client, &url, false).await;
    assert_eq!(
        serde_json::to_value(super::Discovery {
            engines: vec![engine]
        })
        .unwrap(),
        json!({"engines": [{
            "provider": "lm_studio",
            "base_url": url,
            "status": "online",
            "models": [
                {"model": "publisher/model", "operation": "chat.completions"},
                {"model": "nomic-embed", "operation": "embeddings"}
            ]
        }]})
    );
}

#[tokio::test]
async fn missing_lm_studio_stays_on_the_standard_port() {
    let url = format!("http://127.0.0.1:{}", closed_port().await);
    let client = local_client().unwrap();
    let engine = probe_lm_studio(&client, &url, false).await;
    assert_eq!(engine.status, Status::Missing);
    let offline = probe_lm_studio(&client, &url, true).await;
    assert_eq!(offline.status, Status::Offline);
    assert_eq!(offline.models.len(), 0);
}

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    url
}

async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "cfb-discover-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn write_manifest(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, b"{}").unwrap();
}

#[test]
fn cloud_and_invalid_model_names_are_skipped() {
    let names = super::ollama_model_names(&json!({"models":[
        {"name":"qwen:cloud"},{"name":"hosted:20b-cloud"},{"name":"local","remote_model":"hosted"},
        {"name":"bad\nname"},{"name":"good"},{"model":"good"}
    ]}));
    assert_eq!(names, ["good"]);
}
