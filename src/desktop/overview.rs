use super::{Ui, loading, picker::picker, plot::plot, style::*};
use diskdelta::app::{
    Command, Level, Overview, Tab, metric,
    overview::{DetailNotice, Details, DiskRow, DriveRow, Live, MetricRow},
    trend::Trend,
};
use nsh_core::prelude::*;

pub(super) fn preview(ui: Ui, live: Live, enabled: bool) -> View {
    card()
        .child(
            line()
                .child(title(live.title))
                .child(tag("只读预览", Level::Neutral))
                .child(live.at.map(muted))
                .child(spacer())
                .child(ui.action("重新检测", Command::Preview, enabled)),
        )
        .children(live.notices.into_iter().map(warn))
        .children(live.drives.into_iter().map(|drive| drive_row(ui, drive)))
}

fn drive_row(ui: Ui, d: DriveRow) -> View {
    col()
        .child(divider())
        .child(
            row()
                .pt(px(4.))
                .gap(px(14.))
                .child(
                    view()
                        .size(px(42.))
                        .rounded(px(10.))
                        .bg(tint(d.level))
                        .justify_center()
                        .items_center()
                        .child(symbol(Tab::Overview, tone(d.level))),
                )
                .child(
                    col()
                        .gap(px(4.))
                        .flex_1()
                        .min_w(px(0.))
                        .child(body(d.name).font_weight(FontWeight::SEMIBOLD))
                        .child(muted(d.description)),
                )
                .child(
                    body(d.status)
                        .text_size(px(13.))
                        .text_color(if d.warnings.is_empty() {
                            tone(d.level)
                        } else {
                            INK
                        })
                        .tabular_nums()
                        .flex_1()
                        .min_w(px(0.)),
                )
                .when(d.expandable, |v| {
                    v.child(ui.action(
                        if d.expanded { "收起" } else { "详情" },
                        Command::Expand(d.index),
                        true,
                    ))
                }),
        )
        .children(d.warnings.into_iter().map(|s| danger(s).selectable(true)))
        .child(d.io.map(muted))
        .when(!d.detail.is_empty(), |v| {
            v.child(body(d.detail).selectable(true))
        })
        .when(!d.metrics.is_empty(), |v| v.child(metrics(d.metrics)))
}

pub(super) fn saved(ui: Ui, data: Overview, compact: bool) -> View {
    let saved = data.saved;
    let mut out = col().gap(px(16.));
    if !saved.notices.is_empty() {
        out = out.child(
            card()
                .bg(if saved.scan_problem {
                    DANGER_BG
                } else {
                    WARN_BG
                })
                .children(saved.notices.into_iter().enumerate().map(|(i, s)| {
                    if i == 0 && saved.scan_problem {
                        danger(s).font_weight(FontWeight::SEMIBOLD).selectable(true)
                    } else {
                        warn(s).selectable(true)
                    }
                })),
        );
    }
    if !saved.disks.is_empty() {
        let count = saved.disks.len();
        let rows = col()
            .gap(px(4.))
            .children(saved.disks.into_iter().map(|d| disk_row(ui, d, compact)));
        let list = card().test_id("saved-disks").p(px(7.));
        out = out.child(if count > 3 {
            list.child(scroll().key("saved-disks").h(px(225.)).child(rows))
        } else {
            list.child(rows)
        });
    }
    if !saved.unconfirmed.is_empty() {
        out = out.child(
            card()
                .child(
                    row()
                        .child(title("身份待确认"))
                        .child(spacer())
                        .child(ui.action("追溯记录", Command::ShowDisk(Tab::History, None), true)),
                )
                .children(
                    saved
                        .unconfirmed
                        .into_iter()
                        .zip(saved.unconfirmed_levels)
                        .map(|(s, level)| body(s).text_color(tone(level)).selectable(true)),
                ),
        );
    }
    if let Some(d) = saved.selected {
        // Consume the initial model once. Later selections only rebuild the
        // inside of this card; the saved list stays mounted on completion.
        let initial = stored(Some((d, data.trend, data.metrics, data.truncated)));
        out = out.child(
            view()
                .flex_col()
                .flex_none()
                .test_id("disk-details")
                .child(dynamic(move || {
                    let id = ui.displayed.get()?;
                    let (d, trend, metrics, truncated) = initial
                        .with(Option::take)
                        .filter(|(d, ..)| d.id == id)
                        .or_else(|| {
                            ui.session.with(|s| {
                                let diskdelta::app::Content::Overview(data) = s.screen().content
                                else {
                                    return None;
                                };
                                Some((
                                    data.saved.selected?,
                                    data.trend,
                                    data.metrics,
                                    data.truncated,
                                ))
                            })
                        })?;
                    Some(
                        details(ui, d, trend, metrics, truncated)
                            .disabled(move || ui.detail.get().is_some())
                            .pointer_events(move || {
                                if ui.detail.get().is_some() {
                                    PointerEvents::None
                                } else {
                                    PointerEvents::Auto
                                }
                            }),
                    )
                }))
                .child(detail_mask(ui)),
        );
    }
    out
}

fn detail_mask(ui: Ui) -> impl IntoElement {
    let cover = || {
        view()
            .absolute()
            .inset(px(0.))
            .z_index(2)
            .rounded(px(14.))
            .items_center()
            .flex_col()
            .pt(px(48.))
            .bg(rgba(0xffffffbf))
            .on_press(|| {})
            .focusable(false)
    };
    dynamic(move || {
        let displayed = ui.displayed.get()?;
        ui.detail.get().map(|status| match status {
            DetailNotice::Loading(id) => {
                loading::loading_mask("detail-loading", &format!("正在读取盘 {id}…"))
                    .rounded(px(14.))
            }
            DetailNotice::Failed(id, message) => cover()
                .test_id("detail-error")
                .px(px(24.))
                .pt(px(18.))
                .child(
                    col()
                        .bg(DANGER_BG)
                        .border_1()
                        .border_color(DANGER)
                        .rounded(px(10.))
                        .p(px(14.))
                        .w_full()
                        .child(
                            line()
                                .child(danger(format!(
                                    "无法读取盘 {id}，下方仍为盘 {displayed} 的数据"
                                )))
                                .child(spacer())
                                .child(ui.action(
                                    "返回",
                                    Command::ShowDisk(Tab::Overview, Some(displayed)),
                                    true,
                                ))
                                .child(ui.action(
                                    "重试",
                                    Command::ShowDisk(Tab::Overview, Some(id)),
                                    true,
                                )),
                        )
                        .child(
                            scroll()
                                .max_h(px(82.))
                                .child(body(message).text_color(DANGER).selectable(true)),
                        ),
                ),
        })
    })
}

fn disk_row(ui: Ui, d: DiskRow, compact: bool) -> impl IntoElement {
    let selected = move || {
        ui.detail
            .get()
            .map_or_else(|| ui.displayed.get() == Some(d.id), |n| n.disk() == d.id)
    };
    let date = |name: &str, at: String| {
        // Keep the date and time together. The tooltip includes the UTC offset.
        let short = at
            .rsplit_once(' ')
            .filter(|(_, zone)| zone.starts_with(['+', '-']))
            .map_or(&*at, |(date, _)| date);
        col()
            .gap(px(5.))
            .w(px(if compact { 122. } else { 148. }))
            .child(muted(name))
            .child(
                body(short)
                    .tabular_nums()
                    .text_size(px(if compact { 12. } else { 13. }))
                    .tooltip(hint(at)),
            )
    };
    target()
        .test_id(&format!("saved-disk-{}", d.id))
        .selected(selected)
        .flex_row()
        .gap(px(if compact { 10. } else { 18. }))
        .justify_start()
        .px(px(12.))
        .py(px(12.))
        .bg(move || if selected() { WASH } else { rgb(0xffffff) })
        .hover(|v| v.bg(rgb(0xecf5f6)))
        .on_press(move || ui.send(Command::ShowDisk(Tab::Overview, Some(d.id))))
        .child(
            view()
                .w(px(3.))
                .h(px(33.))
                .rounded(px(2.))
                .bg(move || if selected() { ACCENT } else { LINE }),
        )
        .child(
            col()
                .gap(px(4.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    body(d.name.clone())
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .tooltip(hint(d.name)),
                )
                .child(muted(d.path.clone()).truncate().tooltip(hint(d.path))),
        )
        .child(
            col()
                .w(px(if compact { 80. } else { 112. }))
                .gap(px(5.))
                .child(
                    body(d.state)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tone(d.level)),
                )
                .child(muted(d.cadence).text_color(if d.watch { WARN } else { ACCENT })),
        )
        .child(date("最近有效", d.valid_at))
        .child(date(&d.due_label, d.due_at))
}

fn details(ui: Ui, d: Details, trend: Option<Trend>, show_metrics: bool, truncated: bool) -> View {
    let mut panel = card()
        .child(
            line()
                .child(title(format!("盘 {}", d.id)))
                .child(ui.choice("变化趋势", Command::ShowMetrics(false), !show_metrics))
                .child(ui.choice("当前指标", Command::ShowMetrics(true), show_metrics))
                .child(spacer())
                .child(ui.action(
                    "快照对比",
                    Command::ShowDisk(Tab::History, Some(d.id)),
                    true,
                ))
                .child(ui.action("系统事件", Command::ShowDisk(Tab::Events, Some(d.id)), true)),
        )
        .child(d.warning.map(|s| notice(s, d.warning_level)));
    if show_metrics {
        panel = panel
            .child(muted(d.metrics_title))
            .child(metrics(d.metrics));
    } else if let Some(t) = trend {
        let items = t
            .keys
            .iter()
            .map(|k| (k.clone(), metric(k).to_string()))
            .collect();
        panel = panel
            .child(
                line()
                    .gap(px(10.))
                    .child(
                        title(t.latest.clone())
                            .tabular_nums()
                            .text_size(px(30.))
                            .text_color(if t.latest_issue.is_some() {
                                DANGER
                            } else {
                                INK
                            })
                            .font_weight(FontWeight::BOLD),
                    )
                    .child(muted(t.unit.clone()))
                    .child(muted(format!("最近有效于 {}", t.at)).tabular_nums())
                    .child(spacer())
                    .child(picker("趋势指标", t.key.clone(), items, move |key| {
                        ui.send(Command::Metric(key))
                    })),
            )
            .child(t.latest_issue.clone().map(|s| notice(s, Level::Error)))
            .child(plot(t, ui.plot_width))
            .when(truncated, |v| {
                v.child(muted("展示最近 120 次采集，完整历史可在快照对比中查看。"))
            });
    } else {
        panel = panel.child(muted("暂无有效读数，采集失败的记录可在快照中查看。"));
    }
    panel = panel
        .child(divider())
        .child(
            line()
                .child(title("采集时的判断依据"))
                .child(muted(d.snapshot)),
        )
        .children(
            d.reasons
                .into_iter()
                .zip(d.reason_levels)
                .map(|(s, level)| {
                    if level >= Level::Warning {
                        notice(s, level)
                    } else {
                        view().child(body(s).tabular_nums().selectable(true))
                    }
                }),
        );
    if let Some([cause, conditions]) = d.observation {
        panel = panel.child(
            col()
                .bg(WARN_BG)
                .p(px(12.))
                .rounded(px(8.))
                .child(warn(cause))
                .child(muted(conditions)),
        );
    }
    if let Some(s) = d.alert {
        let open = signal(false);
        panel = panel
            .child(
                row().child(regular("最近提醒与建议").on_press(move || open.update(|v| *v = !*v))),
            )
            .child(dynamic(move || {
                open.get().then(|| body(s.clone()).selectable(true))
            }));
    }
    panel
}

fn notice(message: String, level: Level) -> View {
    view().bg(tint(level)).rounded(px(8.)).p(px(10.)).child(
        body(message)
            .tabular_nums()
            .text_color(tone(level))
            .selectable(true),
    )
}

fn metrics(rows: Vec<MetricRow>) -> View {
    if rows.is_empty() {
        return col();
    }
    col()
        .gap(px(0.))
        .child(
            row()
                .px(px(12.))
                .py(px(7.))
                .child(muted("SMART 指标").flex_1())
                .child(muted("读数").flex_1().text_right())
                .child(muted("单位").w(px(76.)))
                .child(muted("说明").flex_1()),
        )
        .children(rows.into_iter().enumerate().map(|(i, m)| {
            let ink = if m.level == Level::Neutral {
                INK
            } else {
                tone(m.level)
            };
            row()
                .px(px(12.))
                .py(px(8.))
                .rounded(px(5.))
                .bg(if m.level >= Level::Warning {
                    tint(m.level)
                } else if i % 2 == 0 {
                    BACK
                } else {
                    rgb(0xffffff)
                })
                .child(body(m.name).tooltip(hint(m.key)).flex_1().min_w(px(0.)))
                .child(
                    body(m.value)
                        .text_color(ink)
                        .tabular_nums()
                        .flex_1()
                        .min_w(px(0.))
                        .text_right()
                        .font_weight(FontWeight::SEMIBOLD)
                        .selectable(true),
                )
                .child(muted(m.unit).w(px(76.)))
                .child(
                    muted(m.explanation)
                        .text_color(tone(m.level))
                        .flex_1()
                        .min_w(px(0.)),
                )
        }))
}
