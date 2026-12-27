//! In-place loading for a single result area. Keep the content in the
//! layout even before the mask is visible, and cancel the delay on disposal.
use super::{Ui, refresh::spinner, style::*};
use diskdelta::app::Loading;
use nsh_core::prelude::*;
use std::time::Duration;

pub(super) fn placeholder(height: f32) -> View {
    view().h(px(height)).rounded(px(8.)).bg(BACK)
}

pub(super) fn region(
    ui: Ui,
    id: &'static str,
    message: &'static str,
    active: fn(Loading) -> bool,
    content: View,
) -> View {
    let busy = computed(move || ui.loading.get().is_some_and(active));
    view()
        .flex_col()
        .flex_none()
        .test_id(id)
        .when(!message.is_empty(), |v| v.min_h(px(42.)))
        .child(
            content
                .disabled(move || busy.get())
                .pointer_events(move || {
                    if busy.get() {
                        PointerEvents::None
                    } else {
                        PointerEvents::Auto
                    }
                }),
        )
        .child(dynamic(move || {
            busy.get()
                .then(|| loading_mask(&format!("{id}-loading"), message))
        }))
}

pub(super) fn loading_mask(id: &str, message: &str) -> View {
    let visible = signal(false);
    set_timeout(Duration::from_millis(100), move || visible.set(true));
    let silent = message.is_empty();
    view()
        .test_id(id)
        .absolute()
        .inset(px(0.))
        .z_index(2)
        .rounded(px(8.))
        .flex_col()
        .items_center()
        .bg(rgba(if silent { 0xffffff68 } else { 0xffffffbf }))
        .pointer_events(PointerEvents::BoxOnly)
        .on_press(|| {})
        .focusable(false)
        .opacity(move || if visible.get() { 1_f32 } else { 0_f32 })
        .when(!silent, |v| {
            // Anchor near the top of a long list, center in a short one.
            v.child(view().flex_1().max_h(px(48.)))
                .child(
                    row()
                        .flex_none()
                        .bg(white())
                        .rounded(px(18.))
                        .border_1()
                        .border_color(LINE)
                        .px(px(16.))
                        .py(px(7.))
                        .child(spinner())
                        .child(body(message.to_owned()).text_color(ACCENT)),
                )
                .child(view().flex_1().max_h(px(48.)))
        })
}
