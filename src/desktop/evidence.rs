//! History and event controls stay mounted while the requested rows change.
use super::{Ui, loading, picker::picker, style::*};
use diskdelta::app::{
    Command, Evidence, Level, Loading, Tab,
    records::{Change, Comparison, EventRow, Pager, Rows, SnapshotRow},
};
use nsh_core::prelude::*;

pub(super) fn records(ui: Ui, tab: Tab) -> View {
    let disks = computed(move || {
        let data = ui.records.get()?;
        Some((data.selected, data.disks.clone()))
    });
    let toolbar = line()
        .test_id("records-toolbar")
        .justify_between()
        .child(dynamic(move || {
            let slot = row().w(px(252.)).h(px(34.));
            let Some((selected, disks)) = disks.get() else {
                return slot.child(loading::placeholder(34.).flex_1());
            };
            if disks.is_empty() {
                return slot.child(muted("全部硬盘与主机"));
            }
            let key = |id: Option<i64>| id.map_or_else(|| "other".into(), |id| id.to_string());
            let options = disks
                .into_iter()
                .map(|(id, name)| (key(id), name))
                .collect();
            slot.child(picker("选择硬盘", key(selected), options, move |key| {
                ui.send(Command::ShowDisk(tab, key.parse().ok()));
            }))
        }));
    let pager = computed(move || ui.records.get().map(|data| data.pager.clone()));
    if tab == Tab::History {
        history(ui, toolbar, pager)
    } else {
        events(ui, toolbar, pager)
    }
}

fn filters(
    ui: Ui,
    labels: [&'static str; 3],
    id: &'static str,
    selection: Memo<Option<usize>>,
    command: fn(usize) -> Command,
) -> View {
    let mut tabs = row();
    for (i, label) in labels.into_iter().enumerate() {
        let selected = move || selection.get() == Some(i);
        tabs = tabs.child(
            target()
                .test_id(&format!("{id}-{i}"))
                .selected(selected)
                .disabled(move || selection.get().is_none())
                .flex_none()
                .whitespace_nowrap()
                .px(px(11.))
                .h(px(32.))
                .bg(move || if selected() { WASH } else { BACK })
                .hover(|v| v.bg(rgb(0xdcece9)))
                .on_press(move || ui.send(command(i)))
                .child(
                    body(label)
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || if selected() { ACCENT } else { MUTED }),
                ),
        );
    }
    tabs
}

fn paging(ui: Ui, pager: Memo<Option<Pager>>, footer: bool) -> View {
    let prefix = if footer { "records-footer" } else { "records" };
    row()
        .test_id(&format!("{prefix}-pager"))
        .child(
            regular("上一页")
                .test_id(&format!("{prefix}-previous"))
                .disabled(move || {
                    ui.loading.get().is_some()
                        || !pager.with(|p| p.as_ref().is_some_and(|p| p.previous))
                })
                .on_press(move || ui.send(Command::Previous)),
        )
        .child(dynamic(move || {
            let label = pager.get().map_or_else(|| "第 — 页".into(), |p| p.label);
            muted(label).tabular_nums()
        }))
        .child(
            regular("下一页")
                .test_id(&format!("{prefix}-next"))
                .disabled(move || {
                    ui.loading.get().is_some()
                        || !pager.with(|p| p.as_ref().is_some_and(|p| p.next))
                })
                .on_press(move || ui.send(Command::Next)),
        )
}

fn footer(
    ui: Ui,
    pager: Memo<Option<Pager>>,
    long: impl Fn() -> bool + 'static,
) -> impl IntoElement {
    when(
        move || long() && pager.with(|p| p.as_ref().is_some_and(|p| p.next || p.previous)),
        move || col().child(divider()).child(paging(ui, pager, true)),
    )
}

fn history(ui: Ui, toolbar: View, pager: Memo<Option<Pager>>) -> View {
    // A missing page and an unconfirmed disk are distinct. Only the latter
    // should explain why comparison is unavailable.
    let comparison = computed(move || {
        let data = ui.records.get()?;
        let Rows::History { comparison, .. } = &data.rows else {
            return None;
        };
        Some(comparison.clone())
    });
    let mode = computed(move || comparison.with(|c| c.as_ref()?.as_ref().map(|c| c.mode)));
    let toolbar = toolbar.child(filters(
        ui,
        ["全部", "仅变化", "仅异常"],
        "compare-mode",
        mode,
        Command::CompareMode,
    ));
    let result = col().child(dynamic(move || match comparison.get() {
        None => loading::placeholder(170.),
        Some(None) => col().child(warn("待确认记录只能单独查看，无法确定同盘时禁止比较。")),
        Some(Some(data)) => comparison_panel(ui, data),
    }));
    let comparison = card()
        .test_id("comparison-panel")
        .child(toolbar)
        .child(loading::region(
            ui,
            "comparison-results",
            "正在读取对比结果…",
            |area| {
                matches!(
                    area,
                    Loading::Page | Loading::Refresh | Loading::Comparison | Loading::History
                )
            },
            result,
        ));

    let snapshots = computed(move || {
        let data = ui.records.get()?;
        let Rows::History { snapshots, .. } = &data.rows else {
            return None;
        };
        Some(snapshots.clone())
    });
    // Preserve unaffected history rows when selecting an endpoint.
    let rows = col()
        .gap(px(12.))
        .child(dynamic(move || {
            snapshots.with(|rows| match rows {
                None => Some(loading::placeholder(188.)),
                Some(rows) if rows.is_empty() => Some(col().child(muted("暂无匹配的快照。"))),
                _ => None,
            })
        }))
        .child(each(
            move || snapshots.get().unwrap_or_default(),
            |s: &SnapshotRow| s.id,
            move |item, _| {
                col()
                    .gap(px(12.))
                    .test_id(&format!("snapshot-row-{}", item.get_untracked().id))
                    .child(divider())
                    .child(dynamic(move || snapshot(ui, item.get())))
            },
        ));
    let list = card()
        .test_id("snapshot-panel")
        .child(
            line()
                .justify_between()
                .child(title("采集历史"))
                .child(paging(ui, pager, false)),
        )
        .child(loading::region(
            ui,
            "snapshot-list",
            "正在读取采集历史…",
            |area| {
                matches!(
                    area,
                    Loading::Refresh | Loading::Snapshots | Loading::History
                )
            },
            rows,
        ))
        .child(footer(ui, pager, move || {
            snapshots.with(|rows| rows.as_ref().is_some_and(|rows| rows.len() > 5))
        }));
    col().gap(px(16.)).child(comparison).child(list)
}

fn events(ui: Ui, toolbar: View, pager: Memo<Option<Pager>>) -> View {
    let scope = computed(move || {
        let data = ui.records.get()?;
        let Rows::Events { view, .. } = &data.rows else {
            return None;
        };
        Some((*view, data.selected))
    });
    let view = computed(move || scope.get().map(|(view, _)| view));
    let toolbar = toolbar.child(filters(
        ui,
        ["系统事件", "日志缺口", "扫描异常"],
        "event-view",
        view,
        Command::EventView,
    ));
    let entries = computed(move || {
        let data = ui.records.get()?;
        let Rows::Events { entries, .. } = &data.rows else {
            return None;
        };
        Some(entries.clone())
    });
    let rows = col().child(dynamic(move || {
        let Some(entries) = entries.get() else {
            return loading::placeholder(214.);
        };
        let mut rows = col().gap(px(12.));
        if entries.is_empty() {
            return rows.child(muted("没有匹配的记录。"));
        }
        for item in entries {
            rows = rows.child(divider()).child(event(ui, item));
        }
        rows
    }));
    card()
        .test_id("event-panel")
        .child(toolbar)
        .child(paging(ui, pager, false))
        .child(dynamic(move || match scope.get() {
            Some((0, Some(_))) => Some(
                line()
                    .child(muted("仅显示已核实归属的事件。控制器和未归盘记录请到全部事件查看。").flex_1())
                    .child(ui.action("查看全部事件", Command::ShowDisk(Tab::Events, None), true)),
            ),
            Some((0, None)) => Some(col().child(muted(
                "系统设备编号可能被复用，与 DiskDelta 盘 ID 分开记录。未归盘的事件只能作为排查线索。",
            ))),
            _ => None,
        }))
        .child(loading::region(
            ui,
            "event-list",
            "正在读取记录…",
            |area| matches!(area, Loading::Page | Loading::Refresh | Loading::Events),
            rows,
        ))
        .child(footer(ui, pager, move || {
            entries.with(|rows| rows.as_ref().is_some_and(|rows| rows.len() > 5))
        }))
}

fn comparison_panel(ui: Ui, data: Comparison) -> View {
    let mut endpoints = line();
    for (i, (summary, state)) in data
        .endpoints
        .into_iter()
        .zip(data.endpoint_states)
        .enumerate()
    {
        endpoints = endpoints.child(
            col()
                .flex_1()
                .min_w(px(220.))
                .rounded(px(8.))
                .bg(BACK)
                .p(px(12.))
                .gap(px(4.))
                .child(
                    row()
                        .justify_between()
                        .child(muted(["起点", "终点"][i]).font_weight(FontWeight::MEDIUM))
                        .when(!state.is_empty(), |v| {
                            v.child(tag(state, data.endpoint_levels[i]))
                        }),
                )
                .child(body(summary).tabular_nums()),
        );
    }
    let mut panel = col().gap(px(12.)).child(endpoints);
    if data.manual {
        panel =
            panel.child(row().child(ui.action("恢复最近两次有效快照", Command::LatestPair, true)));
    }
    for message in data.health_alerts {
        panel = panel.child(danger(message).selectable(true));
    }
    for message in data.warnings {
        panel = panel.child(warn(message));
    }
    for note in data.notes {
        panel = panel.child(muted(note));
    }
    if !data.changes.is_empty() {
        let mut table = col().gap(px(0.)).child(
            row()
                .px(px(10.))
                .py(px(8.))
                .bg(BACK)
                .child(muted("字段 / 单位").flex_1().flex_grow(1.5))
                .child(muted("旧值").flex_1().text_right())
                .child(muted("新值").flex_1().text_right())
                .child(muted("差值").flex_1().text_right()),
        );
        for change in data.changes {
            table = table.child(change_row(change));
        }
        panel = panel.child(table);
    }
    panel
}

fn change_row(c: Change) -> View {
    let mut group = col()
        .gap(px(4.))
        .border_t_1()
        .border_color(LINE)
        .px(px(10.))
        .py(px(9.))
        .when(c.level == Level::Neutral, |v| v.hover(|s| s.bg(BACK)))
        .when(c.level != Level::Neutral, |v| v.bg(tint(c.level)));
    let name = line()
        .gap(px(5.))
        .child(body(c.name).font_weight(FontWeight::MEDIUM))
        .child(muted(c.unit))
        .tooltip(hint(c.key));
    let changed = c.old != c.new;
    let long = [&c.old, &c.new, &c.delta]
        .iter()
        .any(|s| s.chars().count() > 10);
    let value = |s| {
        body(s)
            .flex_1()
            .tabular_nums()
            .text_right()
            .selectable(true)
    };
    let old = value(c.old).text_color(if c.old_abnormal { DANGER } else { INK });
    let new = value(c.new)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if c.level == Level::Error { DANGER } else { INK });
    let delta = value(c.delta).font_weight(FontWeight::SEMIBOLD).text_color(
        if c.level == Level::Neutral && changed {
            INK
        } else {
            tone(c.level)
        },
    );
    // Full-width rows keep up to 39 digits of a SMART counter readable.
    if long {
        group = group.child(name);
        for (label, value) in ["旧值", "新值", "差值"].into_iter().zip([old, new, delta]) {
            group = group.child(row().child(muted(label)).child(value));
        }
    } else {
        group = group.child(
            row()
                .child(name.flex_1().flex_grow(1.5))
                .child(old)
                .child(new)
                .child(delta),
        );
    }
    group.when(!c.reason.is_empty(), |v| {
        v.child(muted(c.reason).text_color(tone(c.level)))
    })
}

fn snapshot(ui: Ui, s: SnapshotRow) -> View {
    let mut actions = row();
    if let Some(selected) = s.endpoints {
        for (i, label) in ["设为起点", "设为终点"].into_iter().enumerate() {
            actions = actions.child(
                ui.choice(label, Command::Endpoint(i, s.id), selected[i])
                    .test_id(&format!("endpoint-{i}-{}", s.id))
                    .disabled(selected[1 - i]),
            );
        }
    }
    actions = actions.child(
        ui.action("原始输出", Command::Inspect(Evidence::Raw(s.id)), true)
            .test_id(&format!("raw-{}", s.id)),
    );
    let heading = line()
        .child(
            body(s.heading)
                .font_weight(FontWeight::SEMIBOLD)
                .tabular_nums(),
        )
        .child(tag(s.state, s.level))
        .when(s.health_alert, |v| v.child(tag("健康警告", Level::Error)));
    col()
        .child(line().justify_between().child(heading).child(actions))
        .child(muted(s.metadata).selectable(true))
        .when(!s.detail.is_empty(), |v| {
            v.child(
                body(s.detail)
                    .selectable(true)
                    .text_color(if s.level >= Level::Warning {
                        tone(s.level)
                    } else {
                        INK
                    }),
            )
        })
        .when(!s.reason.is_empty(), |v| {
            v.child(body(s.reason).selectable(true).tooltip(hint(s.original)))
        })
}

fn event(ui: Ui, item: EventRow) -> View {
    col()
        .child(
            line()
                .justify_between()
                .child(tag(item.heading, item.level))
                .child(muted(item.at).tabular_nums()),
        )
        .when(!item.summary.is_empty(), |v| {
            v.child(
                body(item.summary)
                    .selectable(true)
                    .text_color(if item.scan.is_some() { DANGER } else { INK }),
            )
        })
        .when(!item.source.is_empty(), |v| {
            v.child(
                muted(item.source)
                    .tabular_nums()
                    .selectable(true)
                    .tooltip(hint(item.key)),
            )
        })
        .when_some(item.context, |v, (text, level)| {
            v.child(
                col()
                    .rounded(px(7.))
                    .bg(tint(level))
                    .p(px(9.))
                    .child(body(text).selectable(true).text_color(tone(level))),
            )
        })
        .when_some(item.warning, |v, message| v.child(warn(message)))
        .when_some(item.advice, |v, advice| v.child(muted(advice)))
        .when_some(item.scan, |v, id| {
            v.child(row().child(ui.action(
                format!("查看运行 #{id} 原始输出"),
                Command::Inspect(Evidence::Scan(id)),
                true,
            )))
        })
}
