//! Keep focus, keyboard handling and colours in the design system. Animate
//! only the inner button so the pointer target stays still during a hover.
use cofob_design_system::{Button as DesignButton, ButtonVariant};
use gpui::{
    App, ClickEvent, ElementId, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};
use gpui_kit::base::{self, Transition};

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    inner: DesignButton,
    inactive: bool,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        let id = id.into();
        Self {
            inner: DesignButton::new(id.clone(), label),
            id,
            inactive: false,
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.inner = self.inner.variant(variant);
        self
    }

    pub fn loading(mut self, loading: bool) -> Self {
        self.inner = self.inner.loading(loading);
        self.inactive |= loading;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.inner = self.inner.disabled(disabled);
        self.inactive |= disabled;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.inner = self.inner.on_click(handler);
        self
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let surface = div().flex().flex_col();
        if self.inactive || cx.reduce_motion() {
            return surface.child(self.inner).into_any_element();
        }
        let offset = window.use_keyed_state((self.id.clone(), "lift"), cx, |_, _| 0_f32);
        let y = base::transition(
            (self.id.clone(), "offset"),
            *offset.read(cx),
            Transition::new(super::motion::fast_duration()),
            window,
            cx,
        );
        surface
            .id((self.id, "target"))
            .on_hover(window.listener_for(&offset, |offset, hovered, _, cx| {
                *offset = if *hovered { -1.5 } else { 0. };
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&offset, |offset, _, _, cx| {
                    *offset = 1.;
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                window.listener_for(&offset, |offset, _, _, cx| {
                    *offset = -1.5;
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                window.listener_for(&offset, |offset, _, _, cx| {
                    if *offset != 0. {
                        *offset = 0.;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .relative()
                    .top(px(y))
                    .flex()
                    .flex_col()
                    .child(self.inner),
            )
            .into_any_element()
    }
}
