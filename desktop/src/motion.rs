use crate::Dashboard;
use cofob_design_system::tokens::{DURATION_FAST, DURATION_NORMAL, EASE_EMPHASIZED};
use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, Div, IntoElement, Styled as _, Window, px,
};
use gpui_kit::base::Easing;
#[cfg(not(windows))]
use gpui_kit::base::{self, Transition};
use std::time::Duration;

#[cfg(windows)]
pub fn reduced() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut enabled = 1_i32;
    // SPI_GETCLIENTAREAANIMATION writes a BOOL to the supplied pointer.
    unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0) != 0
            && enabled == 0
    }
}

#[cfg(not(windows))]
pub fn reduced() -> bool {
    #[cfg(target_os = "macos")]
    let (program, args, value) = (
        "/usr/bin/defaults",
        ["read", "com.apple.universalaccess", "reduceMotion"],
        "1",
    );
    #[cfg(not(target_os = "macos"))]
    let (program, args, value) = (
        "gsettings",
        ["get", "org.gnome.desktop.interface", "enable-animations"],
        "false",
    );
    std::process::Command::new(program)
        .args(args)
        .output()
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == value
        })
}

pub(super) fn fast_duration() -> Duration {
    Duration::from_secs_f32(DURATION_FAST / 1000.)
}

fn normal_duration() -> Duration {
    Duration::from_secs_f32(DURATION_NORMAL / 1000.)
}

fn easing() -> Easing {
    let [x1, y1, x2, y2] = EASE_EMPHASIZED;
    Easing::cubic_bezier(x1, y1, x2, y2).expect("valid design system curve")
}

fn transition(element: Div, key: String, distance: f32, closing: bool) -> AnyElement {
    let easing = easing();
    let duration = if closing {
        fast_duration()
    } else {
        normal_duration()
    };
    element
        .with_animation(
            key,
            Animation::new(duration).with_easing(move |p| easing.sample(p)),
            move |el, p| {
                let visible = if closing { 1. - p } else { p };
                el.relative()
                    .top(px(distance * (1. - visible)))
                    .opacity(if closing {
                        visible
                    } else {
                        0.45 + 0.55 * visible
                    })
            },
        )
        .into_any_element()
}

pub fn enter(element: Div, key: String) -> AnyElement {
    transition(element, key, 10., false)
}

#[derive(Default)]
pub struct Panel {
    #[cfg(windows)]
    placement: std::rc::Rc<std::cell::Cell<crate::windows_flyout::Placement>>,
    generation: u64,
    last_size: Option<gpui::Size<gpui::Pixels>>,
    closing: bool,
}

impl Panel {
    pub fn resize(&mut self, dimensions: (u16, u16), window: &mut Window, cx: &mut gpui::App) {
        let (w, h) = dimensions;
        let target = gpui::size(px(f32::from(w)), px(f32::from(h)));
        #[cfg(windows)]
        if self.last_size.replace(target) != Some(target) {
            // SetWindowPos synchronously delivers WM_SIZE. GPUI must have released
            // the window borrow before its resize callback updates the viewport.
            let view = window.window_handle();
            let placement = self.placement.clone();
            cx.spawn(async move |cx| {
                crate::windows_flyout::resize(view, w, h, &placement, cx);
            })
            .detach();
        }
        #[cfg(not(windows))]
        {
            let easing = easing();
            let size = base::transition(
                "window-size",
                target,
                Transition::new(normal_duration()).easing(easing),
                window,
                cx,
            );
            let size = gpui::size(size.width.round(), size.height.round());
            if self.last_size.replace(size) != Some(size) {
                window.on_next_frame(move |window, _| window.resize(size));
            }
        }
    }

    pub fn render(&self, panel: Div) -> AnyElement {
        transition(
            panel,
            format!("panel-{}-{}", self.generation, self.closing),
            12.,
            self.closing,
        )
    }

    pub fn show(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.closing = false;
        #[cfg(windows)]
        {
            self.last_size = None;
        }
    }

    fn should_hide(&self, generation: u64) -> bool {
        self.closing && self.generation == generation
    }
}

impl Dashboard {
    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.motion.closing {
            return;
        }
        if cx.reduce_motion() {
            hide(window, cx);
            return;
        }
        self.motion.closing = true;
        let generation = self.motion.generation;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(fast_duration()).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.motion.should_hide(generation) {
                    hide(window, cx);
                    this.motion.show();
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn hide(window: &Window, cx: &mut Context<Dashboard>) {
    #[cfg(target_os = "macos")]
    let _ = window;
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
    #[cfg(windows)]
    crate::windows_flyout::hide(window);
    #[cfg(target_os = "macos")]
    cx.hide();
    #[cfg(not(any(windows, target_os = "macos")))]
    window.minimize_window();
}

#[cfg(test)]
mod tests {
    use super::Panel;

    #[test]
    fn reopening_cancels_the_previous_close_even_during_another_close() {
        let mut panel = Panel {
            closing: true,
            ..Panel::default()
        };
        let first = panel.generation;
        assert!(panel.should_hide(first));
        panel.show();
        assert!(!panel.should_hide(first));
        panel.closing = true;
        assert!(!panel.should_hide(first));
        assert!(panel.should_hide(panel.generation));
    }
}
