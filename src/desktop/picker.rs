use super::style::*;
use nsh_base::{SelectItem, select};
use nsh_core::prelude::*;

/// The session owns the selected key. NSH owns focus, popup and keyboard input.
pub(super) fn picker(
    label: &'static str,
    selected: String,
    options: Vec<(String, String)>,
    on_change: impl Fn(String) + 'static,
) -> impl IntoElement {
    let name = options
        .iter()
        .find(|(key, _)| key == &selected)
        .map_or_else(|| label.to_owned(), |(_, name)| name.clone());
    let items = options
        .into_iter()
        .map(|(key, name)| SelectItem::new(key, name))
        .collect::<Vec<_>>();
    let arrow = Painter::new()
        .stroke_color(MUTED)
        .line_width(1.6)
        .begin_path()
        .move_to(2., 5.)
        .line_to(7., 10.)
        .line_to(12., 5.)
        .stroke();
    let trigger = row()
        .cursor_pointer()
        .w(px(252.))
        .h(px(34.))
        .px(px(11.))
        .bg(white())
        .rounded(px(7.))
        .border_1()
        .border_color(LINE)
        .hover(|v| v.border_color(ACCENT))
        .focus_visible(|v| v.outline(px(2.)).outline_color(ACCENT))
        .child(
            body(name.clone())
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .tooltip(hint(name)),
        )
        .child(canvas(arrow).size(px(14.)));
    select()
        .accessibility_label(label)
        .searchable(items.len() > 9)
        .search_placeholder("搜索")
        .search_accessibility_label("搜索选项")
        .search_class("h-9 px-3 text-sm text-[#192b3a] border-b border-[#dfe6ed]")
        .empty(muted("无匹配项").p(px(10.)))
        .items(items)
        .value(selected)
        .trigger(trigger)
        .offset(px(5.))
        .popup_class("bg-white rounded-lg border border-[#dfe6ed] shadow-lg p-1")
        .item_class("px-3 py-2 text-sm text-[#192b3a] rounded-md selected:text-[#087e72] selected:bg-[#e3f4f0] focus:bg-[#edf3f8]")
        .on_change(move |value: &Option<SharedString>| {
            if let Some(key) = value {
                on_change(key.to_string());
            }
        })
}
