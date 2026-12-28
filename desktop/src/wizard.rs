mod catalog;
mod models;

use super::{Action, Button, Dashboard, Settings, SettingsAction, control, motion};
pub(super) use catalog::Catalog;
use cofob_design_system::ButtonVariant;
use gpui::{
    AppContext as _, Context, Div, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Connect,
    Models,
    Policy,
    Import,
}

#[derive(Default)]
struct Discovery {
    catalog: Catalog,
    task: Option<Task<()>>,
    error: Option<String>,
}

pub(super) struct Wizard {
    page: Page,
    discovery: Discovery,
    pub(super) server: String,
}

impl Dashboard {
    pub(super) fn start_wizard(
        &mut self,
        value: &Value,
        bound: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let server = value["server_url"].as_str().unwrap_or_default().to_owned();
        self.url
            .update(cx, |field, cx| field.set_value(server.clone(), window, cx));
        self.settings = Some(Settings::from_json(value, window, cx));
        self.wizard = Some(Wizard {
            page: if bound { Page::Models } else { Page::Connect },
            discovery: Discovery::default(),
            server,
        });
        self.scan(cx);
    }

    pub(super) fn find_models(&mut self, cx: &mut Context<Self>) {
        self.wizard = Some(Wizard {
            page: Page::Import,
            discovery: Discovery::default(),
            server: String::new(),
        });
        self.message.clear();
        self.scan(cx);
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        let Some(wizard) = &mut self.wizard else {
            return;
        };
        let scan = &mut wizard.discovery;
        scan.error = None;
        let work = cx.background_spawn(async { control::discover() });
        scan.task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(wizard) = &mut this.wizard {
                    let scan = &mut wizard.discovery;
                    scan.task = None;
                    match result {
                        Ok(list) => scan.catalog.refresh(list),
                        Err(error) => scan.error = Some(error),
                    }
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn edit_models(&mut self, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(wizard), Some(settings)) = (&self.wizard, &mut self.settings) else {
            return;
        };
        let profiles = wizard
            .discovery
            .catalog
            .profiles(settings.current_profiles(cx));
        if profiles.is_empty() && !manual {
            self.message = "These models are already configured.".into();
        } else {
            settings.import(profiles, manual, window, cx);
            self.wizard = None;
            self.message.clear();
        }
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        let (Some(wizard), Some(settings)) = (&self.wizard, &self.settings) else {
            return;
        };
        match settings.value(cx) {
            Ok(mut value) => {
                let profiles = wizard.discovery.catalog.profiles(Vec::new());
                if profiles.is_empty() {
                    return;
                }
                value["profiles"] = profiles.into();
                self.settings_action = Some(SettingsAction::Saving);
                self.message = "Saving settings…".into();
                let _ = self.commands.send(Action::Save(value));
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }
}

impl Wizard {
    pub(super) fn connected(
        &mut self,
        settings: &Settings,
        window: &mut Window,
        cx: &mut Context<Dashboard>,
    ) {
        settings.server(&self.server, window, cx);
        self.page = Page::Models;
    }

    pub(super) fn size(&self, pending: bool) -> (u16, u16) {
        match self.page {
            Page::Connect if pending => (440, 640),
            Page::Connect => (440, 410),
            Page::Policy => (460, if cfg!(windows) { 670 } else { 590 }),
            _ => (460, 500),
        }
    }

    pub(super) fn render(
        &self,
        app: &Dashboard,
        settings: &Settings,
        cx: &mut Context<Dashboard>,
    ) -> Div {
        let (key, title, step) = match self.page {
            Page::Connect => ("connect", "Welcome to cfbrouter", "1 of 3"),
            Page::Models => ("models", "Choose local models", "2 of 3"),
            Page::Policy => ("policy", "When can this PC work?", "3 of 3"),
            Page::Import => ("import", "Find local models", "Settings"),
        };
        let mut panel = div().size_full().flex().flex_col().p_4().gap_3().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(div().text_xl().child(title))
                .child(div().text_sm().child(step)),
        );
        let body = match self.page {
            Page::Connect if app.pending => app.setup(cx),
            Page::Connect => app.setup(cx).child(self.discovery.summary()),
            Page::Models | Page::Import => self.discovery.models(cx),
            Page::Policy => {
                let count = self.discovery.catalog.selected().count();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_sm().child(format!("Selected models · {count}")))
                    .child(div().text_sm().child(
                        "Choose User to wait for this PC to be idle. Dedicated checks load only.",
                    ))
                    .child(settings.policy(cx))
                    .child(app.preferences())
            }
        };
        panel = panel.child(
            div()
                .id(format!("wizard-scroll-{key}"))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(motion::enter(body, format!("wizard-{key}"))),
        );
        if !app.message.is_empty() {
            panel = panel.child(div().text_sm().child(app.message.clone()));
        }
        panel.child(motion::enter(
            self.footer(app, cx),
            format!("wizard-footer-{key}"),
        ))
    }

    fn footer(&self, app: &Dashboard, cx: &mut Context<Dashboard>) -> Div {
        let row = div().flex().items_center().justify_between().gap_2();
        let saving = app.settings_action == Some(SettingsAction::Saving);
        let back = Button::new("wizard-back", "Back")
            .variant(ButtonVariant::Secondary)
            .disabled(saving)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(wizard) = &mut this.wizard {
                    wizard.page = if wizard.page == Page::Policy {
                        Page::Models
                    } else {
                        Page::Connect
                    };
                    this.message.clear();
                    cx.notify();
                }
            }));
        let cancel = Button::new(
            "wizard-cancel",
            if self.page == Page::Import {
                "Cancel"
            } else {
                "Set up later"
            },
        )
        .variant(ButtonVariant::Secondary)
        .disabled(app.pending)
        .on_click(cx.listener(|this, _, _, cx| {
            if this.wizard.take().is_some_and(|w| w.page != Page::Import) {
                this.settings = None;
            }
            this.message.clear();
            cx.notify();
        }));
        match self.page {
            Page::Connect => row.child(cancel).child(
                Button::new("wizard-local", "Choose models first")
                    .variant(ButtonVariant::Secondary)
                    .disabled(app.pending)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let (Some(wizard), Some(settings)) = (&mut this.wizard, &this.settings) {
                            let url = this.url.read(cx).value(cx).trim().to_owned();
                            settings.server(&url, window, cx);
                            wizard.page = Page::Models;
                            this.message.clear();
                            cx.notify();
                        }
                    })),
            ),
            Page::Models | Page::Import => {
                let import = self.page == Page::Import;
                let empty = self.discovery.catalog.selected().next().is_none();
                row.child(if import || app.status.bound() {
                    cancel
                } else {
                    back
                })
                .child(
                    Button::new("wizard-manual", "Add manually")
                        .variant(ButtonVariant::Secondary)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.edit_models(true, window, cx)),
                        ),
                )
                .child(
                    Button::new(
                        "wizard-next",
                        if import { "Add selected" } else { "Continue" },
                    )
                    .disabled(
                        empty || self.discovery.task.is_some() || self.discovery.error.is_some(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if import {
                            this.edit_models(false, window, cx);
                        } else if let Some(wizard) = &mut this.wizard {
                            wizard.page = Page::Policy;
                            this.message.clear();
                            cx.notify();
                        }
                    })),
                )
            }
            Page::Policy => row.child(back).child(
                Button::new("wizard-finish", "Finish setup")
                    .loading(saving)
                    .on_click(cx.listener(|this, _, _, cx| this.finish(cx))),
            ),
        }
    }
}
