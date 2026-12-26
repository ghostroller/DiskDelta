use super::style::{ACCENT, DANGER, INK, LINE as GRID, MUTED, WARN, tint, tone};
use diskdelta::app::{Level, trend::Trend};
use nsh_core::{
    canvas::{CanvasGradient, CanvasTextAlign, CanvasTextBaseline},
    keymap::{Key, Keystroke},
    prelude::*,
};
use std::f32::consts::TAU;

const LEFT: f32 = 68.;
const RIGHT: f32 = 12.;
const TOP: f32 = 13.;
const BOTTOM: f32 = 153.;
const HEIGHT: f32 = 184.;

pub(super) fn plot(trend: Trend) -> impl IntoElement {
    let base = trend.base;
    let plottable = trend.plottable;
    let breaks = trend.breaks.len();
    let multiple = trend.samples.len() > 1;
    let data = stored(trend);
    let width = signal(0_f32);
    let selected = signal(None::<i64>);
    let hovered = signal(None::<i64>);
    let pointer_x = stored(None::<f32>);
    let current = move || hovered.get().or(selected.get());
    let level = move || data.with(|t| t.step(current(), 0).level);
    let detail = move || data.with(|t| t.step(current(), 0).tooltip.clone());
    let nearest = move |x: f32| {
        let position = (x - LEFT) / (width.get() - LEFT - RIGHT).max(1.);
        data.with(|t| t.nearest(position).id)
    };
    let step = move |by| {
        let id = data.with(|t| t.step(current(), by).id);
        selected.set(Some(id));
        hovered.set(None);
    };
    let button = move |id: &'static str, label: &'static str, by| {
        view()
            .test_id(id)
            .label(label)
            .cursor_pointer()
            .rounded(px(6.))
            .border_1()
            .border_color(GRID)
            .px(px(10.))
            .py(px(6.))
            .hover(|v| v.bg(rgb(0xe9f6f3)))
            .focus_visible(|v| v.outline(px(2.)).outline_color(ACCENT))
            .disabled(move || data.with(|t| t.step(current(), by).id == t.step(current(), 0).id))
            .disabled_style(|v| v.opacity(0.45))
            .on_press(move || step(by))
            .child(text(label).text_color(ACCENT).text_size(px(13.)))
    };

    let mut area = view()
        .flex_col()
        .gap(px(8.))
        .capture_keys(KeyCapture::keys([Key::Left, Key::Right].map(|key| {
            Keystroke {
                key,
                modifiers: Default::default(),
            }
        })))
        .on_key_down(move |e: &KeyEvent| match e.key.as_str() {
            "ArrowLeft" => step(-1),
            "ArrowRight" => step(1),
            _ => {}
        })
        .when_some(base, |v, base| {
            v.child(
                text(format!("纵轴显示与基准值 {base} 的差值"))
                    .text_size(px(12.))
                    .text_color(MUTED),
            )
        });
    if plottable {
        area = area.child(
            canvas(move || data.with(|t| draw(t, width.get(), current())))
                .test_id("trend-plot")
                .label(detail)
                .hint("使用左右方向键逐个查看快照")
                .focusable(true)
                .focus_visible(|v| v.outline(px(2.)).outline_color(ACCENT))
                .cursor(Cursor::Crosshair)
                .w_full()
                .h(px(HEIGHT))
                .flex_none()
                .on_layout(move |b: &Bounds<Points>| width.set(b.size.width.0))
                .on_mouse_move(move |e: &MouseEvent| {
                    // A repaint can repeat the last pointer position. Let the
                    // keyboard selection stand until the pointer moves again.
                    let x = e.position.x.0;
                    if pointer_x.with(|last| last.replace(x)) != Some(x) {
                        hovered.set(Some(nearest(x)));
                    }
                })
                .on_mouse_leave(move |_: &MouseEvent| {
                    pointer_x.with(|last| *last = None);
                    hovered.set(None);
                })
                .on_press(move |e: &PressEvent| {
                    if e.clicks > 0 {
                        selected.set(Some(nearest(e.position.x.0)));
                    }
                }),
        );
    } else {
        area = area.child(
            text("尚不足两次同单位的有效读数。下次检查后可在这里查看趋势。")
                .test_id("trend-plot")
                .focusable(true)
                .focus_visible(|v| v.outline(px(2.)).outline_color(ACCENT))
                .text_size(px(13.))
                .text_color(MUTED),
        );
    }
    area = area.child(
        view()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .bg(move || {
                tint(if level() >= Level::Warning {
                    level()
                } else {
                    Level::Neutral
                })
            })
            .rounded(px(8.))
            .p(px(10.))
            .child(
                text(detail)
                    .flex_1()
                    .min_w(px(0.))
                    .tabular_nums()
                    .text_size(px(13.))
                    .text_color(move || {
                        if level() >= Level::Warning {
                            tone(level())
                        } else {
                            INK
                        }
                    }),
            )
            .when(multiple, |v| {
                v.child(button("trend-previous", "上一点", -1))
                    .child(button("trend-next", "下一点", 1))
            }),
    );
    if breaks > 0 {
        let expanded = signal(false);
        area = area.child(
            text(move || {
                data.with(|t| match (breaks > 3, expanded.get()) {
                    (true, false) => format!("趋势中断    {} 等 {breaks} 处    展开", t.breaks[0]),
                    (true, true) => format!("趋势中断    {}    收起", t.breaks.join("，")),
                    _ => format!("趋势中断    {}", t.breaks.join("，")),
                })
            })
            .text_color(WARN)
            .text_size(px(13.))
            .when(breaks > 3, |v| {
                v.cursor_pointer()
                    .on_press(move || expanded.update(|open| *open = !*open))
            }),
        );
    }
    area
}

fn draw(trend: &Trend, width: f32, selected: Option<i64>) -> Painter {
    let right = width - RIGHT;
    if right <= LEFT {
        return Painter::new();
    }
    let x = |u: f32| LEFT + u * (right - LEFT);
    let y = |v: f32| TOP + v * (BOTTOM - TOP);
    let active = trend.step(selected, 0);
    let mut p = Painter::new()
        .font("12px sans-serif")
        .fill_color(MUTED)
        .text_baseline(CanvasTextBaseline::Middle)
        .text_align(CanvasTextAlign::Right)
        .stroke_color(GRID)
        .line_width(1.);
    for (v, label) in &trend.ticks {
        p = p
            .fill_text_max_width(label, LEFT - 12., y(*v), px(LEFT - 14.))
            .begin_path()
            .move_to(LEFT, y(*v))
            .line_to(right, y(*v))
            .stroke();
    }
    let time_width = px((right - LEFT) * 0.48);
    p = p
        .fill_text_max_width(&trend.times[1], right, HEIGHT - 10., time_width)
        .text_align(CanvasTextAlign::Left)
        .fill_text_max_width(&trend.times[0], LEFT, HEIGHT - 10., time_width);

    // Separate subpaths keep the fill from bridging a reset, unit change or gap.
    let gradient = CanvasGradient::linear(point(px(0.), px(TOP)), point(px(0.), px(BOTTOM)))
        .add_color_stop(percentage(0.), rgba(0x087e722e))
        .add_color_stop(percentage(1.), rgba(0x087e7203));
    p = p.fill_style(gradient).begin_path();
    for pair in trend.samples.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if b.connect
            && let (Some(ay), Some(by)) = (a.y, b.y)
        {
            p = p
                .move_to(x(a.x), BOTTOM)
                .line_to(x(a.x), y(ay))
                .line_to(x(b.x), y(by))
                .line_to(x(b.x), BOTTOM)
                .close_path();
        }
    }
    p = p.fill().stroke_color(ACCENT).line_width(2.3).begin_path();
    for point in &trend.samples {
        if let Some(v) = point.y {
            p = if point.connect {
                p.line_to(x(point.x), y(v))
            } else {
                p.move_to(x(point.x), y(v))
            };
        }
    }
    // Only highlight the interval ending at an abnormal reading. Never draw
    // over a missing sample, change of unit or reset.
    p = p.stroke().stroke_color(DANGER).begin_path();
    for pair in trend.samples.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if b.connect
            && b.level == Level::Error
            && let (Some(ay), Some(by)) = (a.y, b.y)
        {
            p = p.move_to(x(a.x), y(ay)).line_to(x(b.x), y(by));
        }
    }
    p = p.stroke().line_width(1.).line_dash(&[px(4.), px(4.)]);
    for point in &trend.samples {
        if point.y.is_none() || point.id == active.id {
            p = p
                .stroke_color(if point.level >= Level::Warning {
                    tone(point.level)
                } else {
                    MUTED
                })
                .begin_path()
                .move_to(x(point.x), TOP)
                .line_to(x(point.x), BOTTOM)
                .stroke();
        }
    }
    p = p.line_dash(&[]).line_width(2.).fill_color(white());
    let dense = (right - LEFT) < trend.samples.len() as f32 * 10.;
    // Keep isolated points visible even when the other markers would crowd the line.
    for (i, point) in trend.samples.iter().enumerate() {
        let interior = point.connect && trend.samples.get(i + 1).is_some_and(|p| p.connect);
        if point.id == active.id || (dense && interior && point.level < Level::Warning) {
            continue;
        }
        if let Some(v) = point.y {
            p = p
                .stroke_color(tone(point.level))
                .begin_path()
                .arc(x(point.x), y(v), 3., 0., TAU)
                .fill()
                .stroke();
        }
    }
    if let Some(v) = active.y {
        p = p
            .fill_color(tone(active.level))
            .stroke_color(white())
            .begin_path()
            .arc(x(active.x), y(v), 5.5, 0., TAU)
            .fill()
            .stroke();
    }
    p
}
