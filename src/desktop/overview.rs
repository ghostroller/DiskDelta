use super::{chart, data::*, style::*};
use diskdelta::{
    model::{State, local},
    query::DiskView,
};
use eframe::egui::*;

fn status(ui: &mut Ui, d: &DiskView) {
    let latest = &d.latest;
    let name = d.disk.identity.model.as_deref().unwrap_or(&latest.path);
    ui.vertical(|ui| {
        ui.set_width((ui.available_width() * 0.31).max(142.));
        ui.add(Label::new(heading(name, 16.)).truncate())
            .on_hover_text(d.disk.identity.label());
        ui.add(
            Label::new(muted(format!(
                "盘 {}    {}    {}",
                d.disk.id,
                latest.path,
                d.disk.identity.serial.as_deref().unwrap_or("")
            )))
            .truncate(),
        )
        .on_hover_text(&latest.path);
    });
    ui.vertical(|ui| {
        ui.set_width(82.);
        let state = if d.present {
            latest.reading.state.label()
        } else {
            "未发现"
        };
        ui.colored_label(
            if d.present && latest.reading.state == State::Read {
                INK
            } else {
                WARN
            },
            state,
        );
        ui.colored_label(
            if d.disk.watch { WARN } else { ACCENT },
            if d.disk.watch { "观察期" } else { "常规" },
        );
    });
    let narrow = ui.available_width() < 375.;
    let time = |at| {
        let text = local(at);
        if narrow {
            text.get(5..16).unwrap_or(&text).to_string()
        } else {
            text.get(..16).unwrap_or(&text).to_string()
        }
    };
    for (desc, value) in [
        ("最近有效", d.valid.as_ref().map(|s| time(s.at))),
        (
            if !latest.valid {
                "下次重试"
            } else {
                "下次到期"
            },
            d.present.then(|| time(d.disk.due)),
        ),
    ] {
        ui.vertical(|ui| {
            ui.set_width(if narrow { 92. } else { 135. });
            ui.label(muted(desc));
            ui.label(value.unwrap_or_else(|| "暂无".into()));
        });
    }
}

pub fn draw(ui: &mut Ui, d: &Page, f: &mut Filter, key: &mut String, metrics: &mut bool) {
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
                                    ui.spacing_mut().item_spacing = vec2(14., 5.);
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
                            ui.label(muted(&m.unit));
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
            ui.label(heading("判断依据", 16.));
            ui.label(muted(format!(
                "快照 #{}    {}    {}",
                s.id,
                s.rule,
                local(s.at)
            )));
        });
        for line in s.reason.split(" / ").filter(|s| !s.is_empty()) {
            if let Some((k, rest)) = line.split_once(' ')
                && metric(k) != k
            {
                ui.label(format!("{}    {}", metric(k), rest))
                    .on_hover_text(line);
            } else {
                ui.label(line);
            }
        }
        if disk.disk.watch {
            ui.colored_label(
                WARN,
                format!("观察期    已连续稳定 {} 次", disk.disk.stable),
            );
        }
        if let Some(alert) = &disk.alert {
            ui.collapsing("最近提醒与建议", |ui| {
                ui.label(alert);
            });
        }
    });
}
