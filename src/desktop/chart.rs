use super::{
    data::{metric, unit_name},
    style::*,
};
use diskdelta::{
    model::local,
    query::{self, Point, Snapshot},
};
use eframe::egui::*;
use std::collections::BTreeSet;

fn ordinate(value: i128, low: i128, high: i128) -> f32 {
    if low == high {
        0.5
    } else {
        value.abs_diff(low) as f32 / high.abs_diff(low) as f32
    }
}

fn nearest(points: &[Point], cursor: f32, x: impl Fn(i64) -> f32) -> Option<&Point> {
    points.iter().min_by(|a, b| {
        (x(a.at) - cursor)
            .abs()
            .total_cmp(&(x(b.at) - cursor).abs())
            .then_with(|| a.value.is_some().cmp(&b.value.is_some()))
    })
}

fn tooltip(point: &Point, key: &str) -> String {
    let value = point.value.map_or_else(
        || "未知".into(),
        |v| format!("{v} {}", unit_name(&point.unit)),
    );
    format!(
        "#{}   {}   {}\n{} {}   {}",
        point.id,
        local(point.at),
        point.state.label(),
        metric(key),
        value,
        point.break_reason.unwrap_or("")
    )
}

fn tick(value: i128, base: Option<i128>) -> String {
    if let Some(base) = base {
        format!("+{}", value.abs_diff(base))
    } else if value.unsigned_abs() > 9_999_999 {
        format!("{:.2e}", value as f64)
    } else {
        value.to_string()
    }
}

pub fn timeline(ui: &mut Ui, history: &[Snapshot], key: &mut String) {
    let keys: BTreeSet<&str> = history
        .iter()
        .filter(|s| s.valid)
        .flat_map(|s| s.reading.metrics.keys().map(String::as_str))
        .filter(|k| !k.starts_with("ata_raw_"))
        .collect();
    if !keys.contains(key.as_str()) {
        let Some(first) = [
            "media_errors",
            "reallocated",
            "temperature",
            "power_on_hours",
        ]
        .into_iter()
        .find(|k| keys.contains(k))
        .or_else(|| keys.first().copied()) else {
            ui.label(muted("暂无有效读数，采集失败的记录可在快照中查看。"));
            return;
        };
        *key = first.to_string();
    }
    let points = query::trend(history, key);
    let Some(latest) = points.iter().rev().find(|p| p.value.is_some()) else {
        return;
    };
    let unit = &latest.unit;
    let values = || {
        points
            .iter()
            .filter(|p| p.unit == *unit)
            .filter_map(|p| p.value)
    };
    let low = values().min().unwrap();
    let high = values().max().unwrap();
    let mut next = key.clone();
    toolbar(ui, 34., |ui| {
        ui.label(heading(latest.value.unwrap().to_string(), 25.));
        ui.label(muted(format!(
            "{}    最近有效于 {}",
            unit_name(unit),
            local(latest.at)
        )));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ComboBox::from_id_salt("metric")
                .selected_text(metric(key))
                .width(178.)
                .truncate()
                .show_ui(ui, |ui| {
                    for k in keys {
                        ui.selectable_value(&mut next, k.to_string(), metric(k))
                            .on_hover_text(k);
                    }
                });
        });
    });
    if next != *key {
        *key = next;
        ui.ctx().request_repaint();
        return;
    }
    if values().count() < 2 {
        ui.add_space(15.);
        ui.label(muted(
            "尚不足两次同单位的有效读数。下次检查后可在这里查看趋势。",
        ));
    } else {
        let t0 = points.iter().map(|p| p.at).min().unwrap();
        let t1 = points.iter().map(|p| p.at).max().unwrap();
        let span = high.abs_diff(low);
        let base = (span > 0
            && span < 1_000_000
            && high.unsigned_abs().max(low.unsigned_abs()) >= 10_000_000)
            .then_some(low);
        if let Some(base) = base {
            ui.label(muted(format!("纵轴相对基准值 {base} 的差值")));
        }
        let (outer, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 195.), Sense::hover());
        let r = outer.shrink2(vec2(10., 22.));
        let r = Rect::from_min_max(r.min + vec2(52., 0.), r.max);
        let painter = ui.painter_at(outer);
        let font = FontId::proportional(12.);
        let ticks = if span <= 5 { span.max(1) } else { 4 };
        for i in 0..=ticks {
            if span == 0 && i > 0 {
                break;
            }
            let v = low.wrapping_add_unsigned(span / ticks * i + span % ticks * i / ticks);
            let y = r.bottom() - ordinate(v, low, high) * r.height();
            painter.hline(r.x_range(), y, Stroke::new(1.0_f32, LINE));
            let v = tick(v, base);
            painter.text(
                pos2(r.left() - 12., y),
                Align2::RIGHT_CENTER,
                v,
                font.clone(),
                MUTED,
            );
        }
        for (x, t, align) in [
            (r.left(), t0, Align2::LEFT_TOP),
            (r.right(), t1, Align2::RIGHT_TOP),
        ] {
            let label = local(t);
            painter.text(
                pos2(x, r.bottom() + 8.),
                align,
                label.get(5..19).unwrap_or(&label),
                font.clone(),
                MUTED,
            );
        }
        let x = |at: i64| r.left() + r.width() * (at - t0) as f32 / (t1 - t0).max(1) as f32;
        let mut previous = None;
        let mut nodes = Vec::new();
        for point in &points {
            let Some(v) = point.value.filter(|_| point.unit == *unit) else {
                previous = None;
                painter.vline(x(point.at), r.y_range(), Stroke::new(1.0_f32, WARN));
                continue;
            };
            let cur = pos2(
                x(point.at),
                r.bottom() - ordinate(v, low, high) * r.height(),
            );
            if point.break_reason.is_none()
                && let Some(prev) = previous
            {
                segment(&painter, prev, cur, r.bottom() + 3.);
            }
            nodes.push((cur, point));
            previous = Some(cur);
        }
        let closest = response.hover_pos().and_then(|m| nearest(&points, m.x, x));
        for (pos, point) in &nodes {
            let active = closest.is_some_and(|p| p.id == point.id);
            let color = if point.break_reason.is_some() {
                WARN
            } else {
                ACCENT
            };
            if active {
                painter.vline(pos.x, r.y_range(), Stroke::new(1.0_f32, MUTED));
            }
            if active || nodes.len() < 35 || point.id == latest.id || point.break_reason.is_some() {
                painter.circle(
                    *pos,
                    if active { 5. } else { 3.8 },
                    WHITE,
                    Stroke::new(2.2_f32, color),
                );
            }
        }
        if let Some(p) = closest {
            response.on_hover_text(tooltip(p, key));
        }
    }
    let breaks: Vec<_> = points
        .iter()
        .filter_map(|p| {
            p.break_reason.map(|why| {
                if why == "采集无效" {
                    format!("#{} {why}（{}）", p.id, p.state.label())
                } else {
                    format!("#{} {why}", p.id)
                }
            })
        })
        .collect();
    if !breaks.is_empty() {
        ui.colored_label(WARN, format!("趋势中断    {}", breaks.join("，")));
    }
}

fn segment(p: &Painter, a: Pos2, b: Pos2, base: f32) {
    let mut mesh = Mesh::default();
    let tint = ACCENT.gamma_multiply(0.14);
    for (v, color) in [
        (a, tint),
        (b, tint),
        (pos2(b.x, base), Color32::TRANSPARENT),
        (pos2(a.x, base), Color32::TRANSPARENT),
    ] {
        mesh.colored_vertex(v, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(Shape::mesh(mesh));
    p.line_segment([a, b], Stroke::new(2.5_f32, ACCENT));
}
#[test]
fn fine_changes_on_large_counters_are_visible() {
    let n = 1i128 << 98;
    assert_eq!(ordinate(n + 1, n, n + 2), 0.5);
    assert_eq!(ordinate(-3, -3, -3), 0.5);
}

#[test]
fn gap_hover_reports_the_actual_failure_instead_of_a_neighbors_value() {
    use diskdelta::model::State;
    let point = |id, state, value| Point {
        id,
        at: id * 10,
        state,
        value,
        unit: "count".into(),
        break_reason: value.is_none().then_some("采集无效"),
    };
    for state in [State::Timeout, State::Standby, State::Denied] {
        let points = [
            point(1, State::Read, Some(45)),
            point(2, state, None),
            point(3, State::Read, Some(46)),
        ];
        let p = nearest(&points, 20.1, |t| t as f32).unwrap();
        let tip = tooltip(p, "media_errors");
        assert!(tip.contains("未知") && tip.contains(state.label()));
        assert_eq!(p.id, 2);
        assert_eq!(nearest(&points, 28., |t| t as f32).unwrap().value, Some(46));
    }
}

#[test]
fn close_large_tick_labels_retain_exact_offsets() {
    let base = 1i128 << 98;
    assert_eq!(tick(base, Some(base)), "+0");
    assert_eq!(tick(base + 1, Some(base)), "+1");
    assert_eq!(tick(base + 2, Some(base)), "+2");
}
