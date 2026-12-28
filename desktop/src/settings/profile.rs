use super::{Input, PROFILE_FIELDS, field_value, parse_text};
use cofob_design_system::{Select, TextField};
use gpui::{App, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const CUSTOM: &str = "custom";
const OLLAMA: &str = "ollama";
const LM_STUDIO: &str = "lm_studio";
const OLLAMA_URL: &str = "http://127.0.0.1:11434";
const LM_STUDIO_URL: &str = "http://127.0.0.1:1234";
const CHAT: &str = "chat.completions";
const EMBEDDINGS: &str = "embeddings";

const MANAGED_HIDDEN: &[&str] = &[
    "path",
    "command",
    "args",
    "stop_command",
    "stop_args",
    "stop_timeout_seconds",
    "env",
    "working_directory",
    "readiness_path",
    "inherit_output",
];

pub(super) struct ProfileForm {
    fields: Vec<Input>,
}

impl ProfileForm {
    pub(super) fn from_json(
        value: &Value,
        window: &mut Window,
        cx: &mut Context<super::super::Dashboard>,
    ) -> Self {
        let fields = PROFILE_FIELDS
            .iter()
            .copied()
            .map(|spec| Input::new(spec, value.get(spec.key), window, cx))
            .collect::<Vec<_>>();
        let mut form = Self { fields };
        form.normalize_loaded(window, cx);
        form
    }

    fn normalize_loaded(&mut self, window: &mut Window, cx: &mut Context<super::super::Dashboard>) {
        let provider = loaded_provider_from_fields(&self.fields, cx);
        self.set_field("provider", &provider, window, cx);
        if is_managed(&provider) {
            let base_url = field_value(&self.fields, "base_url", cx);
            if base_url.trim().is_empty() {
                self.set_field("base_url", default_base_url(&provider), window, cx);
            }
            let operation = field_value(&self.fields, "operation", cx);
            if operation.trim().is_empty() {
                self.set_field("operation", CHAT, window, cx);
            }
        }
    }

    pub(super) fn identity(&self, cx: &App) -> Value {
        let mut value = json!({});
        for key in ["id", "model", "operation", "base_url", "provider"] {
            value[key] = field_value(&self.fields, key, cx).into();
        }
        value
    }

    pub(super) fn name(&self, cx: &App) -> String {
        field_value(&self.fields, "id", cx)
    }

    pub(super) fn value(&self, cx: &App) -> Result<Value, String> {
        profile_json(&collect_values(&self.fields, cx), lm_studio_supported())
    }

    pub(super) fn render(
        &self,
        index: usize,
        cx: &mut Context<super::super::Dashboard>,
    ) -> impl IntoElement {
        let provider = loaded_provider_from_fields(&self.fields, cx);
        let operation = field_value(&self.fields, "operation", cx);
        let mut card = div().flex().flex_col().gap_2();
        card = card.child(Self::provider_select(index, &provider, cx));
        if is_managed(&provider) {
            card = card.child(
                div()
                    .text_sm()
                    .child("Use a downloaded model. The agent loads it when work arrives."),
            );
        }
        if provider == LM_STUDIO && !lm_studio_supported() {
            card = card.child(
                div()
                    .text_sm()
                    .child("LM Studio profiles can be saved on macOS only."),
            );
        }
        for field in &self.fields {
            if field.spec.key == "provider" {
                continue;
            }
            if !field_visible(&provider, field.spec.key, &operation) {
                continue;
            }
            if is_managed(&provider) && field.spec.key == "operation" {
                card = card.child(Self::operation_select(index, &operation, cx));
                continue;
            }
            if is_managed(&provider) && field.spec.key == "base_url" {
                card = card.child(managed_base_url(field, &provider));
                continue;
            }
            card = card.child(field.render(cx));
        }
        let layout = if is_managed(&provider) {
            operation.as_str()
        } else {
            "custom"
        };
        crate::motion::enter(card, format!("profile-{index}-{provider}-{layout}"))
    }

    fn provider_select(
        index: usize,
        provider: &str,
        cx: &mut Context<super::super::Dashboard>,
    ) -> impl IntoElement {
        let mut options = vec![
            (CUSTOM.to_owned(), "Custom".to_owned()),
            (OLLAMA.to_owned(), "Ollama".to_owned()),
        ];
        if lm_studio_supported() || provider == LM_STUDIO {
            options.push((LM_STUDIO.to_owned(), "LM Studio".to_owned()));
        }
        Select::new(format!("profile-provider-{index}"))
            .label("Provider")
            .options(options)
            .value(provider.to_owned())
            .on_value_change(cx.listener(move |this, value: &SharedString, window, cx| {
                if let Some(settings) = &mut this.settings {
                    settings.set_profile_provider(index, value.as_ref(), window, cx);
                }
                cx.notify();
            }))
    }

    fn operation_select(
        index: usize,
        operation: &str,
        cx: &mut Context<super::super::Dashboard>,
    ) -> impl IntoElement {
        let mut options = vec![
            (CHAT.to_owned(), "Chat".to_owned()),
            (EMBEDDINGS.to_owned(), "Embeddings".to_owned()),
        ];
        if operation != CHAT && operation != EMBEDDINGS && !operation.is_empty() {
            options.push((operation.to_owned(), operation.to_owned()));
        }
        let current = if operation.is_empty() {
            CHAT.to_owned()
        } else {
            operation.to_owned()
        };
        Select::new(format!("profile-operation-{index}"))
            .label("Operation")
            .options(options)
            .value(current)
            .on_value_change(cx.listener(move |this, value: &SharedString, window, cx| {
                if let Some(settings) = &mut this.settings {
                    settings.set_profile_operation(index, value.as_ref(), window, cx);
                }
                cx.notify();
            }))
    }

    pub(super) fn set_provider(
        &mut self,
        provider: &str,
        window: &mut Window,
        cx: &mut Context<super::super::Dashboard>,
    ) {
        let previous = loaded_provider_from_fields(&self.fields, cx);
        let provider = normalize_provider(provider).to_owned();
        if previous == provider {
            return;
        }
        self.set_field("provider", &provider, window, cx);
        let base_url = field_value(&self.fields, "base_url", cx);
        if should_replace_base_url(&previous, &base_url) {
            self.set_field("base_url", default_base_url(&provider), window, cx);
        }
        if is_managed(&provider) {
            let operation = field_value(&self.fields, "operation", cx);
            if operation.trim().is_empty() {
                self.set_field("operation", CHAT, window, cx);
            }
        }
    }

    pub(super) fn set_operation(
        &mut self,
        operation: &str,
        window: &mut Window,
        cx: &mut Context<super::super::Dashboard>,
    ) {
        self.set_field("operation", operation, window, cx);
        if operation == EMBEDDINGS {
            self.set_field("streaming", "false", window, cx);
        }
    }

    fn set_field(
        &mut self,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<super::super::Dashboard>,
    ) {
        if let Some(field) = self.fields.iter().find(|field| field.spec.key == key) {
            let state = field.state.clone();
            state.update(cx, |state, cx| {
                state.set_value(value.to_owned(), window, cx);
            });
        }
    }
}

fn managed_base_url(field: &Input, provider: &str) -> impl IntoElement {
    let help = match provider {
        LM_STUDIO => "Server root, without /v1. Default is http://127.0.0.1:1234.",
        _ => "Server root, without /v1. Default is http://127.0.0.1:11434.",
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(TextField::new(&field.state).label("Server URL"))
        .child(div().text_sm().child(help))
}

fn lm_studio_supported() -> bool {
    cfg!(target_os = "macos")
}

fn normalize_provider(raw: &str) -> &'static str {
    match raw.trim() {
        OLLAMA => OLLAMA,
        LM_STUDIO => LM_STUDIO,
        _ => CUSTOM,
    }
}

fn is_managed(provider: &str) -> bool {
    matches!(provider, OLLAMA | LM_STUDIO)
}

fn default_base_url(provider: &str) -> &'static str {
    match provider {
        OLLAMA => OLLAMA_URL,
        LM_STUDIO => LM_STUDIO_URL,
        _ => "",
    }
}

fn field_visible(provider: &str, key: &str, operation: &str) -> bool {
    if key == "streaming" && operation == EMBEDDINGS {
        return false;
    }
    if is_managed(provider) {
        return !MANAGED_HIDDEN.contains(&key);
    }
    true
}

fn should_replace_base_url(previous: &str, base_url: &str) -> bool {
    let current = base_url.trim().trim_end_matches('/');
    current.is_empty() || current == default_base_url(previous)
}

fn normalize_managed_url(provider: &str, raw: &str) -> String {
    let mut url = raw.trim().trim_end_matches('/').to_owned();
    if url.is_empty() {
        return default_base_url(provider).to_owned();
    }
    if let Some(stripped) = url.strip_suffix("/v1") {
        url = stripped.trim_end_matches('/').to_owned();
    }
    url
}

fn collect_values(fields: &[Input], cx: &App) -> BTreeMap<String, String> {
    PROFILE_FIELDS
        .iter()
        .map(|spec| (spec.key.to_owned(), field_value(fields, spec.key, cx)))
        .collect()
}

fn loaded_provider_from_fields(fields: &[Input], cx: &App) -> String {
    normalize_provider(&field_value(fields, "provider", cx)).to_owned()
}

fn profile_json(values: &BTreeMap<String, String>, allow_lm_studio: bool) -> Result<Value, String> {
    let provider = normalize_provider(map_value(values, "provider"));
    if provider == LM_STUDIO && !allow_lm_studio {
        return Err("LM Studio profiles are available on macOS only".into());
    }
    let managed = is_managed(provider);
    let operation = map_value(values, "operation").trim();
    if managed && !matches!(operation, CHAT | EMBEDDINGS) {
        return Err("Operation must be chat.completions or embeddings".into());
    }
    let base_url = map_value(values, "base_url");
    let mut profile = json!({
        "id": map_value(values, "id"),
        "provider": provider,
        "model": map_value(values, "model"),
        "operation": operation,
        "resource_group": map_value(values, "resource_group"),
        "streaming": operation != EMBEDDINGS && parse_map::<bool>(values, "streaming", "Streaming")?,
        "base_url": if managed {normalize_managed_url(provider, base_url)} else {base_url.to_owned()},
        "startup_timeout_seconds": parse_map::<u64>(values, "startup_timeout_seconds", "Startup timeout (seconds)")?,
        "unload_after_seconds": parse_map::<u64>(values, "unload_after_seconds", "Unload after (seconds)")?,
        "min_vram_mb": parse_map::<u64>(values, "min_vram_mb", "Minimum VRAM (MB)")?,
        "min_system_memory_mb": parse_map::<u64>(values, "min_system_memory_mb", "Minimum system memory (MB)")?,
        "requires_gpu": parse_map::<bool>(values, "requires_gpu", "Requires GPU")?,
        "local_bearer_token_file": optional_map(values, "local_bearer_token_file"),
    });
    if !managed {
        profile["path"] = json!(optional_map(values, "path"));
        profile["command"] = json!(map_value(values, "command"));
        profile["args"] = json!(parse_json_map::<Vec<String>>(
            values,
            "args",
            "Start arguments"
        )?);
        profile["stop_command"] = json!(optional_map(values, "stop_command"));
        profile["stop_args"] = json!(parse_json_map::<Vec<String>>(
            values,
            "stop_args",
            "Stop arguments"
        )?);
        profile["stop_timeout_seconds"] = json!(parse_map::<u64>(
            values,
            "stop_timeout_seconds",
            "Stop timeout (seconds)"
        )?);
        profile["env"] = json!(parse_json_map::<BTreeMap<String, String>>(
            values,
            "env",
            "Environment variables"
        )?);
        profile["working_directory"] = json!(optional_map(values, "working_directory"));
        profile["readiness_path"] = json!(map_value(values, "readiness_path"));
        profile["inherit_output"] = json!(parse_map::<bool>(
            values,
            "inherit_output",
            "Inherit process output"
        )?);
    }
    Ok(profile)
}

fn map_value<'a>(values: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    values.get(key).map_or("", String::as_str)
}

fn optional_map(values: &BTreeMap<String, String>, key: &str) -> Option<String> {
    let value = map_value(values, key);
    (!value.trim().is_empty()).then(|| value.to_owned())
}

fn parse_map<T>(values: &BTreeMap<String, String>, key: &str, label: &str) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    parse_text(label, map_value(values, key))
}

fn parse_json_map<T>(values: &BTreeMap<String, String>, key: &str, label: &str) -> Result<T, String>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_str(map_value(values, key))
        .map_err(|error| format!("{label} must be valid JSON: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{
        CUSTOM, LM_STUDIO, LM_STUDIO_URL, OLLAMA, OLLAMA_URL, default_base_url, field_visible,
        normalize_managed_url, normalize_provider, profile_json, should_replace_base_url,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    fn custom_values() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("id".into(), "local-chat".into()),
            ("model".into(), "local-model".into()),
            ("operation".into(), "chat.completions".into()),
            ("resource_group".into(), "gpu-0".into()),
            ("streaming".into(), "true".into()),
            ("base_url".into(), "http://127.0.0.1:8000".into()),
            ("path".into(), String::new()),
            ("command".into(), "vllm".into()),
            ("args".into(), "[\"serve\"]".into()),
            ("stop_command".into(), String::new()),
            ("stop_args".into(), "[]".into()),
            ("stop_timeout_seconds".into(), "10".into()),
            ("env".into(), "{}".into()),
            ("working_directory".into(), String::new()),
            ("readiness_path".into(), "/health".into()),
            ("startup_timeout_seconds".into(), "60".into()),
            ("unload_after_seconds".into(), "300".into()),
            ("min_vram_mb".into(), "0".into()),
            ("min_system_memory_mb".into(), "1024".into()),
            ("requires_gpu".into(), "true".into()),
            ("local_bearer_token_file".into(), String::new()),
            ("inherit_output".into(), "false".into()),
        ])
    }

    fn managed_values(provider: &str, url: &str) -> BTreeMap<String, String> {
        let mut values = custom_values();
        values.insert("provider".into(), provider.into());
        values.insert("base_url".into(), url.into());
        values.insert("command".into(), String::new());
        values
    }

    #[test]
    fn missing_provider_is_custom() {
        assert_eq!(normalize_provider(""), CUSTOM);
        let mut values = custom_values();
        values.remove("provider");
        assert_eq!(profile_json(&values, true).unwrap()["provider"], CUSTOM);
    }

    #[test]
    fn managed_defaults_use_server_roots() {
        assert_eq!(default_base_url(OLLAMA), OLLAMA_URL);
        assert_eq!(default_base_url(LM_STUDIO), LM_STUDIO_URL);
        assert_eq!(
            normalize_managed_url(OLLAMA, "http://127.0.0.1:11434/v1/"),
            OLLAMA_URL
        );
        assert_eq!(normalize_managed_url(LM_STUDIO, ""), LM_STUDIO_URL);
    }

    #[test]
    fn managed_form_hides_launch_fields() {
        assert!(field_visible(CUSTOM, "command", "chat.completions"));
        assert!(!field_visible(OLLAMA, "command", "chat.completions"));
        assert!(!field_visible(OLLAMA, "readiness_path", "chat.completions"));
        assert!(!field_visible(OLLAMA, "path", "chat.completions"));
        assert!(field_visible(OLLAMA, "model", "chat.completions"));
        assert!(field_visible(OLLAMA, "streaming", "chat.completions"));
        assert!(!field_visible(OLLAMA, "streaming", "embeddings"));
        assert!(!field_visible(CUSTOM, "streaming", "embeddings"));
    }

    #[test]
    fn custom_profile_keeps_launch_fields() {
        let json = profile_json(&custom_values(), true).unwrap();
        assert_eq!(json["provider"], CUSTOM);
        assert_eq!(json["command"], "vllm");
        assert_eq!(json["args"], json!(["serve"]));
        assert_eq!(json["readiness_path"], "/health");
        assert_eq!(json["base_url"], "http://127.0.0.1:8000");
        assert!(json.get("path").unwrap().is_null());
    }

    #[test]
    fn ollama_profile_omits_launch_fields() {
        let json =
            profile_json(&managed_values(OLLAMA, "http://127.0.0.1:11434/v1"), true).unwrap();
        assert_eq!(json["provider"], OLLAMA);
        assert_eq!(json["base_url"], OLLAMA_URL);
        assert_eq!(json["model"], "local-model");
        assert_eq!(json["streaming"], true);
        assert!(json.get("command").is_none());
        assert!(json.get("args").is_none());
        assert!(json.get("env").is_none());
        assert!(json.get("working_directory").is_none());
        assert!(json.get("readiness_path").is_none());
        assert!(json.get("path").is_none());
    }

    #[test]
    fn embeddings_disable_streaming() {
        let mut values = managed_values(OLLAMA, OLLAMA_URL);
        values.insert("operation".into(), "embeddings".into());
        values.insert("streaming".into(), "true".into());
        let json = profile_json(&values, true).unwrap();
        assert_eq!(json["operation"], "embeddings");
        assert_eq!(json["streaming"], false);
    }

    #[test]
    fn lm_studio_is_rejected_off_macos() {
        let values = managed_values(LM_STUDIO, LM_STUDIO_URL);
        assert!(profile_json(&values, true).is_ok());
        let error = profile_json(&values, false).unwrap_err();
        assert!(error.contains("macOS"));
    }

    #[test]
    fn switching_provider_replaces_only_default_urls() {
        assert!(should_replace_base_url(CUSTOM, ""));
        assert!(should_replace_base_url(OLLAMA, OLLAMA_URL));
        assert!(!should_replace_base_url(OLLAMA, "http://127.0.0.1:11435"));
    }
}
