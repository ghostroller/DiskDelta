use super::{chart, data::*, style::*};
use diskdelta::{
    model::{State, local},
    query::DiskView,
};
use eframe::egui::*;

fn status(ui: &mut Ui, d: &DiskView) {
    let latest = &d.latest;
    let name = d.disk.identity.model.as_deref().unwrap_or(&latest.path);
    let width = ui.available_width();
    let narrow = width < 700.;
    let time = |at: Option<i64>| {
        let full = at.map(local).unwrap_or_else(|| "暂无".into());
        let compact = if narrow {
            full.get(5..16)
        } else {
            full.get(..16)
        };
        (compact.unwrap_or(&full).to_owned(), full)
    };
    let valid = time(d.valid.as_ref().map(|s| s.at));
    let due = time(d.present.then_some(d.disk.due));
    let state = if d.present {
        latest.reading.state.label()
    } else {
        "未发现"
    };
    let path = format!(
        "盘 {}    {}    {}",
        d.disk.id,
        latest.path,
        d.disk.identity.serial.as_deref().unwrap_or("")
    );
    let columns = [
        (
            width * 0.32,
            heading(name, 16.),
            d.disk.identity.label(),
            muted(&path),
            path,
        ),
        (
            width * 0.15,
            RichText::new(state).color(if d.present && latest.reading.state == State::Read {
                INK
            } else {
                WARN
            }),
            state.into(),
            if d.disk.watch {
                RichText::new("观察期").color(WARN)
            } else {
                RichText::new("常规").color(ACCENT)
            },
            d.disk.identity.label(),
        ),
        (
            width * 0.2,
            muted("最近有效"),
            valid.1.clone(),
            valid.0.into(),
            valid.1,
        ),
        (
            width * 0.2,
            muted(if !latest.valid {
                "下次重试"
            } else {
                "下次到期"
            }),
            due.1.clone(),
            due.0.into(),
            due.1,
        ),
    ];
    for (width, first, hint, second, detail) in columns {
        ui.vertical(|ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 3.;
            for (text, tooltip) in [(first, hint), (second, detail)] {
                ui.allocate_ui_with_layout(
                    vec2(width, 20.),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(Label::new(text).selectable(false).truncate())
                            .on_hover_text(tooltip);
                    },
                );
            }
        });
    }
}

fn observation(ui: &mut Ui, d: &DiskView, target: Option<u32>) {
    let cause = match (d.watch_smart, d.watch_io) {
        (true, true) => "SMART 异常（介质指标增长或健康警告）、同盘重复 I/O",
        (true, false) => "SMART 异常（介质指标增长或健康警告）",
        (false, true) => "同盘重复 I/O",
        (false, false) => "旧记录的观察依据不完整，请核对快照和系统事件",
    };
    let target = target.map_or_else(|| "未知".into(), |n| n.to_string());
    ui.colored_label(
        WARN,
        format!(
            "当前观察依据    {cause}    已连续稳定 {} / {target} 次",
            d.disk.stable
        ),
    );
    ui.label(muted(recovery_conditions(
        d.watch_smart,
        d.watch_io,
        &d.watch_fields,
    )));
}

fn recovery_conditions(
    smart: bool,
    io: bool,
    required: &std::collections::BTreeMap<String, String>,
) -> String {
    let mut conditions = String::from("解除条件    连续完整读取，无新增异常且警告已解除");
    if io {
        conditions.push_str("，I/O 日志覆盖完整");
    }
    if !required.is_empty() {
        let fields = required.keys().map(|k| metric(k)).collect::<Vec<_>>();
        conditions.push_str(&format!("。需复核{}，单位须一致", fields.join("、")));
    } else if smart || !io {
        conditions.push_str("。旧记录未注明复核字段，若比上次缺少指标或单位变化，本次不计稳定");
    }
    conditions
}

#[test]
fn only_an_unknown_legacy_cause_shows_missing_review_fields() {
    let mut fields = std::collections::BTreeMap::new();
    let io = recovery_conditions(false, true, &fields);
    assert!(io.contains("I/O 日志覆盖完整") && !io.contains("旧记录"));
    assert!(recovery_conditions(true, true, &fields).contains("旧记录"));
    assert!(recovery_conditions(false, false, &fields).contains("旧记录"));
    fields.insert("media_errors".into(), "count".into());
    let smart = recovery_conditions(true, false, &fields);
    assert!(smart.contains("需复核介质错误") && !smart.contains("温度") && !smart.contains("I/O"));
}

pub fn draw(
    ui: &mut Ui,
    d: &Page,
    f: &mut Filter,
    key: &mut String,
    metrics: &mut bool,
    target: Option<u32>,
) {
    if let Some(r) = &d.home.last {
        for text in [&r.problem, &r.log_gap] {
            if !text.is_empty() {
                ui.colored_label(WARN, text);
            }
        }
    }
    if d.home.disks.is_empty() && d.home.slots.is_empty() {
        ui.label("暂无硬盘记录，请查看本次扫描结果和设备访问权限。");
    }
    if !d.home.disks.is_empty() {
        Frame::new()
            .fill(WHITE)
            .stroke(Stroke::new(1.0_f32, LINE))
            .corner_radius(13)
            .inner_margin(7)
            .show(ui, |ui| {
                // Only render the visible drives, even on a machine with many slots.
                ScrollArea::vertical()
                    .id_salt("drives")
                    .max_height(215.)
                    .show_rows(ui, 63., d.home.disks.len(), |ui, range| {
                        for i in range {
                            let disk = &d.home.disks[i];
                            let selected = d.selected == Some(disk.disk.id);
                            let (r, response) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 63.),
                                Sense::click(),
                            );
                            let label = disk.disk.identity.label();
                            response.widget_info(|| {
                                WidgetInfo::selected(
                                    WidgetType::SelectableLabel,
                                    true,
                                    selected,
                                    &label,
                                )
                            });
                            if response.hovered() || selected || response.has_focus() {
                                ui.painter().rect_filled(
                                    r,
                                    8.,
                                    if selected { WASH } else { CANVAS },
                                );
                            }
                            if response.has_focus() {
                                ui.painter().rect_stroke(
                                    r,
                                    8.,
                                    Stroke::new(1.0_f32, ACCENT),
                                    StrokeKind::Inside,
                                );
                            }
                            let area = r.shrink2(vec2(14., 10.));
                            ui.scope_builder(
                                UiBuilder::new()
                                    .max_rect(area)
                                    .layout(Layout::left_to_right(Align::Center)),
                                |ui| {
                                    ui.spacing_mut().item_spacing = vec2(10., 5.);
                                    status(ui, disk);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.colored_label(
                                            ACCENT,
                                            if selected { "" } else { "查看" },
                                        );
                                    });
                                },
                            );
                            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                f.show(Tab::Overview, Some(disk.disk.id));
                                key.clear();
                            }
                        }
                    });
            });
    }
    for slot in d.home.slots.iter().filter(|s| s.snapshot.disk.is_none()) {
        let s = &slot.snapshot;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                WARN,
                format!(
                    "待确认    {}    {}    {}    {}",
                    s.path,
                    local(s.at),
                    s.reading.state.label(),
                    s.reading.detail
                ),
            );
            if let Some(t) = slot.retry_at {
                ui.label(muted(format!("复查于 {}", local(t))));
            }
            if ui.link("追溯记录").clicked() {
                f.show(Tab::History, None);
                f.unconfirmed = true;
            }
        });
        if !s.reason.is_empty() {
            ui.label(&s.reason);
        }
    }
    let Some(disk) = d
        .home
        .disks
        .iter()
        .find(|disk| Some(disk.disk.id) == d.selected)
    else {
        return;
    };
    let s = &disk.latest;
    if !s.valid || !disk.present || !s.reading.detail.is_empty() {
        ui.colored_label(
            WARN,
            format!(
                "最近采集    {}    {}    {}",
                local(s.at),
                s.reading.state.label(),
                s.reading.detail
            ),
        );
    }
    ui.add_space(4.);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(heading(
                format!(
                    "盘 {}   {}",
                    disk.disk.id,
                    if *metrics {
                        "当前指标"
                    } else {
                        "变化趋势"
                    }
                ),
                18.,
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.link("系统事件").clicked() {
                    f.show(Tab::Events, d.selected);
                }
                if ui.link("快照对比").clicked() {
                    f.show(Tab::History, d.selected);
                }
                if ui
                    .link(if *metrics {
                        "变化趋势"
                    } else {
                        "当前指标"
                    })
                    .clicked()
                {
                    *metrics = !*metrics;
                }
            });
        });
        ui.add_space(3.);
        if *metrics {
            if let Some(s) = &disk.valid {
                ui.label(muted(format!("最近有效快照 #{}    {}", s.id, local(s.at))));
                Grid::new("values")
                    .min_col_width(115.)
                    .spacing([22., 11.])
                    .show(ui, |ui| {
                        for (name, m) in &s.reading.metrics {
                            ui.label(metric(name)).on_hover_text(name);
                            ui.label(m.value.to_string());
                            ui.label(muted(unit_name(&m.unit))).on_hover_text(&m.unit);
                            ui.end_row();
                        }
                    });
            } else {
                ui.label("没有有效指标");
            }
        } else {
            chart::timeline(ui, &d.history, key);
            if d.more {
                ui.label(muted("展示最近 120 次采集，完整历史可在快照对比中查看。"));
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(heading("采集时的判断依据", 16.));
            ui.label(muted(format!(
                "快照 #{}    {}    {}",
                s.id,
                s.rule,
                local(s.at)
            )));
        });
        for line in s.reason.split(" / ").filter(|s| !s.is_empty()) {
            ui.label(reason_line(line)).on_hover_text(line);
        }
        if disk.disk.watch {
            observation(ui, disk, target);
        }
        if let Some(alert) = &disk.alert {
            ui.collapsing("最近提醒与建议", |ui| {
                ui.label(alert);
            });
        }
    });
}
