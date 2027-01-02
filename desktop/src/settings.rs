use crate::motion_button::Button;
mod profile;

use cofob_design_system::{
    ButtonVariant, Checkbox, SegmentedControl, Select, TextField, TextFieldState,
};
use gpui::{
    App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Styled as _,
    Window, div,
};
use profile::ProfileForm;
use serde_json::{Value, json};
use std::str::FromStr;

const GLOBAL_FIELDS: &[FieldSpec] = &[
    FieldSpec::new("server_url", "Server URL", ""),
    FieldSpec::new("idle_policy", "Idle policy", "user"),
    FieldSpec::new("name", "Agent name", ""),
    FieldSpec::new("state_dir", "State directory", ""),
    FieldSpec::new(
        "scheduling_checks",
        "Check idle, CPU, GPU, RAM and VRAM before jobs",
        "true",
    ),
    FieldSpec::new("max_parallelism", "Max parallel requests (1–32)", "1"),
    FieldSpec::new("user_idle_minutes", "User idle minutes", "15"),
    FieldSpec::new("cpu_limit_percent", "CPU limit percent", "20"),
    FieldSpec::new("gpu_limit_percent", "GPU limit percent", "10"),
    FieldSpec::new("sample_window_seconds", "Sample window seconds", "60"),
    FieldSpec::new("min_system_memory_mb", "Minimum system memory (MB)", "1024"),
];

pub(super) const PROFILE_FIELDS: &[FieldSpec] = &[
    FieldSpec::new("id", "Profile ID", ""),
    FieldSpec::new("provider", "Provider", "custom"),
    FieldSpec::new("model", "Model", ""),
    FieldSpec::new("operation", "Operation", ""),
    FieldSpec::new("resource_group", "Resource group", ""),
    FieldSpec::new("streaming", "Allow streaming", "false"),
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
    FieldSpec::new("requires_gpu", "Require GPU", "true"),
    FieldSpec::new(
        "local_bearer_token_file",
        "Local bearer token file (optional)",
        "",
    ),
    FieldSpec::new("inherit_output", "Inherit process output", "false"),
];

#[derive(Clone, Copy)]
pub(super) struct FieldSpec {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) default: &'static str,
    pub(super) help: Option<&'static str>,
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

pub(super) struct Input {
    pub(super) spec: FieldSpec,
    pub(super) state: Entity<TextFieldState>,
}

impl Input {
    pub(super) fn new(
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

    pub(super) fn render(&self, cx: &App) -> impl IntoElement {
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
            "streaming" | "requires_gpu" | "inherit_output" | "scheduling_checks"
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

    pub(super) fn value(&self, cx: &App) -> String {
        self.state.read(cx).value(cx).to_string()
    }
}

pub(super) struct Settings {
    tab: String,
    selected: usize,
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
        Self {
            tab: "general".into(),
            selected: 0,
            fields,
            profiles,
        }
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
            "scheduling_checks": parse_field::<bool>(&self.fields, "scheduling_checks", cx)?,
            "name": optional_field(&self.fields, "name", cx),
            "state_dir": optional_field(&self.fields, "state_dir", cx),
            "max_parallelism": parse_field::<u8>(&self.fields, "max_parallelism", cx)?,
            "user_idle_minutes": parse_field::<u64>(&self.fields, "user_idle_minutes", cx)?,
            "cpu_limit_percent": cpu_limit_percent,
            "gpu_limit_percent": gpu_limit_percent,
            "sample_window_seconds": parse_field::<u64>(&self.fields, "sample_window_seconds", cx)?,
            "min_system_memory_mb": parse_field::<u64>(&self.fields, "min_system_memory_mb", cx)?,
            "profiles": profiles,
        }))
    }

    pub(super) fn general(&self) -> bool {
        self.tab == "general"
    }

    pub(super) fn scroll_id(&self) -> String {
        format!("settings-{}-{}", self.tab, self.selected)
    }

    pub(super) fn tabs(&self, cx: &mut Context<super::Dashboard>) -> SegmentedControl {
        SegmentedControl::new("settings-tab", "Settings")
            .label_hidden(true)
            .full_width(true)
            .options([
                ("general", "General"),
                ("resources", "Resources"),
                ("profiles", "Models"),
            ])
            .value(self.tab.clone())
            .on_value_change(cx.listener(|this, tab: &gpui::SharedString, _, cx| {
                if let Some(settings) = &mut this.settings {
                    settings.tab = tab.to_string();
                    cx.notify();
                }
            }))
    }

    pub(super) fn form(&self, cx: &mut Context<super::Dashboard>) -> Div {
        let mut form = div().flex().flex_col().gap_3();
        if self.tab != "profiles" {
            for field in &self.fields {
                let general = matches!(
                    field.spec.key,
                    "server_url" | "idle_policy" | "name" | "state_dir"
                );
                if general == self.general() {
                    form = form.child(field.render(cx));
                }
            }
            return form;
        }
        form = form.child(
            Button::new("discover", "Find local models")
                .variant(ButtonVariant::Secondary)
                .on_click(cx.listener(|this, _, _, cx| this.find_models(cx))),
        );
        let add = Button::new("profile-add", "Add profile")
            .variant(ButtonVariant::Secondary)
            .on_click(cx.listener(|this, _, window, cx| {
                if let Some(settings) = &mut this.settings {
                    settings.add_profile(window, cx);
                    cx.notify();
                }
            }));
        let index = self.selected;
        if let Some(profile) = self.profiles.get(index) {
            let options = self
                .profiles
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let name = item.name(cx);
                    (
                        i.to_string(),
                        format!(
                            "{}. {}",
                            i + 1,
                            if name.is_empty() {
                                "New profile"
                            } else {
                                &name
                            }
                        ),
                    )
                })
                .collect::<Vec<_>>();
            form = form.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Select::new("selected-profile")
                                .options(options)
                                .value(index.to_string())
                                .on_value_change(cx.listener(
                                    |this, value: &gpui::SharedString, _, cx| {
                                        if let Some(settings) = &mut this.settings
                                            && let Ok(next) = value.parse::<usize>()
                                            && next < settings.profiles.len()
                                        {
                                            settings.selected = next;
                                            cx.notify();
                                        }
                                    },
                                )),
                        ),
                    )
                    .child(add),
            );
            let card = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .border_1()
                .rounded_md()
                .child(self.profile_header(index, cx))
                .child(profile.render(index, cx));
            form.child(card)
        } else {
            form.child("Add a model to start accepting inference requests.")
                .child(add)
        }
    }

    fn profile_header(&self, index: usize, cx: &mut Context<super::Dashboard>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().child(format!("Profile {}", index + 1)))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new(format!("profile-up-{index}"), "Up")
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
                        Button::new(format!("profile-down-{index}"), "Down")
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
            )
    }

    pub(super) fn policy(&self, cx: &App) -> Div {
        let mut form = div().flex().flex_col().gap_2();
        for field in &self.fields {
            if matches!(
                field.spec.key,
                "idle_policy"
                    | "user_idle_minutes"
                    | "cpu_limit_percent"
                    | "gpu_limit_percent"
                    | "min_system_memory_mb"
            ) {
                form = form.child(field.render(cx));
            }
        }
        form
    }

    pub(super) fn import(
        &mut self,
        profiles: Vec<Value>,
        manual: bool,
        window: &mut Window,
        cx: &mut Context<super::Dashboard>,
    ) {
        self.tab = "profiles".into();
        for profile in profiles {
            self.selected = self.profiles.len();
            self.profiles
                .push(ProfileForm::from_json(&profile, window, cx));
        }
        if manual {
            self.add_profile(window, cx);
        }
    }

    pub(super) fn server(
        &self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<super::Dashboard>,
    ) {
        if let Some(field) = self
            .fields
            .iter()
            .find(|input| input.spec.key == "server_url")
        {
            field
                .state
                .update(cx, |state, cx| state.set_value(url.to_owned(), window, cx));
        }
    }

    pub(super) fn current_profiles(&self, cx: &App) -> Vec<Value> {
        self.profiles.iter().map(|p| p.identity(cx)).collect()
    }

    fn add_profile(&mut self, window: &mut Window, cx: &mut Context<super::Dashboard>) {
        self.selected = self.profiles.len();
        self.profiles.push(ProfileForm::from_json(
            &json!({"resource_group": "gpu-0", "operation": "chat.completions", "streaming": true}),
            window,
            cx,
        ));
    }

    pub(super) fn set_profile_provider(
        &mut self,
        index: usize,
        provider: &str,
        window: &mut Window,
        cx: &mut Context<super::Dashboard>,
    ) {
        if let Some(profile) = self.profiles.get_mut(index) {
            profile.set_provider(provider, window, cx);
        }
    }

    pub(super) fn set_profile_operation(
        &mut self,
        index: usize,
        operation: &str,
        window: &mut Window,
        cx: &mut Context<super::Dashboard>,
    ) {
        if let Some(profile) = self.profiles.get_mut(index) {
            profile.set_operation(operation, window, cx);
        }
    }

    fn remove_profile(&mut self, index: usize) {
        if index < self.profiles.len() {
            self.profiles.remove(index);
            self.selected = index.min(self.profiles.len().saturating_sub(1));
        }
    }

    fn move_profile(&mut self, from: usize, to: usize) {
        if from < self.profiles.len() && to < self.profiles.len() && from != to {
            let profile = self.profiles.remove(from);
            self.profiles.insert(to, profile);
            self.selected = to;
        }
    }
}

pub(super) fn display_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        _ => value.to_string(),
    }
}

pub(super) fn field_value(fields: &[Input], key: &str, cx: &App) -> String {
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

pub(super) fn parse_text<T>(label: &str, raw: &str) -> Result<T, String>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    raw.trim()
        .parse()
        .map_err(|error| format!("{label}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{GLOBAL_FIELDS, PROFILE_FIELDS, parse_text};

    #[test]
    fn form_covers_every_config_field() {
        assert_eq!(GLOBAL_FIELDS.len(), 11);
        assert_eq!(PROFILE_FIELDS.len(), 23);
        assert_eq!(PROFILE_FIELDS[1].key, "provider");
        assert_eq!(PROFILE_FIELDS[1].default, "custom");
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
