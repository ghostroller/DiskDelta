//! History and event views consume a single page of display data.
use super::{Ui, picker::picker, style::*};
use diskdelta::app::{
    Command, Evidence, Level, Tab,
    records::{Change, Comparison, EventRow, Pager, Records, Rows, SnapshotRow},
};
use nsh_core::prelude::*;

pub(super) fn records(ui: Ui, data: Records) -> impl IntoElement {
    let Records {
        disks,
        selected,
        pager,
        rows,
    } = data;
    let mut header = line().justify_between();
    if !disks.is_empty() {
        let tab = match &rows {
            Rows::History { .. } => Tab::History,
            Rows::Events { .. } => Tab::Events,
        };
        let key = |id: Option<i64>| id.map_or_else(|| "other".into(), |id| id.to_string());
        let options = disks
            .into_iter()
            .map(|(id, title)| (key(id), title))
            .collect();
        header = header.child(picker("选择硬盘", key(selected), options, move |key| {
            ui.send(Command::ShowDisk(tab, key.parse().ok()));
        }));
    }
    match rows {
        Rows::History {
            comparison,
            snapshots,
        } => {
            let panel = match comparison {
                Some(data) => comparison_panel(ui, header, data),
                None => card()
                    .child(header)
                    .child(warn("待确认记录只能单独查看，无法确定同盘时禁止比较。")),
            };
            let mut history = card().child(
                line()
                    .justify_between()
                    .child(title("采集历史"))
                    .child(paging(ui, &pager)),
            );
            if snapshots.is_empty() {
                history = history.child(muted("暂无匹配的快照。"));
            }
            let long = snapshots.len() > 5;
            for item in snapshots {
                history = history.child(divider()).child(snapshot(ui, item));
            }
            col()
                .gap(px(16.))
                .child(panel)
                .child(with_footer(ui, history, &pager, long))
        }
        Rows::Events { view, entries } => {
            let mut tabs = line();
            for (i, label) in ["系统事件", "日志缺口", "扫描异常"].into_iter().enumerate()
            {
                tabs = tabs.child(ui.choice(label, Command::EventView(i), view == i));
            }
            let mut panel = card().child(header.child(tabs)).child(paging(ui, &pager));
            if entries.is_empty() {
                panel = panel.child(muted("没有匹配的记录。"));
            }
            let long = entries.len() > 5;
            for item in entries {
                panel = panel.child(divider()).child(event(ui, item));
            }
            with_footer(ui, panel, &pager, long)
        }
    }
}

fn paging(ui: Ui, pager: &Pager) -> View {
    row()
        .child(ui.action("上一页", Command::Previous, pager.previous))
        .child(muted(pager.label.clone()).tabular_nums())
        .child(ui.action("下一页", Command::Next, pager.next))
}

fn with_footer(ui: Ui, panel: View, pager: &Pager, long: bool) -> View {
    panel.when(long && (pager.next || pager.previous), |v| {
        v.child(divider()).child(paging(ui, pager))
    })
}

fn comparison_panel(ui: Ui, header: View, data: Comparison) -> View {
    let mut modes = row();
    for (i, label) in ["全部", "仅变化", "仅异常"].into_iter().enumerate() {
        modes = modes.child(ui.choice(label, Command::CompareMode(i), data.mode == i));
    }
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
    let mut panel = card().child(header.child(modes)).child(endpoints);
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
