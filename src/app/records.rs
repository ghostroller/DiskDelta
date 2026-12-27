//! Owned, display-ready history and event pages. Comparisons, including the
//! decision to omit a delta or warning, are shared with the CLI.
use super::{
    Filter, Level, Page, Tab,
    data::{metric, reason_line, trigger, unit_name},
    overview::{disk_choices, reading_level},
};
use crate::{
    model::local,
    query::{Event, Snapshot},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Records {
    pub disks: Vec<(Option<i64>, String)>,
    pub selected: Option<i64>,
    pub pager: Pager,
    pub rows: Rows,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pager {
    pub label: String,
    pub previous: bool,
    pub next: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rows {
    History {
        comparison: Option<Comparison>,
        snapshots: Vec<SnapshotRow>,
    },
    Events {
        view: usize,
        entries: Vec<EventRow>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub mode: usize,
    pub manual: bool,
    pub endpoints: [String; 2],
    pub endpoint_levels: [Level; 2],
    pub endpoint_states: [String; 2],
    pub health_alerts: Vec<String>,
    pub warnings: Vec<String>,
    pub notes: Vec<String>,
    pub changes: Vec<Change>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: String,
    pub name: String,
    pub unit: String,
    pub old: String,
    pub new: String,
    pub delta: String,
    pub reason: String,
    pub old_abnormal: bool,
    pub level: Level,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRow {
    pub id: i64,
    pub heading: String,
    pub state: &'static str,
    pub valid: bool,
    pub level: Level,
    pub health_alert: bool,
    pub metadata: String,
    pub detail: String,
    pub reason: String,
    pub original: String,
    /// None for unconfirmed identities. Otherwise, start/end selection.
    pub endpoints: Option<[bool; 2]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRow {
    pub heading: String,
    pub level: Level,
    pub at: String,
    pub summary: String,
    pub source: String,
    pub key: String,
    pub context: Option<(String, Level)>,
    pub warning: Option<String>,
    pub advice: Option<&'static str>,
    pub scan: Option<i64>,
}

pub(super) fn records(page: &Page, filter: &Filter) -> Records {
    let history = filter.tab == Tab::History;
    let mut disks = Vec::new();
    if history || filter.event_view == 0 {
        disks.extend(
            disk_choices(page)
                .into_iter()
                .map(|(id, label)| (Some(id), label)),
        );
        let other = if history {
            "身份待确认"
        } else {
            "全部硬盘与主机"
        };
        disks.push((None, other.into()));
    }
    let rows = if history {
        Rows::History {
            comparison: page.selected.map(|_| comparison(page, filter)),
            snapshots: page.history.iter().map(|s| snapshot(s, filter)).collect(),
        }
    } else {
        let entries = if filter.event_view == 0 {
            page.events.iter().map(event).collect()
        } else {
            let gaps = filter.event_view == 1;
            page.runs
                .iter()
                .map(|run| EventRow {
                    heading: format!("运行 #{}", run.id),
                    level: if gaps { Level::Warning } else { Level::Error },
                    at: local(run.at),
                    summary: if gaps {
                        String::new()
                    } else {
                        run.problem.clone()
                    },
                    source: String::new(),
                    key: String::new(),
                    context: None,
                    warning: gaps.then(|| run.log_gap.clone()),
                    advice: None,
                    scan: (!gaps).then_some(run.id),
                })
                .collect()
        };
        Rows::Events {
            view: filter.event_view,
            entries,
        }
    };
    Records {
        disks,
        selected: page.selected,
        pager: Pager {
            label: format!("第 {} 页", filter.pages.len().max(1)),
            previous: filter.pages.len() > 1,
            next: page.next.is_some(),
        },
        rows,
    }
}

fn comparison(page: &Page, filter: &Filter) -> Comparison {
    let endpoint = |id: Option<i64>| id.map_or_else(|| "待选择".into(), |i| format!("#{i}"));
    let mut result = Comparison {
        mode: filter.mode,
        manual: filter.pair != [None; 2],
        endpoints: filter.pair.map(endpoint),
        endpoint_levels: [Level::Neutral; 2],
        endpoint_states: Default::default(),
        health_alerts: Vec::new(),
        warnings: Vec::new(),
        notes: Vec::new(),
        changes: Vec::new(),
    };
    let pair = match &page.comparison {
        Some(Ok(c)) => c,
        Some(Err(e)) => {
            result.warnings.push(format!("{e:#}"));
            return result;
        }
        None => {
            result
                .notes
                .push("请在下方选择另一条快照，可跨页选取。".into());
            return result;
        }
    };
    if pair.from.at >= pair.to.at || pair.from.id > pair.to.id {
        result
            .warnings
            .push("时间相同或顺序倒置，仅按所选顺序显示差值。".into());
    }
    for (i, s) in [&pair.from, &pair.to].into_iter().enumerate() {
        let state = s.reading.state;
        (result.endpoint_levels[i], result.endpoint_states[i]) = if health_alert(s) {
            (Level::Error, format!("{} · 健康警告", state.label()))
        } else {
            (Level::from(state), state.label().into())
        };
        result.endpoints[i] = format!("#{}    {}", s.id, local(s.at));
        if pair.show_warnings {
            result.health_alerts.extend(
                s.reading
                    .warnings
                    .iter()
                    .map(|w| format!("#{}    {w}", s.id)),
            );
        }
        if !s.reading.detail.is_empty() {
            result
                .notes
                .push(format!("#{}    {}", s.id, s.reading.detail));
        }
    }
    if pair.rows.is_empty() {
        result.notes.push("所选视图没有匹配的指标。".into());
    }
    result.changes = pair.rows.iter().map(change).collect();
    result
}

fn change(r: &crate::history::Difference) -> Change {
    // Preserve both ends of the shared comparison. A corrected health flag
    // highlights only the old value. A gap or reset makes a delta uncertain.
    let level = if r.interrupted {
        Level::Warning
    } else if r.new_abnormal {
        Level::Error
    } else {
        Level::Neutral
    };
    Change {
        key: r.key.clone(),
        name: metric(&r.key).into(),
        unit: unit_name(&r.unit).into(),
        old: r.old.clone(),
        new: r.new.clone(),
        delta: r.delta.clone(),
        reason: r.reason.clone(),
        old_abnormal: r.old_abnormal,
        level,
    }
}

fn health_alert(s: &Snapshot) -> bool {
    !s.reading.warnings.is_empty()
        || !s.reading.warning_causes.is_empty()
        || (s.valid && s.reading.valid() && reading_level(&s.reading) == Level::Error)
}

fn snapshot(s: &Snapshot, filter: &Filter) -> SnapshotRow {
    SnapshotRow {
        id: s.id,
        heading: format!("#{}    {}", s.id, local(s.at)),
        state: s.reading.state.label(),
        valid: s.valid,
        level: Level::from(s.reading.state),
        health_alert: health_alert(s),
        metadata: format!(
            "{}    {}    {}检查    运行 #{}    规则 {}",
            s.path,
            s.kind,
            trigger(&s.trigger),
            s.run,
            s.rule
        ),
        detail: s.reading.detail.clone(),
        reason: s
            .reason
            .split(" / ")
            .map(reason_line)
            .collect::<Vec<_>>()
            .join("。"),
        original: s.reason.clone(),
        endpoints: s.disk.map(|_| filter.pair.map(|id| id == Some(s.id))),
    }
}

fn event(e: &Event) -> EventRow {
    let (kind, level) = match e.kind.as_str() {
        "Reset" => ("控制器重置", Level::Warning),
        "Io" => ("I/O 错误", Level::Error),
        "Timeout" => ("请求超时", Level::Error),
        "Disconnect" => ("设备断开", Level::Warning),
        other => (other, Level::Neutral),
    };
    let disk = e
        .disk
        .map_or_else(|| "主机或控制器，未归盘".into(), |id| format!("盘 {id}"));
    let discovery = e.discovery();
    let physical = e
        .hint
        .as_deref()
        .and_then(|path| path.strip_prefix("/dev/pd"))
        .and_then(|index| index.parse::<u32>().ok())
        .filter(|_| e.source.starts_with("System/"))
        .map(|index| format!("Windows 物理盘 {index}（事件发生时）"));
    let source = [
        e.source.as_str(),
        physical.as_deref().unwrap_or_default(),
        e.hint.as_deref().unwrap_or_default(),
        e.serial.as_deref().unwrap_or_default(),
        &discovery,
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("    ");
    EventRow {
        heading: format!("{kind}    {disk}"),
        level,
        at: format!("发生于 {}", local(e.at)),
        summary: e.summary.clone(),
        source,
        key: e.key.clone(),
        context: e.context.as_ref().map(|c| {
            (
                c.caption(),
                if c.warning {
                    Level::Warning
                } else {
                    Level::Neutral
                },
            )
        }),
        warning: (!e.correction.is_empty()).then(|| {
            let original = e
                .original_disk
                .map_or_else(|| "未归盘".into(), |id| format!("盘 {id}"));
            let corrected = e
                .corrected_run
                .map_or_else(|| "运行编号未知".into(), |run| format!("运行 #{run}"));
            format!("原归属{original}    {corrected} 更正    {}", e.correction)
        }),
        advice: if e.source.eq_ignore_ascii_case("System/UASPStor #129") {
            Some("USB 存储链路重置。请检查硬盘盒、线材、接口和供电，端口号无法单独确认硬盘身份。")
        } else if matches!(e.kind.as_str(), "Timeout" | "Reset" | "Io") {
            Some("建议结合相近时间的 SMART 快照，检查链路、供电和控制器。")
        } else {
            None
        },
        scan: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reliable_growth_of_error_counters_is_red() {
        let mut diff = crate::history::Difference {
            key: "media_errors".into(),
            unit: "count".into(),
            old: "1".into(),
            new: "3".into(),
            delta: "+2".into(),
            reason: String::new(),
            old_abnormal: false,
            new_abnormal: true,
            interrupted: false,
        };
        assert_eq!(change(&diff).level, Level::Error);
        diff.interrupted = true;
        assert_eq!(change(&diff).level, Level::Warning);
        diff.interrupted = false;
        diff.new_abnormal = false;
        assert_eq!(change(&diff).level, Level::Neutral);
    }

    #[test]
    fn event_severity_depends_on_kind_even_without_translated_text() {
        for (kind, level) in [
            ("Reset", Level::Warning),
            ("Disconnect", Level::Warning),
            ("Io", Level::Error),
            ("Timeout", Level::Error),
            ("Other", Level::Neutral),
        ] {
            let row = event(&Event {
                kind: kind.into(),
                ..Default::default()
            });
            assert_eq!(row.level, level);
        }
    }

    #[test]
    fn system_disk_index_and_raid_port_do_not_become_diskdelta_ids() {
        let disk = event(&Event {
            source: "System/disk #153".into(),
            hint: Some("/dev/pd2".into()),
            kind: "Timeout".into(),
            ..Default::default()
        });
        assert!(disk.heading.contains("未归盘"));
        assert!(disk.source.contains("Windows 物理盘 2") && disk.source.contains("/dev/pd2"));
        let usb = event(&Event {
            source: "System/UASPStor #129".into(),
            kind: "Reset".into(),
            ..Default::default()
        });
        assert!(usb.heading.contains("未归盘") && usb.advice.unwrap().contains("USB"));
        assert!(!usb.source.contains("物理盘"));
    }

    #[test]
    fn event_keeps_occurrence_discovery_and_correction_separate() {
        let row = event(&Event {
            kind: "Timeout".into(),
            at: 150,
            found_at: Some(250),
            run: 4,
            original_disk: Some(3),
            disk: None,
            corrected_run: Some(5),
            correction: "设备路径已复用".into(),
            ..Default::default()
        });
        assert!(row.heading.contains("未归盘") && row.advice.is_some());
        assert!(row.at.contains(&local(150)));
        assert!(row.source.contains(&local(250)) && row.source.contains("运行 #4"));
        let warning = row.warning.unwrap();
        assert!(warning.contains("原归属盘 3") && warning.contains("运行 #5 更正"));
    }

    #[test]
    fn only_scan_failures_offer_the_runs_raw_output() {
        let mut page = Page::default();
        page.runs.push(crate::query::Run {
            id: 7,
            log_gap: "日志缺口".into(),
            problem: "扫描失败".into(),
            ..Default::default()
        });
        for event_view in [1, 2] {
            let record = records(
                &page,
                &Filter {
                    tab: Tab::Events,
                    event_view,
                    ..Default::default()
                },
            );
            assert!(record.disks.is_empty());
            let Rows::Events { entries, .. } = record.rows else {
                panic!()
            };
            assert_eq!(entries[0].scan, (event_view == 2).then_some(7));
            assert_eq!(
                entries[0].level,
                if event_view == 1 {
                    Level::Warning
                } else {
                    Level::Error
                }
            );
            assert_eq!(
                entries[0].warning.as_deref(),
                (event_view == 1).then_some("日志缺口")
            );
        }
    }
}
