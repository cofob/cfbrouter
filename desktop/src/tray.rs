use super::Action;
use std::sync::mpsc::Sender;

const ENTRIES: [(&str, Action); 7] = [
    ("Open cfbrouter", Action::Show),
    ("Settings", Action::Settings),
    ("Pause", Action::Pause),
    ("Stop now", Action::Stop),
    ("Resume", Action::Resume),
    ("Toggle autostart", Action::Autostart),
    ("Quit cfbrouter", Action::Quit),
];

#[cfg(target_os = "linux")]
pub struct Tray(Sender<Action>);

#[cfg(target_os = "linux")]
impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "cfbrouter".into()
    }
    fn title(&self) -> String {
        "cfbrouter".into()
    }
    fn icon_name(&self) -> String {
        "computer".into()
    }
    fn activate(&mut self, _: i32, _: i32) {
        let _ = self.0.send(Action::Show);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        ENTRIES
            .into_iter()
            .map(|(label, action)| {
                ksni::menu::StandardItem {
                    label: label.to_owned(),
                    activate: Box::new(move |this: &mut Self| {
                        let _ = this.0.send(action.clone());
                    }),
                    ..Default::default()
                }
                .into()
            })
            .collect()
    }
}

#[cfg(target_os = "linux")]
pub fn create(tx: Sender<Action>) -> Option<ksni::blocking::Handle<Tray>> {
    use ksni::blocking::TrayMethods as _;
    Tray(tx).spawn().ok()
}

#[cfg(any(windows, target_os = "macos"))]
pub fn create(tx: Sender<Action>) -> Option<tray_icon::TrayIcon> {
    use tray_icon::{
        Icon, TrayIconBuilder,
        menu::{Menu, MenuEvent, MenuItem},
    };
    let menu = Menu::new();
    let mut actions = Vec::new();
    for (name, action) in ENTRIES {
        let item = MenuItem::new(name, true, None);
        actions.push((item.id().clone(), action));
        menu.append(&item).ok()?;
    }
    #[cfg(windows)]
    let click_tx = tx.clone();

    #[cfg(windows)]
    let icon = Icon::from_resource(crate::windows_flyout::ICON_ID, Some((32, 32))).ok()?;
    #[cfg(target_os = "macos")]
    let icon = {
        let mut pixels = Vec::new();
        for y in 0..32 {
            for x in 0..32 {
                let mark = (7..25).contains(&y)
                    && (7..25).contains(&x)
                    && (x < 11 || !(11..21).contains(&y));
                pixels.extend(if mark {
                    [255, 255, 255, 255]
                } else {
                    [0, 0, 0, 0]
                });
            }
        }
        Icon::from_rgba(pixels, 32, 32).ok()?
    };
    let builder = TrayIconBuilder::new()
        .with_tooltip("cfbrouter")
        .with_menu(Box::new(menu))
        .with_icon(icon);
    #[cfg(windows)]
    let builder = builder.with_menu_on_left_click(false);
    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_as_template(true);
    let tray = builder.build().ok()?;
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if let Some((_, action)) = actions.iter().find(|(id, _)| id == &event.id) {
            let _ = tx.send(action.clone());
        }
    }));

    #[cfg(windows)]
    {
        use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

        TrayIconEvent::set_event_handler(Some(move |event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                let _ = click_tx.send(Action::Show);
            }
        }));
    }

    Some(tray)
}
