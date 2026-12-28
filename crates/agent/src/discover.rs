//! First-run lookup of local model engines. Probes known loopback URLs only and
//! never loads a model or starts a provider.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use futures_util::{StreamExt as _, stream};
use serde::Serialize;
mod manifests;
use manifests::{ollama_manifest_models, ollama_models_dir};

use crate::{config::ProviderKind, engine::provider_program};

const OLLAMA_URL: &str = "http://127.0.0.1:11434";
#[cfg(any(target_os = "macos", test))]
const LM_STUDIO_URL: &str = "http://127.0.0.1:1234";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(800);
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_MODELS: usize = 128;
const MAX_SHOW_PROBES: usize = 16;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Discovery {
    engines: Vec<Engine>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Engine {
    provider: ProviderKind,
    base_url: String,
    status: Status,
    models: Vec<Model>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Online,
    Offline,
    Missing,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct Model {
    #[serde(rename = "model")]
    name: String,
    operation: Operation,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
enum Operation {
    #[serde(rename = "chat.completions")]
    ChatCompletions,
    #[serde(rename = "embeddings")]
    Embeddings,
}

enum ProbeError {
    Unreachable,
    Bad,
}

pub(crate) async fn discover() -> Result<Discovery> {
    let client = local_client()?;
    let ollama = probe_ollama(
        &client,
        OLLAMA_URL,
        provider_program(ProviderKind::Ollama).is_some(),
        ollama_models_dir().as_deref(),
    )
    .await;
    let engines = vec![
        ollama,
        #[cfg(target_os = "macos")]
        probe_lm_studio(
            &client,
            LM_STUDIO_URL,
            provider_program(ProviderKind::LmStudio).is_some(),
        )
        .await,
    ];
    Ok(Discovery { engines })
}

fn local_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("could not create local discovery client")
}

async fn probe_ollama(
    client: &reqwest::Client,
    base_url: &str,
    installed: bool,
    models_dir: Option<&Path>,
) -> Engine {
    let tags_url = join_url(base_url, "/api/tags");
    match fetch_json(client, reqwest::Method::GET, &tags_url, None).await {
        Ok(value) if value["models"].is_array() => {
            let names = ollama_model_names(&value);
            let models = classify_ollama(client, base_url, names).await;
            engine(ProviderKind::Ollama, base_url, Status::Online, models)
        }
        Err(ProbeError::Unreachable) => {
            let models = models_dir.map_or_else(Vec::new, ollama_manifest_models);
            let status = if installed || !models.is_empty() {
                Status::Offline
            } else {
                Status::Missing
            };
            engine(ProviderKind::Ollama, base_url, status, models)
        }
        Ok(_) | Err(ProbeError::Bad) => engine(
            ProviderKind::Ollama,
            base_url,
            Status::Unavailable,
            Vec::new(),
        ),
    }
}

#[cfg(any(target_os = "macos", test))]
async fn probe_lm_studio(client: &reqwest::Client, base_url: &str, installed: bool) -> Engine {
    let models_url = join_url(base_url, "/api/v1/models");
    match fetch_json(client, reqwest::Method::GET, &models_url, None).await {
        Ok(value) if value["models"].is_array() => engine(
            ProviderKind::LmStudio,
            base_url,
            Status::Online,
            lm_studio_models(&value),
        ),
        Err(ProbeError::Unreachable) => {
            let status = if installed {
                Status::Offline
            } else {
                Status::Missing
            };
            engine(ProviderKind::LmStudio, base_url, status, Vec::new())
        }
        Ok(_) | Err(ProbeError::Bad) => engine(
            ProviderKind::LmStudio,
            base_url,
            Status::Unavailable,
            Vec::new(),
        ),
    }
}

async fn classify_ollama(
    client: &reqwest::Client,
    base_url: &str,
    names: Vec<String>,
) -> Vec<Model> {
    // Keep /api/tags ordering, with at most four metadata requests in flight.
    stream::iter(names.into_iter().enumerate())
        .map(|(index, name)| async move {
            let operation = if index < MAX_SHOW_PROBES {
                let url = join_url(base_url, "/api/show");
                let body = serde_json::json!({ "model": name });
                fetch_json(client, reqwest::Method::POST, &url, Some(body))
                    .await
                    .ok()
                    .and_then(|value| operation_from_show(&value))
            } else {
                None
            };
            Model {
                operation: operation.unwrap_or_else(|| operation_from_name(&name)),
                name,
            }
        })
        .buffered(4)
        .collect()
        .await
}

fn operation_from_show(value: &serde_json::Value) -> Option<Operation> {
    let capabilities = value["capabilities"].as_array()?;
    // A profile has one operation. The wizard lets the user change the suggestion.
    if capabilities.iter().any(|c| c == "completion") {
        Some(Operation::ChatCompletions)
    } else if capabilities.iter().any(|c| c == "embedding") {
        Some(Operation::Embeddings)
    } else {
        None
    }
}

fn operation_from_name(name: &str) -> Operation {
    if name.to_ascii_lowercase().contains("embed") {
        Operation::Embeddings
    } else {
        Operation::ChatCompletions
    }
}

fn local_model_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 512
        && !name.chars().any(char::is_control)
        && !name.ends_with(":cloud")
        && !name.ends_with("-cloud")
}

fn ollama_model_names(value: &serde_json::Value) -> Vec<String> {
    let Some(models) = value.get("models").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for model in models {
        let Some(name) = model
            .get("name")
            .or_else(|| model.get("model"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        if model["remote_model"].is_string()
            || !local_model_name(name)
            || names.iter().any(|existing| existing == name)
        {
            continue;
        }
        names.push(name.to_owned());
        if names.len() == MAX_MODELS {
            break;
        }
    }
    names
}

#[cfg(any(target_os = "macos", test))]
fn lm_studio_models(value: &serde_json::Value) -> Vec<Model> {
    let Some(models) = value.get("models").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for model in models {
        if found.len() == MAX_MODELS {
            break;
        }
        let Some(key) = model
            .get("key")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
        else {
            continue;
        };
        if !local_model_name(key) {
            continue;
        }
        let Some(operation) = lm_studio_operation(model, key) else {
            continue;
        };
        found.push(Model {
            name: key.to_owned(),
            operation,
        });
    }
    found
}

#[cfg(any(target_os = "macos", test))]
fn lm_studio_operation(model: &serde_json::Value, key: &str) -> Option<Operation> {
    match model.get("type").and_then(serde_json::Value::as_str) {
        Some("llm") => Some(Operation::ChatCompletions),
        Some("embedding") => Some(Operation::Embeddings),
        Some(_) => None,
        None => Some(operation_from_name(key)),
    }
}

fn engine(provider: ProviderKind, base_url: &str, status: Status, models: Vec<Model>) -> Engine {
    Engine {
        provider,
        base_url: base_url.trim_end_matches('/').to_owned(),
        status,
        models,
    }
}

fn join_url(base_url: &str, path: &str) -> String {
    format!("{}{path}", base_url.trim_end_matches('/'))
}

async fn fetch_json(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value, ProbeError> {
    let mut request = client.request(method, url);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.map_err(|_| ProbeError::Unreachable)?;
    if !response.status().is_success() {
        return Err(ProbeError::Bad);
    }
    let bytes = read_limited(response).await?;
    serde_json::from_slice(&bytes).map_err(|_| ProbeError::Bad)
}

async fn read_limited(mut response: reqwest::Response) -> Result<Vec<u8>, ProbeError> {
    if response
        .content_length()
        .is_some_and(|length| length > u64::try_from(MAX_BODY_BYTES).unwrap_or(u64::MAX))
    {
        return Err(ProbeError::Bad);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ProbeError::Bad)? {
        if body.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
            return Err(ProbeError::Bad);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests;
