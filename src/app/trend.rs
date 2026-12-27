//! Trend selection and plot coordinates, independent of the drawing backend.
use super::{
    Level,
    data::{metric, unit_name},
    overview::saved_metric_evidence,
};
use crate::{
    model::local,
    query::{self, Point, Snapshot},
};
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct Trend {
    pub key: String,
    pub keys: Vec<String>,
    pub latest: String,
    pub latest_issue: Option<String>,
    pub unit: String,
    pub at: String,
    pub base: Option<i128>,
    pub ticks: Vec<(f32, String)>,
    pub times: [String; 2],
    pub samples: Vec<Sample>,
    pub breaks: Vec<String>,
    pub plottable: bool,
}

/// Coordinates in the unit square, with (0, 0) at the top left.
#[derive(Debug, Clone)]
pub struct Sample {
    pub id: i64,
    pub x: f32,
    /// Missing readings and readings in a different unit are not plotted.
    pub y: Option<f32>,
    /// Draw a line to the previous sample only when this is true.
    pub connect: bool,
    pub warning: bool,
    pub level: Level,
    pub tooltip: String,
}

impl Trend {
    /// History is newest first. Keep the requested metric across refreshes
    /// whenever it still has a valid reading in the visible range.
    pub fn new(history: &[Snapshot], preferred: &str) -> Option<Self> {
        let keys: BTreeSet<&str> = history
            .iter()
            .filter(|s| s.valid && s.reading.valid())
            .flat_map(|s| s.reading.metrics.keys().map(String::as_str))
            .filter(|key| !key.starts_with("ata_raw_"))
            .collect();
        let key = [
            preferred,
            "media_errors",
            "reallocated",
            "temperature",
            "power_on_hours",
        ]
        .into_iter()
        .find(|key| keys.contains(key))
        .or_else(|| keys.first().copied())?;
        let points = query::trend(history, key);
        let (latest, value) = points.iter().rev().find_map(|p| Some((p, p.value?)))?;
        let (mut low, mut high, mut count) = (value, value, 0);
        let (mut start, mut end) = (latest.at, latest.at);
        for point in &points {
            start = start.min(point.at);
            end = end.max(point.at);
            if let Some(v) = point.value.filter(|_| point.unit == latest.unit) {
                low = low.min(v);
                high = high.max(v);
                count += 1;
            }
        }
        let (base, ticks) = axis(low, high);
        let mut breaks = Vec::new();
        let mut samples = Vec::with_capacity(points.len());
        let mut previous_plotted = false;
        let mut latest_issue = None;
        for (point, (index, snapshot)) in points.iter().zip(history.iter().enumerate().rev()) {
            let x = if start == end {
                0.5
            } else {
                point.at.abs_diff(start) as f32 / end.abs_diff(start) as f32
            };
            let y = point
                .value
                .filter(|_| point.unit == latest.unit)
                .map(|v| ordinate(v, low, high));
            if let Some(why) = point.break_reason {
                breaks.push(if why == "采集无效" {
                    format!("#{} {why}（{}）", point.id, point.state.label())
                } else {
                    format!("#{} {why}", point.id)
                });
            }
            // A break invalidates a delta, but not the device's own thresholds.
            let warning = point.break_reason.is_some() || y.is_none();
            let mut level = Level::from(point.state);
            let mut tooltip = tooltip(point, key);
            if warning {
                level = level.max(Level::Warning);
            }
            if y.is_some() {
                let (severity, why) = saved_metric_evidence(key, snapshot, &history[index + 1..]);
                level = level.max(severity);
                if severity >= Level::Warning {
                    tooltip.push_str(&format!("\n{why}"));
                }
                if severity == Level::Error && point.id == latest.id {
                    latest_issue = Some(why);
                }
            }
            samples.push(Sample {
                id: point.id,
                x,
                y,
                connect: previous_plotted && !warning,
                warning,
                level,
                tooltip,
            });
            previous_plotted = y.is_some();
        }
        Some(Self {
            key: key.to_owned(),
            keys: keys.into_iter().map(str::to_owned).collect(),
            latest: value.to_string(),
            latest_issue,
            unit: unit_name(&latest.unit).to_owned(),
            at: local(latest.at),
            base,
            ticks,
            times: [start, end].map(|at| {
                let label = local(at);
                label.get(5..19).unwrap_or(&label).to_owned()
            }),
            samples,
            breaks,
            plottable: count >= 2,
        })
    }

    /// Move in snapshot order, including gaps and points with equal times.
    pub fn step(&self, saved: Option<i64>, delta: isize) -> &Sample {
        let last = self.samples.len() - 1;
        let index = self
            .samples
            .iter()
            .position(|p| Some(p.id) == saved)
            .unwrap_or(last);
        &self.samples[index.saturating_add_signed(delta).min(last)]
    }

    /// Prefer the gap when a failed sample shares a time with a good one.
    pub fn nearest(&self, x: f32) -> &Sample {
        self.samples
            .iter()
            .min_by(|a, b| {
                (a.x - x)
                    .abs()
                    .total_cmp(&(b.x - x).abs())
                    .then_with(|| a.y.is_some().cmp(&b.y.is_some()))
            })
            .expect("a trend always has at least one reading")
    }
}

fn ordinate(value: i128, low: i128, high: i128) -> f32 {
    if low == high {
        0.5
    } else {
        // Subtract before conversion. The full i128 span also exceeds f32::MAX.
        (high.abs_diff(value) as f64 / high.abs_diff(low) as f64) as f32
    }
}

fn axis(low: i128, high: i128) -> (Option<i128>, Vec<(f32, String)>) {
    let span = high.abs_diff(low);
    let largest = high.unsigned_abs().max(low.unsigned_abs());
    let base = (largest >= 10_000_000 && span > 0 && span < largest / 10).then_some(low);
    let intervals = if span <= 5 { span } else { 4 };
    let ticks = (0..=intervals)
        .map(|i| {
            // Divide first so even a span of u128::MAX fits during interpolation.
            let n = intervals.max(1);
            let offset = span / n * i + span % n * i / n;
            let v = low.wrapping_add_unsigned(offset);
            let label = if base.is_some() {
                if offset >= 10_000_000 {
                    format!("+{:.2e}", offset as f64)
                } else {
                    format!("+{offset}")
                }
            } else if v.unsigned_abs() >= 10_000_000 {
                format!("{:.2e}", v as f64)
            } else {
                v.to_string()
            };
            (ordinate(v, low, high), label)
        })
        .collect();
    (base, ticks)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Metric, State};

    fn sample(id: i64, at: i64, state: State, value: i128) -> Snapshot {
        let mut s = Snapshot {
            id,
            at,
            disk: Some(1),
            valid: state == State::Read,
            ..Default::default()
        };
        s.reading.state = state;
        if s.valid {
            for (key, value, unit) in [("media_errors", value, "count"), ("temperature", 32, "°C")]
            {
                s.reading.metrics.insert(
                    key.into(),
                    Metric {
                        value,
                        unit: unit.into(),
                    },
                );
            }
        }
        s
    }

    #[test]
    fn axes_preserve_close_large_counters_and_the_full_signed_range() {
        let n = 1i128 << 98;
        let (base, ticks) = axis(n, n + 2);
        assert_eq!(base, Some(n));
        assert_eq!(
            ticks,
            [(1., "+0".into()), (0.5, "+1".into()), (0., "+2".into())]
        );
        assert_eq!(axis(-3, -3).1, [(0.5, "-3".into())]);
        let (_, ticks) = axis(i128::MIN, i128::MAX);
        assert_eq!(
            ticks.iter().map(|t| t.0).collect::<Vec<_>>(),
            [1., 0.75, 0.5, 0.25, 0.]
        );
    }

    #[test]
    fn gap_hover_reports_the_failure_and_lines_resume_after_a_good_read() {
        for state in [State::Timeout, State::Standby, State::Denied] {
            let history = [
                sample(4, 40, State::Read, 47),
                sample(3, 30, State::Read, 46),
                sample(2, 20, state, 0),
                sample(1, 10, State::Read, 45),
            ];
            let trend = Trend::new(&history, "unknown").unwrap();
            assert_eq!(trend.key, "media_errors");
            let p = trend.nearest(0.34);
            assert_eq!(p.id, 2);
            assert_eq!(
                p.level,
                if state == State::Standby {
                    Level::Warning
                } else {
                    Level::Error
                }
            );
            assert_eq!(trend.samples[0].level, Level::Good);
            assert_eq!(trend.samples[2].level, Level::Error);
            assert!(trend.samples[2].tooltip.contains("首尾差值 +1"));
            assert!(trend.samples[2].tooltip.contains("无法确定期间增量"));
            assert_eq!(trend.samples[3].level, Level::Error);
            assert!(trend.samples[3].tooltip.contains("新增介质错误"));
            assert_eq!(trend.latest_issue.as_deref(), Some("新增介质错误"));
            assert!(p.tooltip.contains("未知") && p.tooltip.contains(state.label()));
            assert_eq!(trend.nearest(0.6).id, 3);
            assert!(!trend.samples[2].connect && trend.samples[3].connect);
            assert!(trend.breaks[0].contains(state.label()));
        }
    }

    #[test]
    fn repeated_missing_fields_and_coverage_gaps_preserve_risk_without_connecting_samples() {
        let mut history = [
            sample(4, 40, State::Read, 27),
            sample(3, 30, State::Read, 0),
            sample(2, 20, State::Read, 0),
            sample(1, 10, State::Read, 0),
        ];
        for snapshot in &mut history[1..3] {
            snapshot.reading.metrics.remove("media_errors");
        }
        let trend = Trend::new(&history, "media_errors").unwrap();
        let last = trend.step(None, 0);
        assert!(!last.connect && last.warning);
        assert_eq!(last.level, Level::Error);
        let issue = trend.latest_issue.as_deref().unwrap();
        assert!(issue.contains("首尾差值 +27") && issue.contains("字段缺失"));
        assert!(issue.contains("介质错误计数上升") && last.tooltip.contains(issue));
        assert!(!issue.contains("新增") && !issue.contains("次/小时"));

        let mut history = [history[0].clone(), history[3].clone()];
        history[0].reading.coverage_gap = true;
        for snapshot in &mut history {
            let metrics = &mut snapshot.reading.metrics;
            let value = metrics.remove("media_errors").unwrap();
            metrics.insert("crc_errors".into(), value);
        }
        let trend = Trend::new(&history, "crc_errors").unwrap();
        let issue = trend.latest_issue.as_deref().unwrap();
        assert!(issue.contains("采集覆盖缺口") && issue.contains("链路异常计数上升"));
        assert!(!trend.step(None, 0).connect);
    }

    #[test]
    fn gaps_never_bridge_identity_time_unit_or_reset_boundaries() {
        let first = sample(1, 10, State::Read, 0);
        let mut other = first.clone();
        other.disk = Some(2);
        let mut rollback = first.clone();
        rollback.at = 20;
        let mut incompatible = first.clone();
        incompatible
            .reading
            .metrics
            .get_mut("media_errors")
            .unwrap()
            .unit = "sectors".into();
        for (previous, reason) in [
            (other, "硬盘身份"),
            (rollback, "时间未前进"),
            (incompatible, "单位变化"),
            (sample(1, 10, State::Read, 8), "重置"),
            (sample(1, 10, State::Read, 3), "无法确定期间增量"),
        ] {
            let history = [
                sample(3, 30, State::Read, 3),
                sample(2, 20, State::Timeout, 0),
                previous,
            ];
            let trend = Trend::new(&history, "media_errors").unwrap();
            let last = trend.step(None, 0);
            assert_eq!(trend.latest_issue, None);
            assert_eq!(last.level, Level::Warning);
            assert!(last.tooltip.contains(reason) && !last.connect);
            assert!(!last.tooltip.contains("历史存量"));
        }
    }

    #[test]
    fn stepping_keeps_same_second_samples_breaks_and_other_metrics_accessible() {
        let history = [
            sample(4, 30, State::Read, 2),
            sample(3, 20, State::Read, 10),
            sample(2, 10, State::Timeout, 0),
            sample(1, 10, State::Read, 8),
        ];
        for history in [&history[..], &history[2..]] {
            let trend = Trend::new(history, "").unwrap();
            assert_eq!(trend.plottable, history.len() == 4);
            if trend.plottable {
                let last = trend.step(None, 0);
                assert_eq!(last.level, Level::Warning);
                assert_eq!(trend.latest_issue, None);
                assert!(last.tooltip.contains("计数器重置") && !last.connect);
                assert!(trend.step(None, -1).tooltip.contains("前次缺少有效值"));
            }
            assert_eq!(trend.nearest(0.).id, 2);
            assert!(trend.step(Some(1), 1).tooltip.contains("超时"));
            let first = trend.step(Some(2), -1);
            assert!(first.tooltip.contains(&local(10)) && first.tooltip.contains("8 次"));
            assert_eq!(trend.step(Some(first.id), -1).id, 1);
            let other = Trend::new(history, "temperature").unwrap();
            assert!(other.step(Some(first.id), 0).tooltip.contains("32 °C"));
            assert_eq!(other.step(Some(first.id), 1).id, 2);
        }
    }

    #[test]
    fn raw_fields_and_incompatible_units_do_not_enter_the_scale() {
        let mut history = [
            sample(3, 30, State::Read, 4),
            sample(2, 20, State::Read, 3),
            sample(1, 10, State::Read, 999),
        ];
        let metrics = &mut history[2].reading.metrics;
        metrics.get_mut("media_errors").unwrap().unit = "sectors".into();
        metrics.insert("ata_raw_5".into(), Metric::default());
        let trend = Trend::new(&history, "ata_raw_5").unwrap();
        assert_eq!(trend.keys, ["media_errors", "temperature"]);
        assert_eq!(trend.samples[0].y, None);
        assert!(trend.samples[0].tooltip.contains("999 扇区"));
        assert_eq!(trend.samples[1].y, Some(1.));
        assert!(!trend.samples[1].connect && trend.samples[2].connect);
        history[2]
            .reading
            .metrics
            .retain(|k, _| k.starts_with("ata_raw_"));
        assert!(Trend::new(&history[2..], "").is_none());
        assert!(Trend::new(&[], "").is_none());
    }
}
