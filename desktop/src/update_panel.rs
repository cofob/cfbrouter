use crate::motion_button::Button;
use crate::{
    Action,
    updates::{self, Command, Event},
};
use cofob_design_system::Checkbox;
use gpui::{Div, ParentElement as _, Styled as _, div};
use std::sync::mpsc::{Receiver, Sender};

pub(super) struct Panel {
    enabled: bool,
    installing: bool,
    available: Option<String>,
    commands: Sender<Command>,
    events: Receiver<Event>,
}

impl Panel {
    pub(super) fn new() -> Self {
        let (commands, events) = updates::start();
        Self {
            enabled: false,
            installing: false,
            available: None,
            commands,
            events,
        }
    }

    pub(super) fn poll(&mut self, agent: &Sender<Action>, message: &mut String) -> bool {
        let mut changed = false;
        for event in self.events.try_iter() {
            changed = true;
            match event {
                Event::Enabled(enabled) => self.enabled = enabled,
                Event::Available(tag) => {
                    let prompt = format!(
                        "cfbrouter {tag} is available. Download, verify and install it now?\n\nThe app will close and stop the local agent."
                    );
                    let commands = self.commands.clone();
                    self.available = Some(tag.clone());
                    std::thread::spawn(move || {
                        if confirm(&prompt) {
                            let _ = commands.send(Command::Install(tag));
                        }
                    });
                }
                Event::Current => {
                    self.available = None;
                    *message = "You have the latest version.".into();
                }
                Event::Installing => {
                    self.installing = true;
                    *message = "Downloading and verifying the update…".into();
                }
                Event::Launched => {
                    *message = "Closing cfbrouter for installation…".into();
                    let _ = agent.send(Action::Quit);
                }
                Event::Message(text) => {
                    self.installing = false;
                    *message = text;
                }
            }
        }
        changed
    }

    pub(super) fn render(&self) -> Div {
        let toggle = self.commands.clone();
        let check = self.commands.clone();
        let mut group = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Checkbox::new("updates", "Check for updates")
                    .checked(self.enabled)
                    .description("Check GitHub Releases daily and ask before installing.")
                    .on_checked_change(move |_, _, _| {
                        let _ = toggle.send(Command::Toggle);
                    }),
            )
            .child(
                Button::new("check-now", "Check now")
                    .disabled(self.installing)
                    .on_click(move |_, _, _| {
                        let _ = check.send(Command::Check);
                    }),
            );
        if let Some(tag) = &self.available {
            let install = self.commands.clone();
            let tag = tag.clone();
            group = group.child(
                Button::new("install", format!("Install {tag} and close cfbrouter"))
                    .loading(self.installing)
                    .on_click(move |_, _, _| {
                        let _ = install.send(Command::Install(tag.clone()));
                    }),
            );
        }
        group
    }
}

fn confirm(prompt: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_YESNO, MessageBoxW,
    };
    let text: Vec<u16> = prompt.encode_utf16().chain([0]).collect();
    // Both strings are NUL-terminated and live until the native dialog closes.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            windows_sys::w!("cfbrouter update"),
            MB_YESNO | MB_ICONINFORMATION | MB_DEFBUTTON2,
        ) == IDYES
    }
}
