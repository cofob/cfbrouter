//! Lifecycle for local model servers that expose an OpenAI-compatible API.

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;

use crate::config::{ProfileConfig, ProviderKind};

const PROVIDER_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const PROVIDER_STOP_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug)]
enum OwnedModel {
    Ollama(String),
    LmStudio(String),
}

pub(crate) struct ProviderSession {
    kind: ProviderKind,
    base_url: String,
    model: String,
    operation: String,
    unload_after_seconds: u64,
    client: Client,
    bearer_token: Option<String>,
    owned_model: Option<OwnedModel>,
}

impl ProviderSession {
    pub(crate) async fn new(profile: &ProfileConfig) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(PROVIDER_CONNECT_TIMEOUT)
            .timeout(Duration::from_secs(
                profile.startup_timeout_seconds.clamp(5, 3600),
            ))
            .build()
            .context("could not create local provider client")?;
        let bearer_token = read_bearer_token(profile.local_bearer_token_file.as_ref()).await?;
        Ok(Self {
            kind: profile.provider,
            base_url: profile.base_url.trim_end_matches('/').to_owned(),
            model: profile.model.clone(),
            operation: profile.operation.clone(),
            unload_after_seconds: profile.unload_after_seconds,
            client,
            bearer_token,
            owned_model: None,
        })
    }

    pub(crate) async fn server_is_reachable(&self) -> bool {
        tokio::time::timeout(
            PROVIDER_CONNECT_TIMEOUT,
            self.authorize(self.client.get(self.url(self.discovery_path())))
                .send(),
        )
        .await
        .is_ok_and(|response| response.is_ok())
    }

    /// Returns true only when the server is safe to stop because no models remain loaded.
    pub(crate) async fn stop(&mut self) -> bool {
        if let Some(owned_model) = self.owned_model.take() {
            let unload =
                tokio::time::timeout(PROVIDER_STOP_TIMEOUT, self.unload_model(owned_model)).await;
            if !matches!(unload, Ok(Ok(()))) {
                return false;
            }
        }
        tokio::time::timeout(PROVIDER_STOP_TIMEOUT, self.has_no_loaded_models())
            .await
            .is_ok_and(|result| result.unwrap_or(false))
    }

    pub(crate) async fn load_model(&mut self) -> Result<()> {
        match self.kind {
            ProviderKind::Ollama => self.load_ollama().await,
            ProviderKind::LmStudio => self.load_lm_studio().await,
            ProviderKind::Custom => bail!("custom profiles do not use a local provider session"),
        }
    }

    async fn load_ollama(&mut self) -> Result<()> {
        let running: OllamaPs = self
            .get_json("/api/ps")
            .await
            .context("could not list running Ollama models")?;
        if running.models.iter().any(|entry| {
            let name = entry
                .name
                .as_deref()
                .or(entry.model.as_deref())
                .unwrap_or_default();
            ollama_model_matches(name, &self.model)
        }) {
            return Ok(());
        }

        let path = if self.operation == "embeddings" {
            "/api/embed"
        } else {
            "/api/generate"
        };
        let keep_alive_seconds = ollama_keep_alive_seconds(self.unload_after_seconds);
        let body = if self.operation == "embeddings" {
            serde_json::json!({
                "model": self.model,
                "input": "cfbrouter model lifecycle probe",
                "keep_alive": format!("{keep_alive_seconds}s"),
            })
        } else {
            serde_json::json!({
                "model": self.model,
                "keep_alive": format!("{keep_alive_seconds}s"),
            })
        };
        self.post_json(path, &body)
            .await
            .context("could not load the Ollama model")?;
        self.owned_model = Some(OwnedModel::Ollama(self.model.clone()));
        Ok(())
    }

    async fn load_lm_studio(&mut self) -> Result<()> {
        let models: LmStudioModels = self
            .get_json("/api/v1/models")
            .await
            .context("could not list LM Studio models")?;
        if let Some(model) = models.models.iter().find(|model| model.key == self.model)
            && model
                .loaded_instances
                .iter()
                .any(|instance| !instance.id.trim().is_empty())
        {
            return Ok(());
        }

        let response = self
            .post_json(
                "/api/v1/models/load",
                &serde_json::json!({ "model": self.model }),
            )
            .await
            .context("could not load the LM Studio model")?;
        let loaded: LmStudioLoadResponse = response
            .json()
            .await
            .context("LM Studio returned an invalid model load response")?;
        if loaded.instance_id.trim().is_empty() {
            bail!("LM Studio returned an empty model instance ID");
        }
        self.owned_model = Some(OwnedModel::LmStudio(loaded.instance_id));
        Ok(())
    }

    async fn unload_model(&self, owned_model: OwnedModel) -> Result<()> {
        match owned_model {
            OwnedModel::Ollama(model) => {
                let path = if self.operation == "embeddings" {
                    "/api/embed"
                } else {
                    "/api/generate"
                };
                let body = if self.operation == "embeddings" {
                    serde_json::json!({
                        "model": model,
                        "input": "cfbrouter model lifecycle probe",
                        "keep_alive": "0",
                    })
                } else {
                    serde_json::json!({
                        "model": model,
                        "keep_alive": "0",
                    })
                };
                self.post_json(path, &body).await?;
            }
            OwnedModel::LmStudio(instance_id) => {
                self.post_json(
                    "/api/v1/models/unload",
                    &serde_json::json!({ "instance_id": instance_id }),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn has_no_loaded_models(&self) -> Result<bool> {
        match self.kind {
            ProviderKind::Ollama => {
                let running: OllamaPs = self.get_json("/api/ps").await?;
                Ok(running.models.is_empty())
            }
            ProviderKind::LmStudio => {
                let models: LmStudioModels = self.get_json("/api/v1/models").await?;
                Ok(models
                    .models
                    .iter()
                    .all(|model| model.loaded_instances.is_empty()))
            }
            ProviderKind::Custom => Ok(false),
        }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T> {
        let response = self
            .authorize(self.client.get(self.url(path)))
            .send()
            .await?;
        json_response(response).await
    }

    async fn post_json(&self, path: &str, body: &serde_json::Value) -> Result<Response> {
        let response = self
            .authorize(self.client.post(self.url(path)).json(body))
            .send()
            .await?;
        if !response.status().is_success() {
            let status = response.status();
            bail!("local provider returned HTTP {status}");
        }
        Ok(response)
    }

    fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(token) = &self.bearer_token {
            request.bearer_auth(token)
        } else {
            request
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn discovery_path(&self) -> &'static str {
        match self.kind {
            ProviderKind::Ollama => "/api/tags",
            ProviderKind::LmStudio => "/api/v1/models",
            ProviderKind::Custom => "/health",
        }
    }
}

async fn json_response<T: for<'de> Deserialize<'de>>(response: Response) -> Result<T> {
    let status = response.status();
    if status != StatusCode::OK {
        bail!("local provider returned HTTP {status}");
    }
    response
        .json()
        .await
        .context("local provider returned invalid JSON")
}

async fn read_bearer_token(path: Option<&PathBuf>) -> Result<Option<String>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let token = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("could not read local bearer token file {}", path.display()))?;
    let token = token.trim();
    if token.is_empty() {
        bail!("local bearer token file is empty");
    }
    Ok(Some(token.to_owned()))
}

fn ollama_model_matches(running: &str, requested: &str) -> bool {
    running == requested
        || running.strip_suffix(":latest") == Some(requested)
        || requested.strip_suffix(":latest") == Some(running)
}

fn ollama_keep_alive_seconds(unload_after_seconds: u64) -> u64 {
    unload_after_seconds.max(1).saturating_add(30)
}

#[derive(Debug, Deserialize)]
struct OllamaPs {
    #[serde(default)]
    models: Vec<OllamaRunningModel>,
}

#[derive(Debug, Deserialize)]
struct OllamaRunningModel {
    name: Option<String>,
    model: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LmStudioModels {
    #[serde(default)]
    models: Vec<LmStudioModel>,
}

#[derive(Debug, Deserialize)]
struct LmStudioModel {
    key: String,
    #[serde(default)]
    loaded_instances: Vec<LmStudioInstance>,
}

#[derive(Debug, Deserialize)]
struct LmStudioInstance {
    id: String,
}

#[derive(Debug, Deserialize)]
struct LmStudioLoadResponse {
    instance_id: String,
}

#[cfg(test)]
mod tests {
    use super::{ProviderSession, ollama_model_matches};
    use crate::config::{ProfileConfig, ProviderKind};
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use tokio::{net::TcpListener, sync::mpsc};

    #[test]
    fn ollama_matching_treats_latest_as_the_default_tag() {
        assert!(ollama_model_matches("qwen3:latest", "qwen3"));
        assert!(ollama_model_matches("qwen3", "qwen3:latest"));
        assert!(!ollama_model_matches("qwen3:8b", "qwen3"));
    }

    async fn lm_studio(preloaded: bool) -> (ProviderSession, mpsc::UnboundedReceiver<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = ProfileConfig {
            provider: ProviderKind::LmStudio,
            model: "publisher/model".to_owned(),
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            ..ProfileConfig::default()
        };
        let (load, requests) = mpsc::unbounded_channel();
        let unload = load.clone();
        let app = Router::new()
            .route(
                "/api/v1/models",
                get(move || async move {
                    let instances = if preloaded {
                        json!([{"id":"user-model"}])
                    } else {
                        json!([])
                    };
                    Json(json!({"models":[{"key":"publisher/model","loaded_instances":instances}]}))
                }),
            )
            .route(
                "/api/v1/models/load",
                post(move |Json(body): Json<Value>| async move {
                    load.send(body).unwrap();
                    Json(json!({"instance_id":"instance-42"}))
                }),
            )
            .route(
                "/api/v1/models/unload",
                post(move |Json(body): Json<Value>| async move {
                    unload.send(body).unwrap();
                    Json(json!({}))
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (ProviderSession::new(&profile).await.unwrap(), requests)
    }

    #[tokio::test]
    async fn lm_studio_loads_and_unloads_only_its_instance_id() {
        let (mut session, mut requests) = lm_studio(false).await;
        session.load_model().await.unwrap();
        assert!(session.stop().await);
        assert_eq!(
            requests.try_recv().unwrap(),
            json!({"model":"publisher/model"})
        );
        assert_eq!(
            requests.try_recv().unwrap(),
            json!({"instance_id":"instance-42"})
        );
        assert!(requests.is_empty());
    }

    #[tokio::test]
    async fn lm_studio_leaves_existing_models_and_server_running() {
        let (mut session, requests) = lm_studio(true).await;
        session.load_model().await.unwrap();
        assert!(!session.stop().await);
        assert!(requests.is_empty());
    }
}
