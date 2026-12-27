//! Live hardware and saved checks are independent. In particular, a successful
//! preview must never hide a saved failure or replace its metrics.
use super::{
    Level, Page,
    data::{metric, reason_line, unit_name},
    live::Preview,
};
use crate::{
    analysis,
    inventory::Drive,
    model::{Metric, Reading, State, local},
    query::{DiskView, Slot, Snapshot},
};

#[derive(Clone, Debug)]
pub struct MetricRow {
    pub key: String,
    pub name: String,
    pub value: String,
    pub unit: String,
    pub level: Level,
    pub explanation: String,
}

/// Reuse the shared SMART rules. Prior readings are never inferred from the
/// system preview or from an older occupant of the same device path.
fn metric_evidence(key: &str, reading: &Reading, previous: Option<&Metric>) -> (Level, String) {
    let (explanation, abnormal) = analysis::explain(key, previous, &reading.metrics);
    let current = &reading.metrics[key];
    let reset = previous.is_some_and(|old| {
        old.unit == current.unit && analysis::counter(key) && old.value > current.value
    });
    let level = if reset {
        Level::Warning
    } else if abnormal {
        Level::Error
    } else if previous.is_some_and(|old| old.unit != current.unit) {
        Level::Warning
    } else if matches!(key, "health_passed" | "critical_warning") {
        Level::Good
    } else {
        Level::Neutral
    };
    (level, explanation)
}

/// The table and graph must agree even when a counter has just reappeared.
/// Walk the visible history newest first, stopping at the first actual value.
/// A difference across a gap is evidence of risk, never a measured interval.
pub(super) fn saved_metric_evidence(
    key: &str,
    snapshot: &Snapshot,
    older: &[Snapshot],
) -> (Level, String) {
    let reading = &snapshot.reading;
    if !analysis::cumulative(key) {
        let old = older
            .first()
            .filter(|s| {
                !reading.coverage_gap
                    && s.valid
                    && s.reading.valid()
                    && snapshot.disk.is_some()
                    && s.disk == snapshot.disk
                    && s.at < snapshot.at
                    && s.id < snapshot.id
            })
            .and_then(|s| s.reading.metrics.get(key));
        return metric_evidence(key, reading, old);
    }

    let current = &reading.metrics[key];
    let mut gap = reading
        .coverage_gap
        .then_some("同路径有待确认超时，采集覆盖缺口");
    let mut newer = snapshot;
    for prior in older {
        if snapshot.disk.is_none() || prior.disk != snapshot.disk {
            return (Level::Warning, "硬盘身份不同或待确认，中断比较".into());
        }
        if prior.id >= newer.id || prior.at >= newer.at {
            return (Level::Warning, "时间未前进，中断比较".into());
        }
        newer = prior;
        if !prior.valid || !prior.reading.valid() {
            gap.get_or_insert("采集无效");
            continue;
        }
        let Some(old) = prior.reading.metrics.get(key) else {
            gap = Some("字段缺失");
            continue;
        };
        if old.unit != current.unit {
            return (Level::Warning, "单位变化，中断比较".into());
        }
        if let Some(cause) = gap {
            if old.value < current.value
                && let Some(note) = analysis::interrupted_growth(key, cause)
            {
                let diff = current.value.abs_diff(old.value);
                return (Level::Error, format!("首尾差值 +{diff}，{note}"));
            }
            if old.value == current.value {
                break;
            }
        }
        return metric_evidence(key, reading, Some(old));
    }
    match gap {
        Some(cause) => (Level::Warning, format!("区间内{cause}，无法确定期间增量")),
        None => metric_evidence(key, reading, None),
    }
}

pub(super) fn reading_level(r: &Reading) -> Level {
    if !r.warnings.is_empty()
        || (r.valid()
            && r.metrics
                .keys()
                .any(|key| analysis::explain(key, None, &r.metrics).1))
    {
        Level::Error
    } else {
        Level::from(r.state)
    }
}

fn metrics(reading: &Reading, evidence: impl Fn(&str) -> (Level, String)) -> Vec<MetricRow> {
    reading
        .metrics
        .iter()
        .map(|(key, m)| {
            let (level, explanation) = evidence(key);
            MetricRow {
                key: key.clone(),
                name: metric(key).into(),
                value: m.value.to_string(),
                unit: unit_name(&m.unit).into(),
                level,
                explanation,
            }
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Live {
    pub title: String,
    pub at: Option<String>,
    pub notices: Vec<String>,
    pub drives: Vec<DriveRow>,
}

#[derive(Clone, Debug)]
pub struct DriveRow {
    /// Only meaningful within this preview, never a persistent disk ID.
    pub index: usize,
    pub name: String,
    pub description: String,
    pub status: String,
    pub level: Level,
    pub valid: bool,
    pub warnings: Vec<String>,
    pub expandable: bool,
    pub expanded: bool,
    pub io: Option<String>,
    pub detail: String,
    pub metrics: Vec<MetricRow>,
}

pub(super) fn preview(live: &Preview, expanded: Option<usize>) -> Live {
    let busy = live.busy();
    let drives = &live.view.drives;
    let mut notices = live.view.notices.clone();
    if !busy && drives.is_empty() && notices.is_empty() {
        notices.push("未检测到磁盘，请检查连接或在“计划与诊断”中检查依赖。".into());
    }
    Live {
        title: if busy {
            "正在检测本机磁盘…".into()
        } else {
            format!("本机磁盘    {}", drives.len())
        },
        at: live.at.map(local),
        notices,
        drives: drives
            .iter()
            .enumerate()
            .map(|(i, drive)| drive_row(drive, i, busy, expanded == Some(i)))
            .collect(),
    }
}

fn drive_row(drive: &Drive, index: usize, busy: bool, expanded: bool) -> DriveRow {
    let disk = &drive.physical;
    let reading = drive.reading.as_ref();
    let expandable = reading.is_some_and(|r| !r.metrics.is_empty() || !r.detail.is_empty());
    let expanded = expandable && expanded;
    let details = reading.filter(|_| expanded);
    let level = reading.map_or(Level::Neutral, reading_level);
    let mut warnings = reading.map(|r| r.warnings.clone()).unwrap_or_default();
    if let Some(r) = reading.filter(|r| level == Level::Error && r.valid() && r.warnings.is_empty())
    {
        for key in r.metrics.keys() {
            let (why, bad) = analysis::explain(key, None, &r.metrics);
            if bad {
                warnings.push(format!("{}    {why}", metric(key)));
            }
        }
    }
    let io = disk
        .io
        .as_ref()
        .filter(|_| expanded || reading.is_none_or(|r| !r.valid()));
    DriveRow {
        index,
        name: disk.name.clone(),
        description: drive.description(),
        status: if busy && disk.smart.is_none() {
            "正在读取 SMART…".into()
        } else {
            drive.status()
        },
        valid: reading.is_some_and(|r| r.state == State::Read && r.valid()),
        warnings,
        level,
        expandable,
        expanded,
        io: io.map(|io| {
            format!(
                "{}。macOS 当前驱动实例的累计值，重新连接或启动后可能重置。不能代替 SMART 或判定硬盘健康。",
                io.summary()
            )
        }),
        detail: details.map(|r| r.detail.clone()).unwrap_or_default(),
        metrics: details
            .map(|r| metrics(r, |key| metric_evidence(key, r, None)))
            .unwrap_or_default(),
    }
}

#[derive(Clone, Debug)]
pub struct Saved {
    pub notices: Vec<String>,
    pub scan_problem: bool,
    pub disks: Vec<DiskRow>,
    pub unconfirmed: Vec<String>,
    pub unconfirmed_levels: Vec<Level>,
    pub selected: Option<Details>,
    pub detail_notice: Option<DetailNotice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailNotice {
    Loading(i64),
    Failed(i64, String),
}

impl DetailNotice {
    pub fn disk(&self) -> i64 {
        match self {
            Self::Loading(id) | Self::Failed(id, _) => *id,
        }
    }
}

pub(super) fn detail_notice(page: &Page) -> Option<DetailNotice> {
    let disk = page.selected?;
    if page.reading_disk() {
        Some(DetailNotice::Loading(disk))
    } else {
        page.detail_error
            .as_ref()
            .map(|e| DetailNotice::Failed(disk, e.clone()))
    }
}

#[derive(Clone, Debug)]
pub struct DiskRow {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub state: String,
    pub level: Level,
    pub cadence: String,
    pub valid_at: String,
    pub due_label: String,
    pub due_at: String,
    pub warning: bool,
    pub watch: bool,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub struct Details {
    pub id: i64,
    pub warning: Option<String>,
    pub warning_level: Level,
    pub metrics_title: String,
    pub metrics: Vec<MetricRow>,
    pub snapshot: String,
    pub reasons: Vec<String>,
    pub reason_levels: Vec<Level>,
    pub observation: Option<[String; 2]>,
    pub alert: Option<String>,
}

pub(super) fn disk_choices(page: &Page) -> Vec<(i64, String)> {
    page.home
        .disks
        .iter()
        .map(|d| {
            let id = d.disk.id;
            (id, format!("盘 {id}    {}", d.disk.identity.label()))
        })
        .collect()
}

pub(super) fn saved(page: &Page, offline: bool, target: Option<u32>) -> Saved {
    let home = &page.home;
    let mut notices = Vec::new();
    if let Some(run) = &home.last {
        for message in [&run.problem, &run.log_gap] {
            if !message.is_empty() {
                notices.push(message.clone());
            }
        }
        if home.disks.is_empty() && home.slots.is_empty() {
            if offline {
                notices.push("这份回放中暂无硬盘快照。".into());
            } else {
                notices.push("尚未保存硬盘快照。点击“立即检查”可重新采集并保存。".into());
                notices.push("若检查仍失败，请前往“计划与诊断”检查依赖和 smartctl 路径。".into());
            }
        }
    }
    let (unconfirmed, unconfirmed_levels) = home
        .slots
        .iter()
        .filter(|s| s.snapshot.disk.is_none())
        .map(|s| {
            (
                unconfirmed(s),
                reading_level(&s.snapshot.reading).max(Level::Warning),
            )
        })
        .unzip();
    let displayed = page.displayed_disk();
    Saved {
        notices,
        scan_problem: home.last.as_ref().is_some_and(|r| !r.problem.is_empty()),
        disks: home
            .disks
            .iter()
            .map(|d| disk_row(d, page.selected == Some(d.disk.id)))
            .collect(),
        unconfirmed,
        unconfirmed_levels,
        selected: home
            .disks
            .iter()
            .find(|d| displayed == Some(d.disk.id))
            .map(|d| details(d, target, &page.history)),
        detail_notice: detail_notice(page),
    }
}

fn disk_row(d: &DiskView, selected: bool) -> DiskRow {
    let latest = &d.latest;
    let identity = &d.disk.identity;
    let serial = identity.serial.as_ref().or(identity.hardware.as_ref());
    let mut path = format!("盘 {}    {}", d.disk.id, latest.path);
    if let Some(serial) = serial {
        path.push_str("    ");
        path.push_str(serial);
    }
    let state = if d.present {
        latest.reading.state
    } else {
        State::Missing
    };
    let level = if d.present {
        reading_level(&latest.reading)
    } else {
        Level::Warning
    };
    DiskRow {
        id: d.disk.id,
        name: identity.model.as_ref().unwrap_or(&latest.path).clone(),
        path,
        state: if level == Level::Error && latest.reading.valid() {
            "健康警告".into()
        } else {
            state.label().into()
        },
        level,
        cadence: if d.disk.watch { "观察期" } else { "常规" }.into(),
        valid_at: d
            .valid
            .as_ref()
            .map_or_else(|| "暂无".into(), |s| local(s.at)),
        due_label: if latest.valid {
            "下次到期"
        } else {
            "下次重试"
        }
        .into(),
        due_at: if d.present {
            local(d.disk.due)
        } else {
            "暂无".into()
        },
        warning: state != State::Read,
        watch: d.disk.watch,
        selected,
    }
}

fn unconfirmed(slot: &Slot) -> String {
    let s = &slot.snapshot;
    let mut fields = vec![
        "待确认".to_owned(),
        s.path.clone(),
        local(s.at),
        s.reading.state.label().into(),
    ];
    if !s.reading.detail.is_empty() {
        fields.push(s.reading.detail.clone());
    }
    if let Some(at) = slot.retry_at {
        fields.push(format!("复查于 {}", local(at)));
    }
    if !s.reason.is_empty() {
        fields.push(s.reason.clone());
    }
    fields.join("    ")
}

fn details(d: &DiskView, target: Option<u32>, history: &[Snapshot]) -> Details {
    let s = &d.latest;
    // The last valid readings can be older than the decision being explained.
    let (metrics_title, metrics) = match &d.valid {
        Some(snapshot) => {
            let older = history
                .iter()
                .position(|s| s.id == snapshot.id)
                .map_or(&[][..], |index| &history[index + 1..]);
            (
                format!("最近有效快照 #{}    {}", snapshot.id, local(snapshot.at)),
                metrics(&snapshot.reading, |key| {
                    saved_metric_evidence(key, snapshot, older)
                }),
            )
        }
        None => ("没有有效指标".into(), vec![]),
    };
    // Use the stored field key before localising the explanation. A failed
    // read must not inherit an older snapshot's warnings or "passed" label.
    let (reasons, reason_levels) = s
        .reason
        .split(" / ")
        .filter(|line| !line.is_empty())
        .map(|line| {
            let level = if s.reading.warnings.iter().any(|w| w == line) {
                Level::Error
            } else if s.valid {
                line.split_once(' ')
                    .and_then(|(key, _)| metrics.iter().find(|m| m.key == key))
                    .map_or(Level::Neutral, |m| m.level)
            } else {
                Level::from(s.reading.state)
            };
            (reason_line(line), level)
        })
        .unzip();
    Details {
        id: d.disk.id,
        warning: (!s.valid
            || !d.present
            || !s.reading.detail.is_empty()
            || s.reading.state == State::Partial)
            .then(|| {
                format!(
                    "{}    {}    {}    {}",
                    if d.present {
                        "最近采集"
                    } else {
                        "本次未发现该盘，上次采集"
                    },
                    local(s.at),
                    s.reading.state.label(),
                    s.reading.detail
                )
            }),
        metrics_title,
        metrics,
        warning_level: if !d.present {
            Level::Warning
        } else if s.reading.state == State::Read {
            Level::Neutral
        } else {
            Level::from(s.reading.state)
        },
        snapshot: format!("快照 #{}    {}    {}", s.id, s.rule, local(s.at)),
        reasons,
        reason_levels,
        observation: d.disk.watch.then(|| observation(d, target)),
        alert: d.alert.clone(),
    }
}

fn observation(d: &DiskView, target: Option<u32>) -> [String; 2] {
    let cause = match (d.watch_smart, d.watch_io) {
        (true, true) => "SMART 异常（介质指标增长或健康警告）、同盘重复 I/O",
        (true, false) => "SMART 异常（介质指标增长或健康警告）",
        (false, true) => "同盘重复 I/O",
        (false, false) => "旧记录的观察依据不完整，请核对快照和系统事件",
    };
    let target = target.map_or_else(|| "未知".into(), |n| n.to_string());
    let mut conditions = String::from("解除条件    连续完整读取，无新增异常且警告已解除");
    if d.watch_io {
        conditions.push_str("，I/O 日志覆盖完整");
    }
    if !d.watch_fields.is_empty() {
        let fields = d.watch_fields.keys().map(|k| metric(k)).collect::<Vec<_>>();
        conditions.push_str(&format!("。需复核{}，单位须一致", fields.join("、")));
    } else if d.watch_smart || !d.watch_io {
        conditions.push_str("。旧记录未注明复核字段，若比上次缺少指标或单位变化，本次不计稳定");
    }
    [
        format!(
            "当前观察依据    {cause}    已连续稳定 {} / {target} 次",
            d.disk.stable
        ),
        conditions,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::Disk,
        inventory::{DriverIo, Physical},
        model::Metric,
        query::{Run, Snapshot},
    };

    fn reading() -> Reading {
        Reading {
            state: State::Read,
            metrics: [(
                "media_errors".into(),
                Metric {
                    unit: "count".into(),
                    value: 1i128 << 98,
                },
            )]
            .into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_comparable_error_growth_is_red() {
        let mut r = reading();
        let key = "media_errors";
        let mut prior = r.metrics[key].clone();
        assert_eq!(reading_level(&r), Level::Good);
        assert_eq!(metric_evidence(key, &r, None).0, Level::Neutral);
        assert_eq!(metric_evidence(key, &r, Some(&prior)).0, Level::Neutral);
        prior.value -= 1;
        assert_eq!(metric_evidence(key, &r, Some(&prior)).0, Level::Error);
        r.metrics
            .insert("power_on_hours".into(), r.metrics[key].clone());
        assert_eq!(
            metric_evidence("power_on_hours", &r, Some(&prior)).0,
            Level::Neutral
        );
        prior.value += 2;
        assert_eq!(metric_evidence(key, &r, Some(&prior)).0, Level::Warning);
        prior.unit = "sectors".into();
        prior.value = 0;
        assert_eq!(metric_evidence(key, &r, Some(&prior)).0, Level::Warning);
    }

    #[test]
    fn device_warnings_are_visible_without_a_previous_sample() {
        let mut r = reading();
        for (key, value) in [
            ("health_passed", 0),
            ("critical_warning", 1),
            ("pending", 2),
        ] {
            r.metrics.insert(
                key.into(),
                Metric {
                    unit: "count".into(),
                    value,
                },
            );
            assert_eq!(reading_level(&r), Level::Error);
            assert_eq!(metric_evidence(key, &r, None).0, Level::Error);
            r.metrics.remove(key);
        }
        r.metrics.insert(
            "temperature".into(),
            Metric {
                unit: "°C".into(),
                value: 64,
            },
        );
        assert_eq!(reading_level(&r), Level::Good);
        r.metrics.insert(
            "temperature_limit".into(),
            Metric {
                unit: "°C".into(),
                value: 64,
            },
        );
        assert_eq!(reading_level(&r), Level::Error);
        r.metrics.clear();
        r.state = State::Denied;
        assert_eq!(reading_level(&r), Level::Error);
    }

    #[test]
    fn preview_preserves_warnings_and_driver_io_without_claiming_smart() {
        let mut live = Preview::default();
        live.view.drives.push(Drive {
            physical: Physical {
                name: "USB Disk".into(),
                path: "/dev/disk4".into(),
                bus: "USB".into(),
                capacity: 2_000_398_934_016,
                smart: Some("未读到 USB 硬盘的 SMART 数据".into()),
                io: Some(DriverIo {
                    read: 1000,
                    written: 0,
                    read_errors: 2,
                    write_errors: 0,
                }),
            },
            reading: None,
        });
        let row = &preview(&live, None).drives[0];
        assert!(!row.valid && !row.expandable);
        assert!(row.description.contains("2.00 TB") && row.status.contains("未读到 USB"));
        assert!(row.io.as_ref().unwrap().contains("读错误 2 次"));
        live.view.drives[0].reading = Some(Reading {
            detail: "详情".into(),
            warnings: vec!["设备警告".into()],
            ..reading()
        });
        let row = &preview(&live, None).drives[0];
        assert!(row.expandable && !row.expanded && row.metrics.is_empty());
        assert_eq!(row.level, Level::Error);
        assert!(row.io.is_none() && row.status.contains("SMART 已读取"));
        assert_eq!(row.warnings, ["设备警告"]);
        let row = &preview(&live, Some(0)).drives[0];
        assert!(row.expanded && row.io.is_some());
        assert_eq!(row.detail, "详情");
        assert_eq!(row.metrics[0].name, "介质错误");
        assert_eq!(row.metrics[0].unit, "次");
        assert_eq!(row.metrics[0].value, (1i128 << 98).to_string());
    }

    #[test]
    fn failed_scan_has_separate_live_and_replay_guidance() {
        let mut page = Page::default();
        page.home.last = Some(Run {
            problem: "无法启动 smartctl".into(),
            ..Default::default()
        });
        let replay = saved(&page, true, None).notices.join("");
        assert!(replay.contains("无法启动 smartctl") && replay.contains("这份回放"));
        assert!(!replay.contains("立即检查"));
        let guidance = saved(&page, false, None).notices.join("");
        assert!(guidance.contains("无法启动 smartctl") && guidance.contains("点击“立即检查”"));
        page.home.slots.push(Slot {
            snapshot: Snapshot {
                path: "/dev/example".into(),
                ..Default::default()
            },
            present: true,
            retry_at: Some(30),
        });
        let saved = saved(&page, false, None);
        assert!(saved.scan_problem);
        assert_eq!(saved.unconfirmed_levels, [Level::Error]);
        assert_eq!(saved.notices, ["无法启动 smartctl"]);
        assert!(saved.unconfirmed[0].contains(&format!("复查于 {}", local(30))));
    }

    fn disk() -> DiskView {
        DiskView {
            disk: Disk {
                id: 2,
                watch: true,
                stable: 1,
                due: 30,
                identity: Default::default(),
            },
            present: true,
            latest: Snapshot {
                id: 4,
                disk: Some(2),
                reading: Reading {
                    state: State::Timeout,
                    ..Default::default()
                },
                ..Default::default()
            },
            valid: Some(Snapshot {
                id: 3,
                disk: Some(2),
                reading: reading(),
                valid: true,
                ..Default::default()
            }),
            watch_smart: true,
            watch_io: true,
            watch_fields: [("media_errors".into(), "count".into())].into(),
            alert: Some("另一条提醒".into()),
        }
    }

    #[test]
    fn returning_error_counter_marks_both_the_current_metric_and_saved_reason() {
        let mut d = disk();
        let mut current = d.valid.clone().unwrap();
        current.at = 30;
        current
            .reading
            .metrics
            .get_mut("media_errors")
            .unwrap()
            .value = 27;
        let mut first = current.clone();
        first.id = 1;
        first.at = 10;
        first.reading.metrics.get_mut("media_errors").unwrap().value = 0;
        let mut missing = first.clone();
        missing.id = 2;
        missing.at = 20;
        missing.reading.metrics = [("temperature".into(), Metric::default())].into();
        current.reason = "media_errors 0 → 27 count，首尾差值 +27，区间内字段缺失".into();
        d.latest = current.clone();
        d.valid = Some(current.clone());
        let history = [current, missing, first];
        let result = details(&d, None, &history);
        let row = &result.metrics[0];
        assert_eq!(row.level, Level::Error);
        assert_eq!(result.reason_levels, [Level::Error]);
        assert!(row.explanation.contains("首尾差值 +27"));
        assert!(row.explanation.contains("字段缺失"));
        assert!(row.explanation.contains("无法确定期间增量"));
        for phrase in ["历史存量", "新增", "次/小时"] {
            assert!(!row.explanation.contains(phrase));
        }

        // The previous value can be outside the bounded overview history.
        let limited = details(&d, None, &history[..2]);
        assert_eq!(limited.metrics[0].level, Level::Warning);
        assert!(limited.metrics[0].explanation.contains("无法确定期间增量"));
    }

    #[test]
    fn last_valid_metrics_are_distinct_from_the_latest_failed_read_and_current_watch() {
        let mut page = Page::default();
        page.home.disks.push(disk());
        page.selected = Some(2);
        let saved = saved(&page, false, Some(5));
        let row = &saved.disks[0];
        assert!(row.selected && row.warning && row.watch);
        assert_eq!(row.level, Level::Error);
        assert_eq!(row.due_label, "下次重试");
        assert_eq!(row.due_at, local(30));
        let details = saved.selected.unwrap();
        assert!(details.warning.unwrap().contains("超时"));
        assert_eq!(details.warning_level, Level::Error);
        assert_eq!(details.metrics[0].level, Level::Neutral);
        assert!(details.metrics_title.contains("快照 #3"));
        assert!(details.snapshot.contains("快照 #4"));
        let [cause, conditions] = details.observation.unwrap();
        assert!(cause.contains("SMART 异常") && cause.contains("重复 I/O"));
        assert!(cause.contains("稳定 1 / 5 次"));
        assert!(conditions.contains("需复核介质错误") && conditions.contains("I/O 日志覆盖完整"));
        assert_eq!(details.alert.as_deref(), Some("另一条提醒"));
    }

    #[test]
    fn only_an_unknown_legacy_cause_shows_missing_review_fields() {
        let mut d = disk();
        d.watch_fields.clear();
        assert!(observation(&d, None)[1].contains("旧记录"));
        d.watch_smart = false;
        let [cause, conditions] = observation(&d, None);
        assert!(cause.contains("稳定 1 / 未知 次"));
        assert!(conditions.contains("I/O 日志覆盖完整") && !conditions.contains("旧记录"));
        d.watch_io = false;
        assert!(observation(&d, None)[0].contains("观察依据不完整"));
        assert!(observation(&d, None)[1].contains("旧记录"));
    }
}
