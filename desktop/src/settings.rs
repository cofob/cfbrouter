use cofob_design_system::{Button, ButtonVariant, Checkbox, Select, TextField, TextFieldState};
use gpui::{
    App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Styled as _,
    Window, div,
};
use serde_json::{Map, Value, json};
use std::str::FromStr;

const GLOBAL_FIELDS: &[FieldSpec] = &[
    FieldSpec::new("server_url", "Server URL", ""),
    FieldSpec::new("idle_policy", "Idle policy (user or dedicated)", "user"),
    FieldSpec::new("name", "Agent name", ""),
    FieldSpec::new("state_dir", "State directory", ""),
    FieldSpec::new("user_idle_minutes", "User idle minutes", "15"),
    FieldSpec::new("cpu_limit_percent", "CPU limit percent", "20"),
    FieldSpec::new("gpu_limit_percent", "GPU limit percent", "10"),
    FieldSpec::new("sample_window_seconds", "Sample window seconds", "60"),
    FieldSpec::new("min_system_memory_mb", "Minimum system memory (MB)", "1024"),
];

const PROFILE_FIELDS: &[FieldSpec] = &[
    FieldSpec::new("id", "Profile ID", ""),
    FieldSpec::new("model", "Model", ""),
    FieldSpec::new("operation", "Operation", ""),
    FieldSpec::new("resource_group", "Resource group", ""),
    FieldSpec::new("streaming", "Streaming (true or false)", "false"),
    FieldSpec::new("base_url", "Local base URL", ""),
    FieldSpec::new("path", "Custom path (optional)", ""),
    FieldSpec::new("command", "Start command", ""),
    FieldSpec::with_help(
        "args",
        "Start arguments (JSON array)",
        "[]",
        "Enter a JSON array of strings, for example [\"--port\", \"8080\"].",
    ),
    FieldSpec::new("stop_command", "Stop command (optional)", ""),
    FieldSpec::with_help(
        "stop_args",
        "Stop arguments (JSON array)",
        "[]",
        "Enter a JSON array of strings.",
    ),
    FieldSpec::new("stop_timeout_seconds", "Stop timeout (seconds)", "10"),
    FieldSpec::with_help(
        "env",
        "Environment variables (JSON object)",
        "{}",
        "Enter a JSON object with string keys and values.",
    ),
    FieldSpec::new("working_directory", "Working directory (optional)", ""),
    FieldSpec::new("readiness_path", "Readiness path", "/health"),
    FieldSpec::new("startup_timeout_seconds", "Startup timeout (seconds)", "60"),
    FieldSpec::new("unload_after_seconds", "Unload after (seconds)", "300"),
    FieldSpec::new("min_vram_mb", "Minimum VRAM (MB)", "0"),
    FieldSpec::new("min_system_memory_mb", "Minimum system memory (MB)", "1024"),
    FieldSpec::new("requires_gpu", "Requires GPU (true or false)", "true"),
    FieldSpec::new(
        "local_bearer_token_file",
        "Local bearer token file (optional)",
        "",
    ),
    FieldSpec::new(
        "inherit_output",
        "Inherit process output (true or false)",
        "false",
    ),
];

#[derive(Clone, Copy)]
struct FieldSpec {
    key: &'static str,
    label: &'static str,
    default: &'static str,
    help: Option<&'static str>,
}

impl FieldSpec {
    const fn new(key: &'static str, label: &'static str, default: &'static str) -> Self {
        Self {
            key,
            label,
            default,
            help: None,
        }
    }

    const fn with_help(
        key: &'static str,
        label: &'static str,
        default: &'static str,
        help: &'static str,
    ) -> Self {
        Self {
            key,
            label,
            default,
            help: Some(help),
        }
    }
}

struct Input {
    spec: FieldSpec,
    state: Entity<TextFieldState>,
}

impl Input {
    fn new(
        spec: FieldSpec,
        source: Option<&Value>,
        window: &mut Window,
        cx: &mut Context<super::Dashboard>,
    ) -> Self {
        let value = source.map_or_else(|| spec.default.to_owned(), display_value);
        Self {
            spec,
            state: cx.new(|cx| TextFieldState::new(window, cx).default_value(value, window, cx)),
        }
    }

    fn render(&self, cx: &App) -> impl IntoElement {
        if self.spec.key == "idle_policy" {
            let state = self.state.clone();
            return div().child(
                Select::new("idle-policy")
                    .label(self.spec.label)
                    .options([("user", "User"), ("dedicated", "Dedicated")])
                    .value(self.value(cx))
                    .on_value_change(move |value, window, cx| {
                        state.update(cx, |state, cx| state.set_value(value.clone(), window, cx));
                    }),
            );
        }
        if matches!(
            self.spec.key,
            "streaming" | "requires_gpu" | "inherit_output"
        ) {
            let state = self.state.clone();
            let id = format!("{}-{:?}", self.spec.key, self.state.entity_id());
            return div().child(
                Checkbox::new(id, self.spec.label)
                    .checked(self.value(cx) == "true")
                    .on_checked_change(move |checked, window, cx| {
                        state.update(cx, |state, cx| {
                            state.set_value(checked.to_string(), window, cx);
                        });
                    }),
            );
        }
        let mut row = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(TextField::new(&self.state).label(self.spec.label));
        if let Some(help) = self.spec.help {
            row = row.child(div().text_sm().child(help));
        }
        row
    }

    fn value(&self, cx: &App) -> String {
        self.state.read(cx).value(cx).to_string()
    }
}

struct ProfileForm {
    fields: Vec<Input>,
}

impl ProfileForm {
    fn from_json(value: &Value, window: &mut Window, cx: &mut Context<super::Dashboard>) -> Self {
        let fields = PROFILE_FIELDS
            .iter()
            .copied()
            .map(|spec| Input::new(spec, value.get(spec.key), window, cx))
            .collect();
        Self { fields }
    }

    fn value(&self, cx: &App) -> Result<Value, String> {
        let raw = |key| field_value(&self.fields, key, cx);
        Ok(json!({
            "id": raw("id"),
            "model": raw("model"),
            "operation": raw("operation"),
            "resource_group": raw("resource_group"),
            "streaming": parse_field::<bool>(&self.fields, "streaming", cx)?,
            "base_url": raw("base_url"),
            "path": optional_field(&self.fields, "path", cx),
            "command": raw("command"),
            "args": parse_json_field::<Vec<String>>(&self.fields, "args", cx)?,
            "stop_command": optional_field(&self.fields, "stop_command", cx),
            "stop_args": parse_json_field::<Vec<String>>(&self.fields, "stop_args", cx)?,
            "stop_timeout_seconds": parse_field::<u64>(&self.fields, "stop_timeout_seconds", cx)?,
            "env": parse_json_field::<std::collections::BTreeMap<String, String>>(&self.fields, "env", cx)?,
            "working_directory": optional_field(&self.fields, "working_directory", cx),
            "readiness_path": raw("readiness_path"),
            "startup_timeout_seconds": parse_field::<u64>(&self.fields, "startup_timeout_seconds", cx)?,
            "unload_after_seconds": parse_field::<u64>(&self.fields, "unload_after_seconds", cx)?,
            "min_vram_mb": parse_field::<u64>(&self.fields, "min_vram_mb", cx)?,
            "min_system_memory_mb": parse_field::<u64>(&self.fields, "min_system_memory_mb", cx)?,
            "requires_gpu": parse_field::<bool>(&self.fields, "requires_gpu", cx)?,
            "local_bearer_token_file": optional_field(&self.fields, "local_bearer_token_file", cx),
            "inherit_output": parse_field::<bool>(&self.fields, "inherit_output", cx)?,
        }))
    }
}

pub(super) struct Settings {
    fields: Vec<Input>,
    profiles: Vec<ProfileForm>,
}

impl Settings {
    pub(super) fn from_json(
        value: &Value,
        window: &mut Window,
        cx: &mut Context<super::Dashboard>,
    ) -> Self {
        let fields = GLOBAL_FIELDS
            .iter()
            .copied()
            .map(|spec| Input::new(spec, value.get(spec.key), window, cx))
            .collect();
        let profiles = value
            .get("profiles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|profile| ProfileForm::from_json(profile, window, cx))
            .collect();
        Self { fields, profiles }
    }

    pub(super) fn value(&self, cx: &App) -> Result<Value, String> {
        let raw = |key| field_value(&self.fields, key, cx);
        let idle_policy = raw("idle_policy");
        if idle_policy != "user" && idle_policy != "dedicated" {
            return Err("Idle policy must be user or dedicated".into());
        }
        let cpu_limit_percent = parse_field::<f32>(&self.fields, "cpu_limit_percent", cx)?;
        let gpu_limit_percent = parse_field::<f32>(&self.fields, "gpu_limit_percent", cx)?;
        if !cpu_limit_percent.is_finite() || !gpu_limit_percent.is_finite() {
            return Err("CPU and GPU limits must be finite numbers".into());
        }
        let profiles = self
            .profiles
            .iter()
            .map(|profile| profile.value(cx))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({
            "server_url": optional_field(&self.fields, "server_url", cx),
            "idle_policy": idle_policy,
            "name": optional_field(&self.fields, "name", cx),
            "state_dir": optional_field(&self.fields, "state_dir", cx),
            "user_idle_minutes": parse_field::<u64>(&self.fields, "user_idle_minutes", cx)?,
            "cpu_limit_percent": cpu_limit_percent,
            "gpu_limit_percent": gpu_limit_percent,
            "sample_window_seconds": parse_field::<u64>(&self.fields, "sample_window_seconds", cx)?,
            "min_system_memory_mb": parse_field::<u64>(&self.fields, "min_system_memory_mb", cx)?,
            "profiles": profiles,
        }))
    }

    pub(super) fn form(&self, cx: &mut Context<super::Dashboard>) -> Div {
        let mut form = div()
            .flex()
            .flex_col()
            .gap_6()
            .child(div().text_xl().child("Global settings"));
        for field in &self.fields {
            form = form.child(field.render(cx));
        }

        form = form.child(div().text_xl().child("Profiles"));
        for (index, profile) in self.profiles.iter().enumerate() {
            let header = div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_lg().child(format!("Profile {}", index + 1)))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            Button::new(format!("profile-up-{index}"), "Move up")
                                .variant(ButtonVariant::Secondary)
                                .disabled(index == 0)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(settings) = &mut this.settings {
                                        settings.move_profile(index, index.saturating_sub(1));
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(format!("profile-down-{index}"), "Move down")
                                .variant(ButtonVariant::Secondary)
                                .disabled(index + 1 == self.profiles.len())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(settings) = &mut this.settings {
                                        settings.move_profile(index, index + 1);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(format!("profile-remove-{index}"), "Remove")
                                .variant(ButtonVariant::Danger)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(settings) = &mut this.settings {
                                        settings.remove_profile(index);
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            let mut card = div()
                .flex()
                .flex_col()
                .gap_4()
                .p_4()
                .border_1()
                .rounded_md()
                .child(header);
            for field in &profile.fields {
                card = card.child(field.render(cx));
            }
            form = form.child(card);
        }

        form.child(
            Button::new("profile-add", "Add profile")
                .variant(ButtonVariant::Secondary)
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(settings) = &mut this.settings {
                        settings.add_profile(window, cx);
                    }
                    cx.notify();
                })),
        )
    }

    fn add_profile(&mut self, window: &mut Window, cx: &mut Context<super::Dashboard>) {
        self.profiles.push(ProfileForm::from_json(
            &Value::Object(Map::new()),
            window,
            cx,
        ));
    }

    fn remove_profile(&mut self, index: usize) {
        if index < self.profiles.len() {
            self.profiles.remove(index);
        }
    }

    fn move_profile(&mut self, from: usize, to: usize) {
        if from < self.profiles.len() && to < self.profiles.len() && from != to {
            let profile = self.profiles.remove(from);
            self.profiles.insert(to, profile);
        }
    }
}

fn display_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        _ => value.to_string(),
    }
}

fn field_value(fields: &[Input], key: &str, cx: &App) -> String {
    fields
        .iter()
        .find(|field| field.spec.key == key)
        .map_or_else(String::new, |field| field.value(cx))
}

fn optional_field(fields: &[Input], key: &str, cx: &App) -> Option<String> {
    let value = field_value(fields, key, cx);
    (!value.trim().is_empty()).then_some(value)
}

fn parse_field<T>(fields: &[Input], key: &str, cx: &App) -> Result<T, String>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    let field = fields
        .iter()
        .find(|field| field.spec.key == key)
        .ok_or_else(|| format!("Missing settings field {key}"))?;
    parse_text(field.spec.label, &field.value(cx))
}

fn parse_text<T>(label: &str, raw: &str) -> Result<T, String>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    raw.trim()
        .parse()
        .map_err(|error| format!("{label}: {error}"))
}

fn parse_json_field<T>(fields: &[Input], key: &str, cx: &App) -> Result<T, String>
where
    T: serde::de::DeserializeOwned,
{
    let field = fields
        .iter()
        .find(|field| field.spec.key == key)
        .ok_or_else(|| format!("Missing settings field {key}"))?;
    serde_json::from_str(&field.value(cx))
        .map_err(|error| format!("{} must be valid JSON: {error}", field.spec.label))
}

#[cfg(test)]
mod tests {
    use super::{GLOBAL_FIELDS, PROFILE_FIELDS, parse_text};

    #[test]
    fn form_covers_every_config_field() {
        assert_eq!(GLOBAL_FIELDS.len(), 9);
        assert_eq!(PROFILE_FIELDS.len(), 22);
    }

    #[test]
    fn scalar_values_parse_with_field_context() {
        assert_eq!(parse_text::<u64>("Idle minutes", "15").unwrap(), 15);
        assert!(
            parse_text::<u64>("Idle minutes", "many")
                .unwrap_err()
                .contains("Idle minutes")
        );
    }
}
