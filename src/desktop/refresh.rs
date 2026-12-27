//! NSH drives the transforms on the canvas only. No animation work is
//! scheduled by the session or by an idle refresh button.
use super::{Ui, style::*};
use diskdelta::app::Tab;
use nsh_core::{
    canvas::{LineCap, LineJoin},
    prelude::*,
};

fn stroke(color: Rgba) -> Painter {
    Painter::new()
        .stroke_color(color)
        .line_width(1.8)
        .line_cap(LineCap::Round)
        .line_join(LineJoin::Round)
}

pub(super) fn refresh(ui: Ui, tab: Tab, busy: bool) -> impl IntoElement {
    let icon = stroke(if busy { ACCENT } else { INK }).stroke_svg(
        "M3 8A7.25 7.25 0 0 1 15.15 4.85L17.5 7.2M17.5 2.9V7.2H13.2 \
         M17 12A7.25 7.25 0 0 1 4.85 15.15L2.5 12.8M2.5 17.1V12.8H6.8",
    );
    target()
        .test_id("refresh")
        .accessibility_label("刷新")
        .tooltip(hint(if busy { "正在刷新…" } else { "刷新" }.into()))
        .busy(busy)
        .disabled(move || busy || ui.loading.get().is_some())
        .disabled_style(|v| v.opacity(1.))
        .size(px(34.))
        .flex_none()
        .border_1()
        .border_color(LINE)
        .bg(if busy { WASH } else { rgb(0xffffff) })
        .hover(|v| v.bg(BACK).border_color(rgb(0xc4d2dc)))
        .active(|v| v.bg(WASH))
        .on_press(move || ui.refresh(tab))
        .child(
            canvas(icon)
                .size(px(20.))
                .flex_none()
                .when(busy, |v| v.animate_spin()),
        )
}

pub(super) fn spinner() -> impl IntoElement {
    let ring = stroke(WASH)
        .stroke_svg("M10 2A8 8 0 1 1 10 18A8 8 0 1 1 10 2")
        .stroke_color(ACCENT)
        .stroke_svg("M10 2A8 8 0 0 1 18 10");
    canvas(ring).size(px(20.)).flex_none().animate_spin()
}
