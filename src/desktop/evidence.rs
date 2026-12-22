//! Evidence views use the same typed comparisons and history as the CLI.
use super::{data::*, style::*};
use diskdelta::{
    model::local,
    query::{Comparison, Snapshot},
};
use eframe::egui::*;

fn disk_picker(ui: &mut Ui, p: &Page, f: &mut Filter) {
    let history = f.tab == Tab::History;
    let other = if history {
        "身份待确认"
    } else {
        "全部硬盘与主机"
    };
    let title = |id| {
        p.home
            .disks
            .iter()
            .find(|d| Some(d.disk.id) == id)
            .map(|d| format!("盘 {}    {}", d.disk.id, d.disk.identity.label()))
            .unwrap_or_else(|| other.into())
    };
    ComboBox::from_id_salt("disk")
        .width(260.)
        .truncate()
        .selected_text(title(p.selected))
        .show_ui(ui, |ui| {
            for id in p.home.disks.iter().map(|d| Some(d.disk.id)).chain([None]) {
                if ui.selectable_label(id == p.selected, title(id)).clicked() {
                    f.show(f.tab, id);
                    f.unconfirmed = history && id.is_none();
                }
            }
        });
}
fn pager(ui: &mut Ui, p: &Page, f: &mut Filter) {
    if ui
        .add_enabled(f.pages.len() > 1, Button::new("上一页"))
        .clicked()
    {
        f.pages.pop();
    }
    ui.label(muted(format!("第 {} 页", f.pages.len().max(1))));
    if ui
        .add_enabled(p.next.is_some(), Button::new("下一页"))
        .clicked()
        && let Some(start) = p.next
    {
        f.pages.push(start);
    }
}

fn comparison(ui: &mut Ui, c: &Comparison) {
    ui.horizontal_wrapped(|ui| {
        for (label, s) in [("起点", &c.from), ("终点", &c.to)] {
            ui.label(heading(format!("{label}  #{}", s.id), 14.));
            ui.label(muted(format!(
                "{}    {}",
                local(s.at),
                s.reading.state.label()
            )));
        }
    });
    if c.from.at >= c.to.at || c.from.id > c.to.id {
        ui.colored_label(WARN, "时间相同或顺序倒置，仅按所选顺序显示差值。");
    }
    for s in [&c.from, &c.to] {
        if c.show_warnings {
            for w in &s.reading.warnings {
                ui.colored_label(WARN, format!("#{}    {w}", s.id));
            }
        }
        if !s.reading.detail.is_empty() {
            ui.label(muted(format!("#{}    {}", s.id, s.reading.detail)));
        }
    }
    if c.rows.is_empty() {
        ui.label(muted("所选视图没有匹配的指标。"));
        return;
    }
    ui.add_space(2.);
    ScrollArea::horizontal().id_salt("changes").show(ui, |ui| {
        Grid::new("comparison")
            .num_columns(6)
            .spacing([17., 11.])
            .min_col_width(50.)
            .max_col_width(260.)
            .striped(true)
            .show(ui, |ui| {
                for label in ["字段", "单位", "旧值", "新值", "差值", "原因"] {
                    ui.label(muted(label));
                }
                ui.end_row();
                for row in &c.rows {
                    ui.label(metric(&row.key)).on_hover_text(&row.key);
                    ui.label(unit_name(&row.unit)).on_hover_text(&row.unit);
                    ui.label(&row.old);
                    ui.label(&row.new);
                    ui.label(heading(&row.delta, 14.));
                    ui.label(&row.reason);
                    ui.end_row();
                }
            });
    });
}
fn snapshot(ui: &mut Ui, s: &Snapshot, f: &mut Filter) {
    let unconfirmed = s.disk.is_none();
    ui.push_id(s.id, |ui| {
        toolbar(ui, 32., |ui| {
            ui.label(heading(format!("#{}    {}", s.id, local(s.at)), 15.));
            ui.colored_label(if s.valid { INK } else { WARN }, s.reading.state.label());
            if !unconfirmed {
                for (i, label) in ["设为起点", "设为终点"].into_iter().enumerate() {
                    if ui
                        .add_enabled(
                            f.pair[1 - i] != Some(s.id),
                            Button::selectable(f.pair[i] == Some(s.id), label),
                        )
                        .clicked()
                    {
                        f.pair[i] = Some(s.id);
                    }
                }
            }
            if ui.link("原始输出").clicked() {
                f.evidence = Some(Evidence::Raw(s.id));
            }
        });
        ui.label(muted(format!(
            "{}   {}   {}检查    运行 #{}    规则 {}",
            s.path,
            s.kind,
            trigger(&s.trigger),
            s.run,
            s.rule
        )));
        if !s.reading.detail.is_empty() {
            ui.label(&s.reading.detail);
        }
        if !s.reason.is_empty() {
            ui.label(
                s.reason
                    .split(" / ")
                    .map(reason_line)
                    .collect::<Vec<_>>()
                    .join("。"),
            )
            .on_hover_text(&s.reason);
        }
    });
}

pub fn history(ui: &mut Ui, p: &Page, f: &mut Filter) {
    card(ui, |ui| {
        toolbar(ui, 32., |ui| {
            disk_picker(ui, p, f);
            if p.selected.is_some() {
                for (i, name) in ["全部", "仅变化", "仅异常"].into_iter().enumerate() {
                    ui.selectable_value(&mut f.mode, i, name);
                }
            }
        });
        if p.selected.is_none() {
            ui.label(muted("待确认记录只能单独查看，无法确定同盘时禁止比较。"));
            return;
        }
        if f.pair != [None, None] {
            ui.horizontal_wrapped(|ui| {
                let label = |s: Option<i64>| s.map_or_else(|| "待选择".into(), |n| format!("#{n}"));
                ui.label(format!(
                    "起点 {}    终点 {}",
                    label(f.pair[0]),
                    label(f.pair[1])
                ));
                if ui.link("恢复最近两次有效快照").clicked() {
                    f.pair = [None, None];
                }
            });
        }
        match &p.comparison {
            Some(Ok(c)) => comparison(ui, c),
            Some(Err(e)) => {
                ui.colored_label(WARN, format!("{e:#}"));
            }
            None => {
                ui.label(muted("请在下方选择另一条快照，可跨页选取。"));
            }
        }
    });
    ui.add_space(6.);
    card(ui, |ui| {
        toolbar(ui, 32., |ui| {
            ui.label(heading("采集历史", 18.));
            pager(ui, p, f);
        });
        if p.history.is_empty() {
            ui.label(muted("暂无匹配的快照。"));
        }
        for s in &p.history {
            ui.separator();
            snapshot(ui, s, f);
        }
    });
}

pub fn events(ui: &mut Ui, p: &Page, f: &mut Filter) {
    card(ui, |ui| {
        toolbar(ui, 32., |ui| {
            for (i, name) in ["系统事件", "日志缺口", "扫描异常"].into_iter().enumerate()
            {
                if ui.selectable_value(&mut f.event_view, i, name).changed() {
                    f.pages.clear();
                }
            }
            if f.event_view == 0 {
                disk_picker(ui, p, f);
            }
        });
        toolbar(ui, 32., |ui| pager(ui, p, f));
        if p.events.is_empty() && p.runs.is_empty() {
            ui.label(muted("没有匹配的记录。"));
        }
        for e in &p.events {
            ui.separator();
            let kind = match e.kind.as_str() {
                "Reset" => "控制器重置",
                "Io" => "I/O 错误",
                "Timeout" => "请求超时",
                "Disconnect" => "设备断开",
                _ => &e.kind,
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(heading(kind, 16.));
                ui.label(e.disk.map_or_else(
                    || "主机或控制器，未归盘".to_string(),
                    |id| format!("盘 {id}"),
                ));
                ui.label(muted(format!("发生于 {}", local(e.at))));
            });
            ui.label(&e.summary);
            ui.label(muted(format!(
                "{}    {}    {}    {}",
                e.source,
                e.hint.as_deref().unwrap_or(""),
                e.serial.as_deref().unwrap_or(""),
                e.discovery()
            )))
            .on_hover_text(&e.key);
            if !e.correction.is_empty() {
                ui.colored_label(
                    WARN,
                    format!(
                        "原归属盘 {}    运行 #{} 更正    {}",
                        e.original_disk.unwrap_or_default(),
                        e.corrected_run.unwrap_or_default(),
                        e.correction
                    ),
                );
            }
            if matches!(e.kind.as_str(), "Timeout" | "Reset") {
                ui.label(muted("建议检查链路、供电和控制器。"));
            }
        }
        for run in &p.runs {
            ui.separator();
            ui.label(heading(
                format!("运行 #{}    {}", run.id, local(run.at)),
                15.,
            ));
            if f.event_view == 1 {
                ui.colored_label(WARN, &run.log_gap);
            } else {
                ui.label(&run.problem);
                if ui.link(format!("查看运行 #{} 原始输出", run.id)).clicked() {
                    f.evidence = Some(Evidence::Scan(run.id));
                }
            }
        }
    });
}

fn boundary(s: &str, byte: usize) -> usize {
    let mut i = byte.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

// Only lay out a single text page. A compact JSON record can be one long line.
pub fn raw(ctx: &Context, content: &str, offset: &mut usize) -> bool {
    let mut close = false;
    let mut open = true;
    let size = ctx.content_rect().size() * 0.8;
    Window::new("原始输出")
        .open(&mut open)
        .default_size(size)
        .collapsible(false)
        .show(ctx, |ui| {
            const BYTES: usize = 8192;
            let start = boundary(content, *offset);
            let end = boundary(content, *offset + BYTES);
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(start > 0, Button::new("上一段")).clicked() {
                    *offset = offset.saturating_sub(BYTES);
                }
                if ui
                    .add_enabled(end < content.len(), Button::new("下一段"))
                    .clicked()
                {
                    *offset += BYTES;
                }
                ui.label(muted(format!(
                    "字节 {} – {} / {}",
                    start,
                    end,
                    content.len()
                )));
                if ui.button("关闭").clicked() {
                    close = true;
                }
            });
            ScrollArea::vertical().id_salt(start).show(ui, |ui| {
                ui.add(
                    Label::new(RichText::new(&content[start..end]).monospace())
                        .wrap()
                        .selectable(true),
                );
            });
        });
    !open || close || ctx.input(|i| i.key_pressed(Key::Escape))
}

#[test]
fn raw_pages_preserve_long_unicode_lines_empty_streams_and_scan_boundaries() -> anyhow::Result<()> {
    use diskdelta::{db, query::evidence_text};
    let tmp = tempfile::tempdir()?;
    let db = db::open(&tmp.path().join("replay.sqlite"))?;
    db.execute_batch(
        "INSERT INTO runs(at,trigger,scan,problem,scan_timeout)
        VALUES(1,'manual','','未完成',1);
        INSERT INTO snapshots(run,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
        VALUES(1,1,'a','sat','','',1,'{}',0,'test','');",
    )?;
    let read = diskdelta::query::open(tmp.path(), true)?;
    let head = "快照 #1    退出码 1\nstderr\n";
    let divider = "\nstdout\n";
    let empty = evidence_text(&read, Evidence::Raw(1))?;
    assert_eq!(empty, format!("{head}{divider}"));
    let diag = format!("{}盘告警", "x".repeat(8191 - head.len()));
    let raw = "日志".repeat(8000);
    db.execute("UPDATE snapshots SET stderr=?,raw=?", (&diag, &raw))?;
    let view = evidence_text(&read, Evidence::Raw(1))?;
    assert_eq!(view, format!("{head}{diag}{divider}{raw}"));
    assert_eq!(boundary(&view, 8192), 8191);
    let mut rebuilt = String::new();
    for offset in (0..view.len()).step_by(8192) {
        rebuilt.push_str(&view[boundary(&view, offset)..boundary(&view, offset + 8192)]);
    }
    assert_eq!(view, rebuilt);
    db.execute("UPDATE runs SET scan_stderr=?,scan=?", (&diag, &raw))?;
    let scan = evidence_text(&read, Evidence::Scan(1))?;
    assert!(scan.starts_with("运行 #1    退出码 未知   超时\n未完成\nstderr\n"));
    assert!(scan.ends_with(&format!("{diag}{divider}{raw}")));
    assert!(read.is_autocommit());
    assert!(evidence_text(&read, Evidence::Raw(999)).is_err());
    Ok(())
}
