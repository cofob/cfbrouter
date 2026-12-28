#![cfg_attr(windows, windows_subsystem = "windows")]

mod control;
mod settings;
mod tray;
#[cfg(windows)]
mod update_panel;
#[cfg(any(windows, test))]
mod updates;

use cofob_design_system::{Button, ButtonVariant, Checkbox, TextField, TextFieldState};
use control::Update;
use gpui::{
    AppContext as _, Bounds, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, TitlebarOptions,
    Window, WindowBounds, WindowOptions, canvas, div, fill, point, px, rgb, size,
};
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
    Stop,
    Autostart,
    Login(String, Option<String>),
    CancelLogin,
    Logout,
    Save(Value),
    Quit,
}

struct Dashboard {
    url: Entity<TextFieldState>,
    invitation: Entity<TextFieldState>,
    status: control::Status,
    message: String,
    code: Option<(String, String)>,
    pending: bool,
    autostart: bool,
    commands: Sender<Action>,
    settings: Option<Settings>,
    opening_settings: bool,
    #[cfg(windows)]
    updater: update_panel::Panel,
}

impl Dashboard {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (actions, tray_events) = mpsc::channel();
        let tray = tray::create(actions);
        let (updates, rx) = mpsc::channel();
        let commands = control::start(updates);
        let minimize = tray.is_some();
        let shutdown = commands.clone();
        window.on_window_should_close(cx, move |window, _| {
            if minimize {
                window.minimize_window();
                return false;
            }
            shutdown.send(Action::Quit).is_err()
        });
        cx.spawn_in(window, async move |this, cx| {
            let _tray = tray;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        for action in tray_events.try_iter() {
                            if matches!(action, Action::Show | Action::Settings) {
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
            url: cx.new(|cx| TextFieldState::new(window, cx)),
            invitation: cx.new(|cx| TextFieldState::new(window, cx)),
            status: control::Status::default(),
            message: String::new(),
            code: None,
            pending: false,
            autostart: false,
            commands,
            settings: None,
            opening_settings: false,
            #[cfg(windows)]
            updater: update_panel::Panel::new(),
        }
    }

    fn receive(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Update::State(status, enabled) => {
                self.status = status;
                self.autostart = enabled;
            }
            Update::Message(message) => self.message = message,
            Update::Code(url, code) if self.pending => self.code = Some((url, code)),
            Update::Login(success) if self.pending => {
                self.code = None;
                self.pending = false;
                if success {
                    self.invitation
                        .update(cx, |field, cx| field.set_value("", window, cx));
                    self.message = "This PC is connected.".into();
                } else if self.message == "Connecting…" {
                    self.message =
                        "Could not connect. Check the URL and enrollment details.".into();
                }
            }
            Update::Code(..) | Update::Login(_) => (),
            Update::Config(value) => {
                if self.opening_settings {
                    self.settings = Some(Settings::from_json(&value, window, cx));
                    self.message.clear();
                    self.opening_settings = false;
                } else {
                    let url = value["server_url"].as_str().unwrap_or_default().to_owned();
                    self.url
                        .update(cx, |field, cx| field.set_value(url, window, cx));
                }
            }
            Update::Saved => {
                self.settings = None;
                self.message = "Settings saved.".into();
            }
            Update::Quit => cx.quit(),
        }
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        if self.pending || self.settings.is_some() {
            return;
        }
        self.opening_settings = true;
        self.message = "Loading settings…".into();
        let _ = self.commands.send(Action::Settings);
        cx.notify();
    }

    fn button(&self, id: &'static str, text: &'static str, action: Action) -> Button {
        let commands = self.commands.clone();
        let variant = match action {
            Action::Stop | Action::Logout => ButtonVariant::Danger,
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
        let state = &self.status;
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_xl().child(state.label.clone()))
            .child(format!("Agent ID  {}", state.agent_id));
        if !state.active_attempt.is_empty() {
            panel = panel.child(format!("Active attempt  {}", state.active_attempt));
        }
        if !state.reason.is_empty() {
            panel = panel.child(format!("Status  {}", state.reason.replace('_', " ")));
        }
        panel.child(if state.warm.is_empty() {
            "No models loaded".to_owned()
        } else {
            format!("Warm profiles  {}",state.warm.join(", "))
        })
        .child(div().flex().flex_wrap().gap_2()
            .child(self.button("pause","Pause",Action::Pause).disabled(state.paused || !state.running))
            .child(self.button("stop","Stop now",Action::Stop).disabled(!state.running))
            .child(self.button("resume","Resume",Action::Resume).disabled(state.running && !state.paused && !state.stopping)))
        .child("Pause gives the current request up to 30 seconds to finish. Stop now interrupts it and releases the GPU.")
        .child(self.button("logout","Disconnect this PC",Action::Logout))
    }

    fn setup(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div().flex().flex_col().gap_3()
            .child(div().text_xl().child("Connect this PC"))
            .child("Enter your cfbrouter server URL. Approve sign-in in your browser or scan the QR code on your phone.")
            .child(TextField::new(&self.url).label("Server URL").placeholder("https://llm.example.org"))
            .child(TextField::new(&self.invitation).label("Invitation file (optional)").placeholder("Leave blank for browser sign-in"));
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

    fn settings_buttons(cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .gap_2()
            .child(
                Button::new("save", "Save settings").on_click(cx.listener(|this, _, _, cx| {
                    if let Some(settings) = &this.settings {
                        match settings.value(cx) {
                            Ok(value) => {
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div().size_full().flex().flex_col().gap_4().p_6();
        let mut body = div().flex().flex_col().gap_4();
        if let Some(settings) = &self.settings {
            panel = panel.child(div().text_2xl().child("Settings"));
            body = body.child(self.preferences()).child(settings.form(cx));
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_2xl().child("cfbrouter"))
                    .child(
                        Button::new("settings", "Settings")
                            .variant(ButtonVariant::Secondary)
                            .disabled(self.pending)
                            .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                    ),
            );
            body = if self.status.bound() {
                body.child(self.connected())
            } else {
                body.child(self.setup(cx)).child(self.preferences())
            };
        }
        let id = if self.settings.is_some() {
            "settings-scroll"
        } else {
            "dashboard-scroll"
        };
        panel = panel.child(
            div()
                .id(id)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        );
        if !self.message.is_empty() {
            panel = panel.child(self.message.clone());
        }
        if self.settings.is_some() {
            panel.child(Self::settings_buttons(cx))
        } else {
            panel.child(self.button("quit", "Quit cfbrouter", Action::Quit))
        }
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
    gpui_kit::platform::application().run(|cx| {
        cofob_design_system::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(660.), px(760.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("cfbrouter".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let open = cofob_design_system::open_window(opts, cx, |window, cx| {
            cx.new(|cx| Dashboard::new(window, cx))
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
