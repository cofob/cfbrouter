#![cfg_attr(windows, windows_subsystem = "windows")]

mod control;
mod tray;

use cofob_design_system::{Button, ButtonVariant, TextField, TextFieldState};
use control::Update;
use gpui::{
    AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TitlebarOptions, Window, WindowBounds, WindowOptions, canvas, div, fill, point, px, rgb, size,
};
use std::{
    sync::mpsc::{self, Sender},
    time::Duration,
};

#[derive(Clone)]
enum Action {
    Show,
    Pause,
    Resume,
    Stop,
    Autostart,
    Login(String),
    Quit,
}

struct Dashboard {
    url: Entity<TextFieldState>,
    status: control::Status,
    message: String,
    code: Option<(String, String)>,
    pending: bool,
    autostart: bool,
    commands: Sender<Action>,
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
            }
            if minimize {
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
                            if matches!(action, Action::Show) {
                                window.activate_window();
                                cx.activate(true);
                            } else {
                                let _ = this.commands.send(action);
                            }
                        }
                        for update in rx.try_iter() {
                            match update {
                                Update::State(status, enabled) => {
                                    this.status = status;
                                    this.autostart = enabled;
                                }
                                Update::Message(message) => this.message = message,
                                Update::Code(url, code) => this.code = Some((url, code)),
                                Update::Login(success) => {
                                    this.code = None;
                                    this.pending = false;
                                    if success {
                                        this.message = "Устройство зарегистрировано".into();
                                        let _ = this.commands.send(Action::Resume);
                                    } else {
                                        this.message =
                                            "Войти не удалось. Проверьте адрес и права доступа."
                                                .into();
                                    }
                                }
                                Update::Quit => cx.quit(),
                            }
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
            status: control::Status::default(),
            message: String::new(),
            code: None,
            pending: false,
            autostart: false,
            commands,
        }
    }

    fn button(&self, id: &'static str, text: &'static str, action: Action) -> Button {
        let commands = self.commands.clone();
        let variant = match action {
            Action::Stop => ButtonVariant::Danger,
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
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .child(div().text_2xl().child("cfbrouter"));
        if self.status.bound {
            let warm = if self.status.warm.is_empty() {
                "Нет загруженных моделей".to_owned()
            } else {
                format!("Прогретые профили · {}", self.status.warm.join(", "))
            };
            panel = panel
                .child(div().text_xl().child(self.status.label.clone()))
                .child(warm)
                .child(div().flex().gap_2()
                    .child(self.button("pause","Пауза", Action::Pause).disabled(self.status.paused))
                    .child(self.button("stop","Остановить сейчас",Action::Stop))
                    .child(self.button("resume","Продолжить",Action::Resume)))
                .child("При паузе текущий запрос получит до 30 секунд на завершение. Немедленная остановка прервёт запрос и освободит видеокарту.")
                .child(self.button("auto",if self.autostart {"Отключить автозапуск"} else {"Включить автозапуск"},Action::Autostart))
                .child("Чтобы сменить сервер, завершите обработку и выполните cfbrouter-agent logout в терминале.");
        } else {
            panel = panel.child(div().text_xl().child("Подключите этот компьютер"))
                .child("Укажите адрес вашей установки cfbrouter. Подтвердите вход в браузере или отсканируйте QR-код телефоном.")
            .child(
                TextField::new(&self.url)
                    .label("Адрес сервера")
                    .placeholder("https://llm.example.org"),
            )
            .child(
                Button::new("login", "Подключить").disabled(self.pending).on_click(cx.listener(
                    |this, _, _, cx| {
                        let url = this.url.read(cx).value(cx);
                        if url.trim().is_empty() {
                            this.message = "Введите адрес сервера".into();
                            cx.notify();
                            return;
                        }
                        this.pending = true;
                        this.message = "Ожидаем подтверждения входа…".into();
                        let _ = this.commands.send(Action::Login(url.trim().to_owned()));
                        cx.notify();
                    },
                )),
            )
            ;
        }
        if !self.message.is_empty() {
            panel = panel.child(self.message.clone());
        }
        if let Some((url, code)) = &self.code {
            let link = url.clone();
            panel = panel.child(
                Button::new("verify", format!("Подтвердить код {code}"))
                    .on_click(move |_, _, cx| cx.open_url(&link)),
            );
            if let Ok(qr) = qrcode::QrCode::new(url.as_bytes()) {
                panel = panel.child(qr_view(qr));
            }
        }
        panel
            .child(div().flex_1())
            .child(self.button("quit", "Завершить работу", Action::Quit))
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
                size(px(540.), px(642.)),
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
