//! Shared NSH primitives for DiskDelta's light desktop theme.
use super::Ui;
use diskdelta::app::{Command, Level, Tab};
use nsh_base::{ButtonElement, button};
use nsh_core::prelude::*;

pub(super) const INK: Rgba = rgb(0x192b3a);
pub(super) const MUTED: Rgba = rgb(0x617185);
pub(super) const ACCENT: Rgba = rgb(0x087e72);
pub(super) const LINE: Rgba = rgb(0xdfe6ed);
pub(super) const WASH: Rgba = rgb(0xe3f4f0);
pub(super) const BACK: Rgba = rgb(0xf4f7fa);
pub(super) const WARN: Rgba = rgb(0x945009);
pub(super) const WARN_BG: Rgba = rgb(0xfff3df);
pub(super) const DANGER: Rgba = rgb(0xb42336);
pub(super) const DANGER_BG: Rgba = rgb(0xffedef);

pub(super) fn tone(level: Level) -> Rgba {
    match level {
        Level::Neutral => MUTED,
        Level::Good => ACCENT,
        Level::Warning => WARN,
        Level::Error => DANGER,
    }
}
pub(super) fn tint(level: Level) -> Rgba {
    match level {
        Level::Neutral => BACK,
        Level::Good => WASH,
        Level::Warning => WARN_BG,
        Level::Error => DANGER_BG,
    }
}

pub(super) fn row() -> View {
    view().flex_row().items_center().gap(px(8.))
}
pub(super) fn line() -> View {
    row().flex_wrap()
}
pub(super) fn col() -> View {
    view().flex_col().gap(px(8.))
}
pub(super) fn card() -> View {
    col()
        .gap(px(12.))
        .bg(white())
        .border_1()
        .border_color(LINE)
        .rounded(px(14.))
        .p(px(18.))
        .flex_none()
}
pub(super) fn divider() -> View {
    view().h(px(1.)).bg(LINE).flex_none()
}
pub(super) fn spacer() -> View {
    view().flex_1()
}
pub(super) fn body(s: impl Into<String>) -> Text {
    text(s.into()).text_size(px(14.)).text_color(INK)
}
pub(super) fn title(s: impl Into<String>) -> Text {
    body(s).text_size(px(17.)).font_weight(FontWeight::SEMIBOLD)
}
pub(super) fn muted(s: impl Into<String>) -> Text {
    body(s).text_size(px(13.)).text_color(MUTED)
}
pub(super) fn warn(s: impl Into<String>) -> Text {
    body(s).text_size(px(13.)).text_color(WARN)
}
pub(super) fn danger(s: impl Into<String>) -> Text {
    body(s).text_size(px(13.)).text_color(DANGER)
}
pub(super) fn tag(s: impl Into<String>, level: Level) -> View {
    view()
        .self_center()
        .px(px(9.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(tint(level))
        .child(
            body(s)
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(tone(level)),
        )
}
pub(super) fn target() -> ButtonElement {
    button()
        .cursor_pointer()
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .focus_visible(|v| v.outline(px(2.)).outline_color(ACCENT))
        .disabled_style(|v| v.opacity(0.45))
}
pub(super) fn regular(label: impl Into<String>) -> ButtonElement {
    target()
        .flex_none()
        .whitespace_nowrap()
        .border_1()
        .border_color(LINE)
        .bg(white())
        .h(px(34.))
        .px(px(12.))
        .hover(|v| v.bg(BACK).border_color(rgb(0xc4d2dc)))
        .active(|v| v.bg(WASH))
        .child(
            body(label)
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM),
        )
}
impl Ui {
    pub(super) fn action(
        self,
        label: impl Into<String>,
        cmd: Command,
        enabled: bool,
    ) -> ButtonElement {
        regular(label)
            .disabled(!enabled)
            .on_press(move || self.send(cmd.clone()))
    }
    pub(super) fn primary(
        self,
        label: impl Into<String>,
        cmd: Command,
        enabled: bool,
    ) -> ButtonElement {
        target()
            .flex_none()
            .whitespace_nowrap()
            .disabled(!enabled)
            .bg(ACCENT)
            .px(px(17.))
            .h(px(36.))
            .hover(|v| v.bg(rgb(0x056b60)))
            .active(|v| v.bg(rgb(0x05584e)))
            .on_press(move || self.send(cmd.clone()))
            .child(
                body(label)
                    .text_color(white())
                    .font_weight(FontWeight::SEMIBOLD),
            )
    }
    pub(super) fn choice(
        self,
        label: impl Into<String>,
        cmd: Command,
        selected: bool,
    ) -> ButtonElement {
        target()
            .flex_none()
            .whitespace_nowrap()
            .selected(selected)
            .px(px(11.))
            .h(px(32.))
            .bg(if selected { WASH } else { BACK })
            .hover(|v| v.bg(rgb(0xdcece9)))
            .on_press(move || self.send(cmd.clone()))
            .child(
                body(label)
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if selected { ACCENT } else { MUTED }),
            )
    }
}

// Stroke paths keep the navigation independent of any installed icon font.
pub(super) fn symbol(tab: Tab, color: Rgba) -> CanvasView {
    let path = match tab {
        Tab::Overview => "M3 12L6 4H18L21 12V18Q21 20 19 20H5Q3 20 3 18ZM3 12H21M6 16H8M10 16H12",
        Tab::History => "M3 7H20L16 3M21 17H4L8 21M10 11H14V13H10Z",
        Tab::Events => "M1 12H6L10 3L14 21L18 12H23",
        Tab::Settings => {
            "M2 6H5M11 6H22M2 17H13M19 17H22M11 6A3 3 0 1 1 5 6A3 3 0 1 1 11 6M19 17A3 3 0 1 1 13 17A3 3 0 1 1 19 17"
        }
    };
    canvas(
        Painter::new()
            .stroke_color(color)
            .line_width(1.8)
            .stroke_svg(path),
    )
    .size(px(24.))
    .flex_none()
}

pub(super) fn logo() -> View {
    let mark = Painter::new()
        .stroke_color(white())
        .line_width(2.)
        .stroke_svg("M3 7L12 2L21 7L12 12ZM3 12L12 17L21 12M3 17L12 22L21 17");
    view()
        .size(px(36.))
        .rounded(px(11.))
        .bg(ACCENT)
        .items_center()
        .justify_center()
        .child(canvas(mark).size(px(24.)))
}
pub(super) fn hint(s: String) -> View {
    view()
        .max_w(px(420.))
        .bg(INK)
        .rounded(px(6.))
        .p(px(9.))
        .child(text(s).text_size(px(13.)).text_color(white()))
}
