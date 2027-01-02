#![cfg_attr(windows, windows_subsystem = "windows")]

mod control;
mod motion;
mod motion_button;
mod settings;
mod tray;
#[cfg(windows)]
mod update_panel;
#[cfg(any(windows, test))]
mod updates;
#[cfg(windows)]
mod windows_flyout;
#[cfg(windows)]
mod windows_instance;
mod wizard;

use cofob_design_system::{ButtonVariant, Checkbox, TextField, TextFieldState};
use control::Update;
#[cfg(target_os = "macos")]
use gpui::ActivationPolicy;
use gpui::{
    AppContext as _, Bounds, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, TitlebarOptions,
    Window, WindowBounds, WindowOptions, canvas, div, fill, point, px, rgb, size,
};
use motion_button::Button;
use serde_json::Value;
use settings::Settings;
use std::{
    sync::mpsc::{self, Sender},
    time::Duration,
};

#[derive(Clone)]
enum Action {
    Show,
    Settings,
    Pause,
    Resume,
    AcceptWhileActive,
    Force,
    Stop,
    Autostart,
    Login(String, Option<String>),
    CancelLogin,
    Logout,
    Save(Value),
    Quit,
}

#[derive(PartialEq, Eq)]
enum SettingsAction {
    Loading,
    Saving,
}

struct Dashboard {
    motion: motion::Panel,
    url: Entity<TextFieldState>,
    invitation: Entity<TextFieldState>,
    status: control::Status,
    message: String,
    code: Option<(String, String)>,
    pending: bool,
    autostart: bool,
    commands: Sender<Action>,
    settings: Option<Settings>,
    wizard: Option<wizard::Wizard>,
    settings_action: Option<SettingsAction>,
    #[cfg(windows)]
    updater: update_panel::Panel,
}

impl Dashboard {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        #[cfg(windows)] instance: windows_instance::Instance,
    ) -> Self {
        let (actions, tray_events) = mpsc::channel();
        #[cfg(windows)]
        let instance_actions = actions.clone();
        let tray = tray::create(actions);
        let (updates, rx) = mpsc::channel();
        let commands = control::start(updates);
        let minimize = tray.is_some();
        Self::configure_close(window, cx, minimize, commands.clone());
        cx.spawn_in(window, async move |this, cx| {
            let _tray = tray;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                #[cfg(windows)]
                if let Some(action) = instance.poll() {
                    let _ = instance_actions.send(action);
                }
                if this
                    .update_in(cx, |this, window, cx| {
                        for action in tray_events.try_iter() {
                            if matches!(action, Action::Show | Action::Settings) {
                                #[cfg(windows)]
                                {
                                    windows_flyout::show(window);
                                }
                                this.motion.show();
                                cx.notify();
                                window.activate_window();
                                cx.activate(true);
                                if matches!(action, Action::Settings) {
                                    this.open_settings(cx);
                                }
                            } else {
                                let _ = this.commands.send(action);
                            }
                        }
                        for update in rx.try_iter() {
                            if let Update::State(state, enabled) = &update
                                && this.status == *state
                                && this.autostart == *enabled
                            {
                                continue;
                            }
                            this.receive(update, window, cx);
                            cx.notify();
                        }
                        #[cfg(windows)]
                        if this.updater.poll(&this.commands, &mut this.message) {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            motion: motion::Panel::default(),
            url: cx.new(|cx| TextFieldState::new(window, cx)),
            invitation: cx.new(|cx| TextFieldState::new(window, cx)),
            status: control::Status::default(),
            message: String::new(),
            code: None,
            pending: false,
            autostart: false,
            commands,
            settings: None,
            wizard: None,
            settings_action: None,
            #[cfg(windows)]
            updater: update_panel::Panel::new(),
        }
    }

    fn configure_close(
        window: &mut Window,
        cx: &mut Context<Self>,
        minimize: bool,
        shutdown: Sender<Action>,
    ) {
        #[cfg(windows)]
        if minimize {
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active()
                    && this.status.bound()
                    && this.settings.is_none()
                    && this.settings_action.is_none()
                    && !this.pending
                {
                    this.dismiss(window, cx);
                }
            })
            .detach();
        }
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, app| {
            if minimize {
                return view
                    .update(app, |this, cx| this.dismiss(window, cx))
                    .is_err();
            }
            shutdown.send(Action::Quit).is_err()
        });
    }

    fn dimensions(&self) -> (u16, u16) {
        if let Some(wizard) = &self.wizard {
            wizard.size(self.pending)
        } else if self.settings.is_some() {
            (520, 670)
        } else if self.pending {
            (410, 580)
        } else if self.status.bound() {
            (380, 350)
        } else if cfg!(windows) {
            (410, 490)
        } else {
            (410, 400)
        }
    }

    fn receive(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::State(status, enabled) => {
                self.status = status;
                self.autostart = enabled;
            }
            Update::Message(message) => {
                self.settings_action = None;
                self.message = message;
            }
            Update::Code(url, code) if self.pending => self.code = Some((url, code)),
            Update::Login(success) if self.pending => {
                self.code = None;
                self.pending = false;
                if success {
                    self.invitation
                        .update(cx, |field, cx| field.set_value("", window, cx));
                    self.message = "This PC is connected.".into();
                    if let (Some(wizard), Some(settings)) = (&mut self.wizard, &self.settings) {
                        wizard.connected(settings, window, cx);
                        self.message.clear();
                    }
                } else if self.message == "Connecting…" {
                    self.message =
                        "Could not connect. Check the URL and enrollment details.".into();
                }
            }
            Update::Code(..) | Update::Login(_) => (),
            Update::FirstRun(value, bound) => {
                if self.settings_action.is_none() && !self.pending {
                    self.start_wizard(&value, bound, window, cx);
                }
            }
            Update::Config(value) => {
                if self.settings_action == Some(SettingsAction::Loading) {
                    self.settings = Some(Settings::from_json(&value, window, cx));
                    self.message.clear();
                    self.settings_action = None;
                } else {
                    let url = value["server_url"].as_str().unwrap_or_default().to_owned();
                    self.url
                        .update(cx, |field, cx| field.set_value(url, window, cx));
                }
            }
            Update::Saved => {
                let needs_login = self.wizard.take().is_some() && !self.status.bound();
                self.settings_action = None;
                self.settings = None;
                self.message = if needs_login {
                    "Models saved. Connect to start accepting work."
                } else {
                    "Settings saved."
                }
                .into();
            }
            Update::Quit => cx.quit(),
        }
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        if self.pending || self.settings_action.is_some() || self.settings.is_some() {
            return;
        }
        self.settings_action = Some(SettingsAction::Loading);
        self.message = "Loading settings…".into();
        let _ = self.commands.send(Action::Settings);
        cx.notify();
    }

    fn button(&self, id: &'static str, text: &'static str, action: Action) -> Button {
        let commands = self.commands.clone();
        let variant = match action {
            Action::Force | Action::Stop | Action::Logout => ButtonVariant::Danger,
            Action::Resume => ButtonVariant::Primary,
            Action::Quit => ButtonVariant::Ghost,
            _ => ButtonVariant::Secondary,
        };
        Button::new(id, text)
            .variant(variant)
            .on_click(move |_, _, _| {
                let _ = commands.send(action.clone());
            })
    }

    fn preferences(&self) -> Div {
        let commands = self.commands.clone();
        let group = div().flex().flex_col().gap_3().child(
            Checkbox::new("autostart", "Start cfbrouter at sign-in")
                .checked(self.autostart)
                .on_checked_change(move |_, _, _| {
                    let _ = commands.send(Action::Autostart);
                }),
        );
        #[cfg(windows)]
        let group = group.child(self.updater.render());
        group
    }

    fn connected(&self) -> Div {
        use cofob_design_system::{StatusIndicator, Tone};

        let state = &self.status;
        let paused = state.paused || !state.running || state.stopping;
        let tone = if paused {
            Tone::Warning
        } else if !state.active_attempt.is_empty() {
            Tone::Accent
        } else if state.reason.is_empty() || state.label == "Ready" {
            Tone::Success
        } else {
            Tone::Neutral
        };
        let mut panel = div().flex().flex_col().gap_2().child(motion::enter(
            div().child(
                StatusIndicator::new(state.label.clone())
                    .tone(tone)
                    .animated(!state.active_attempt.is_empty()),
            ),
            format!("state-{}", state.label),
        ));
        if !state.active_attempt.is_empty() {
            panel = panel.child(motion::enter(
                div()
                    .text_sm()
                    .child(format!("Task  {}", state.active_attempt)),
                format!("task-{}", state.active_attempt),
            ));
        }
        let models = if state.warm.is_empty() {
            "No models loaded".to_owned()
        } else {
            format!("Loaded  {}", state.warm.join(", "))
        };
        let toggle = if paused {
            self.button("resume", "Resume", Action::Resume)
        } else {
            self.button("pause", "Pause", Action::Pause)
        };
        let mut panel = panel
            .child(motion::enter(div().text_sm().child(models.clone()), models))
            .child(
                div().flex().gap_2().child(toggle).child(
                    self.button("stop", "Stop now", Action::Stop)
                        .disabled(!state.running),
                ),
            );
        if state.scheduling_checks == Some(false) {
            return panel.child(
                div()
                    .text_sm()
                    .child("Scheduling checks off · Settings → Resources"),
            );
        }
        let stopping = state.stopping && state.running;
        if state.force == Some(true) {
            return panel.child(
                self.button(
                    "restore-checks",
                    "Force active · Restore checks",
                    Action::Resume,
                )
                .disabled(stopping),
            );
        }
        if state.force == Some(false) {
            panel = panel.child(
                self.button("force", "Force now · Skip all checks", Action::Force)
                    .disabled(stopping),
            );
        }
        if let Some(enabled) = state.while_active {
            let button = if enabled {
                self.button("idle-only", "Return to idle-only mode", Action::Resume)
                    .variant(ButtonVariant::Primary)
            } else {
                self.button(
                    "while-active",
                    "Accept jobs while active",
                    Action::AcceptWhileActive,
                )
            };
            panel = panel.child(button.disabled(stopping));
        }
        panel
    }

    fn setup(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .child("Connect this PC to your cfbrouter server."),
            )
            .child(
                TextField::new(&self.url)
                    .label("Server URL")
                    .placeholder("https://llm.example.org"),
            )
            .child(
                TextField::new(&self.invitation)
                    .label("Invitation file (optional)")
                    .placeholder("Leave blank for browser sign-in"),
            );
        if self.pending {
            panel = panel.child(Button::new("cancel-login", "Cancel sign-in").on_click(
                cx.listener(|this, _, _, cx| {
                    this.pending = false;
                    this.message.clear();
                    this.code = None;
                    let _ = this.commands.send(Action::CancelLogin);
                    cx.notify();
                }),
            ));
        } else {
            panel = panel.child(Button::new("login", "Connect").on_click(cx.listener(
                |this, _, _, cx| {
                    let url = this.url.read(cx).value(cx).trim().to_owned();
                    let file = this.invitation.read(cx).value(cx).trim().to_owned();
                    if url.is_empty() {
                        this.message = "Enter the server URL.".into();
                    } else {
                        if let Some(wizard) = &mut this.wizard {
                            wizard.server.clone_from(&url);
                        }
                        this.pending = true;
                        this.message = "Connecting…".into();
                        let _ = this
                            .commands
                            .send(Action::Login(url, (!file.is_empty()).then_some(file)));
                    }
                    cx.notify();
                },
            )));
        }
        if let Some((url, code)) = &self.code {
            let link = url.clone();
            panel = panel.child(
                Button::new("verify", format!("Verify code {code} in browser"))
                    .on_click(move |_, _, cx| cx.open_url(&link)),
            );
            if let Ok(qr) = qrcode::QrCode::new(url.as_bytes()) {
                panel = panel.child(qr_view(qr));
            }
        }
        panel
    }

    fn settings_buttons(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .gap_2()
            .child(
                Button::new("save", "Save settings")
                    .loading(self.settings_action == Some(SettingsAction::Saving))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(settings) = &this.settings {
                            match settings.value(cx) {
                                Ok(value) => {
                                    this.settings_action = Some(SettingsAction::Saving);
                                    this.message = "Saving settings…".into();
                                    let _ = this.commands.send(Action::Save(value));
                                }
                                Err(message) => this.message = message,
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("cancel", "Cancel")
                    .disabled(self.settings_action == Some(SettingsAction::Saving))
                    .variant(ButtonVariant::Secondary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings = None;
                        this.message.clear();
                        cx.notify();
                    })),
            )
    }
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.resize(self.dimensions(), window, cx);
        if let (Some(wizard), Some(settings)) = (&self.wizard, &self.settings) {
            return self.motion.render(wizard.render(self, settings, cx));
        }
        let mut panel = div().size_full().flex().flex_col().gap_3().p_4();
        let mut body = div().flex().flex_col().gap_3();
        if let Some(settings) = &self.settings {
            panel = panel
                .child(div().text_xl().child("Settings"))
                .child(settings.tabs(cx));
            if settings.general() {
                body = body.child(self.preferences());
            }
            if settings.general() && self.status.bound() {
                body = body
                    .child(
                        div()
                            .text_sm()
                            .child(format!("Agent ID  {}", self.status.agent_id)),
                    )
                    .child(self.button("logout", "Disconnect this PC", Action::Logout));
            }
            body = body.child(settings.form(cx));
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xl().child("cfbrouter"))
                    .child(
                        Button::new("settings", "Settings")
                            .variant(ButtonVariant::Secondary)
                            .loading(self.settings_action == Some(SettingsAction::Loading))
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                    ),
            );
            body = if self.status.bound() {
                body.child(self.connected())
            } else if self.pending {
                body.child(self.setup(cx))
            } else {
                body.child(self.setup(cx)).child(self.preferences())
            };
        }
        let id = self
            .settings
            .as_ref()
            .map_or_else(|| "dashboard-scroll".to_owned(), Settings::scroll_id);
        let page = if self.settings.is_some() {
            id.clone()
        } else if self.status.bound() {
            "connected".into()
        } else if self.code.is_some() {
            "verification".into()
        } else if self.pending {
            "connecting".into()
        } else {
            "setup".into()
        };
        panel = panel.child(
            div()
                .id(id)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(motion::enter(body, page)),
        );
        if !self.message.is_empty() {
            let mut notice = div().flex().gap_2().items_center();
            if self.pending {
                notice = notice.child(
                    cofob_design_system::Spinner::new("connecting-spinner").decorative(true),
                );
            }
            panel = panel.child(motion::enter(
                notice.child(self.message.clone()),
                format!("notice-{}", self.message),
            ));
        }
        let footer = if self.settings.is_some() {
            self.settings_buttons(cx)
        } else {
            div()
                .flex()
                .flex_col()
                .child(self.button("quit", "Quit cfbrouter", Action::Quit))
        };
        self.motion.render(panel.child(motion::enter(
            footer,
            format!("footer-{}", self.settings.is_some()),
        )))
    }
}

fn qr_view(qr: qrcode::QrCode) -> impl IntoElement {
    let n = qr.width();
    let units = |count| f32::from(u16::try_from(count).expect("QR side fits u16"));
    let cell = px(units((185 / (n + 8)).max(1)));
    let extent = cell * units(n + 8);
    canvas(
        |_, _, _| (),
        move |area, (), window, _| {
            window.paint_quad(fill(area, rgb(0x00ff_ffff)));
            for y in 0..n {
                for x in 0..n {
                    if qr[(x, y)] == qrcode::Color::Dark {
                        let offset = point(cell * units(x + 4), cell * units(y + 4));
                        window.paint_quad(fill(
                            Bounds::new(area.origin + offset, size(cell, cell)),
                            rgb(0x0000_0000),
                        ));
                    }
                }
            }
        },
    )
    .w(extent)
    .h(extent)
}

fn main() {
    #[cfg(windows)]
    let Ok(Some(instance)) = windows_instance::Instance::acquire() else {
        return;
    };
    gpui_kit::platform::application().run(move |cx| {
        #[cfg(target_os = "macos")]
        {
            cx.set_activation_policy(ActivationPolicy::Accessory);
            if std::env::args_os().any(|arg| arg == "--check-tray") {
                let (actions, _events) = mpsc::channel();
                let _tray = tray::create(actions).expect("Could not create macOS status item");
                cx.quit();
                return;
            }
        }
        cofob_design_system::init(cx);
        cx.set_reduce_motion(motion::reduced());
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(440.), px(410.)),
                cx,
            ))),
            #[cfg(windows)]
            kind: gpui::WindowKind::PopUp,
            titlebar: Some(TitlebarOptions {
                title: Some("cfbrouter".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let open = cofob_design_system::open_window(opts, cx, move |window, cx| {
            cx.new(|cx| {
                Dashboard::new(
                    window,
                    cx,
                    #[cfg(windows)]
                    instance,
                )
            })
        });
        cx.spawn(async move |cx| {
            if let Err(error) = open.await {
                eprintln!("Cannot open cfbrouter: {error}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}
