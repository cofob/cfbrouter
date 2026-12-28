use super::{Button, ButtonVariant, Dashboard, Discovery};
use cofob_design_system::{Checkbox, SegmentedControl, StatusIndicator, Tone};
use gpui::{Context, Div, ParentElement as _, SharedString, Styled as _, div};

impl Discovery {
    pub(super) fn summary(&self) -> Div {
        let count = self
            .catalog
            .engines
            .iter()
            .map(|engine| engine.models.len())
            .sum::<usize>();
        let text = if self.task.is_some() {
            "Looking for local models…".into()
        } else if self.error.is_some() || count == 0 {
            "No models found yet. You can search again or add a profile manually in the next step."
                .into()
        } else {
            let names = self
                .catalog
                .engines
                .iter()
                .filter(|engine| !engine.models.is_empty())
                .map(super::catalog::Engine::name)
                .collect::<Vec<_>>()
                .join(" and ");
            let noun = if count == 1 { "model" } else { "models" };
            format!("Found {count} local {noun} in {names}. Choose which to use in the next step.")
        };
        div().mt_2().text_sm().child(text)
    }

    pub(super) fn models(&self, cx: &mut Context<Dashboard>) -> Div {
        let scanning = self.task.is_some();
        let mut list = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .child("Select models to share. They stay unloaded until a request arrives."),
            )
            .child(
                Button::new(
                    "rescan",
                    if scanning {
                        "Looking for models…"
                    } else {
                        "Search again"
                    },
                )
                .variant(ButtonVariant::Secondary)
                .loading(scanning)
                .on_click(cx.listener(|this, _, _, cx| this.scan(cx))),
            );
        if let Some(error) = &self.error {
            return list.child(error.clone());
        }
        for (index, engine) in self.catalog.engines.iter().enumerate() {
            let (status, tone) = match engine.status.as_str() {
                "online" => ("Online", Tone::Success),
                "offline" => ("Stopped", Tone::Neutral),
                "missing" => ("Not found", Tone::Neutral),
                _ => ("Unavailable", Tone::Warning),
            };
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(engine.name().to_owned())
                    .child(StatusIndicator::new(status).tone(tone)),
            );
            if engine.models.is_empty() {
                let help = match engine.status.as_str() {
                    "online" => {
                        "No models installed. Download a model in the engine, then search again."
                    }
                    "missing" => "Install the engine or add a server manually.",
                    "offline" => "Start the local server, then search again.",
                    _ => {
                        "Check the server or add a profile manually for a custom port or API token."
                    }
                };
                list = list.child(div().text_sm().child(help));
            }
            for (i, model) in engine.models.iter().enumerate() {
                list = list.child(model_row(index, i, model, cx));
            }
        }
        list
    }
}

impl Dashboard {
    fn catalog_model(&mut self, engine: usize, model: usize) -> Option<&mut super::catalog::Model> {
        self.wizard
            .as_mut()?
            .discovery
            .catalog
            .engines
            .get_mut(engine)?
            .models
            .get_mut(model)
    }
}

fn model_row(
    index: usize,
    i: usize,
    model: &super::catalog::Model,
    cx: &mut Context<Dashboard>,
) -> Div {
    let view = cx.weak_entity();
    let gpu_view = cx.weak_entity();
    let mut checkbox = Checkbox::new(format!("model-{index}-{i}"), model.name.clone())
        .checked(model.selected)
        .on_checked_change(move |checked, _, cx| {
            let _ = view.update(cx, |this, cx| {
                if let Some(model) = this.catalog_model(index, i) {
                    model.selected = checked;
                    cx.notify();
                }
            });
        });
    if !model.selected {
        checkbox = checkbox.description(if model.operation == "embeddings" {
            "Embeddings"
        } else {
            "Chat"
        });
    }
    let mut row = div().flex().flex_col().gap_2().child(checkbox);
    if model.selected {
        row = row.child(
            SegmentedControl::new(format!("operation-{index}-{i}"), "Operation")
                .label_hidden(true)
                .full_width(true)
                .options([("chat.completions", "Chat"), ("embeddings", "Embeddings")])
                .value(model.operation.clone())
                .on_value_change(cx.listener(move |this, value: &SharedString, _, cx| {
                    if let Some(model) = this.catalog_model(index, i) {
                        model.operation = value.to_string();
                        cx.notify();
                    }
                })),
        );
        row = row.child(
            Checkbox::new(format!("gpu-{index}-{i}"), "Require GPU")
                .checked(!model.cpu_only)
                .on_checked_change(move |checked, _, cx| {
                    let _ = gpu_view.update(cx, |this, cx| {
                        if let Some(model) = this.catalog_model(index, i) {
                            model.cpu_only = !checked;
                            cx.notify();
                        }
                    });
                }),
        );
    }
    row
}
