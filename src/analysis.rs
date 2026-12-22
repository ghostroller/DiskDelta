//! Pure comparisons. The caller supplies prior valid samples, newest first.
use crate::model::{Metric, Metrics, Reading, State};
use std::collections::BTreeMap;

pub const RULE_VERSION: &str = "v6";

pub struct Sample {
    pub at: i64,
    pub metrics: Metrics,
    /// The interval to the next valid reading contains a coverage gap.
    pub interrupted: bool,
}

#[derive(Debug)]
pub struct Warning {
    /// Only current evidence belongs in the cooldown signature.
    pub signature: String,
    /// The message may additionally include earlier readings and differences.
    pub detail: String,
}

#[derive(Default, Debug)]
pub struct Report {
    pub notes: Vec<String>,
    pub warnings: BTreeMap<String, Warning>,
    pub growth: Vec<String>,
    pub interrupted: bool,
    pub(crate) comparison_gap: bool,
    pub media_growth: bool,
    /// Rising media counters have no active warning bit to identify them.
    pub(crate) media_counters: Vec<String>,
    pub repeated_io: bool,
    pub new_io: bool,
    pub log_gap: bool,
    pub transition: Option<String>,
}

/// Map a warning or growth cause to the measurement and, if applicable, the
/// exact threshold needed to check it again. High and low limits are distinct.
pub(crate) fn evidence<'a>(key: &'a str, metrics: &Metrics) -> (&'a str, Option<&'a str>) {
    match key {
        "temperature_limit" | "temperature_min" => ("temperature", Some(key)),
        "available_spare" => ("available_spare", Some("spare_threshold")),
        // Keep an explicit device threshold even if wear also reached 100%.
        "percentage_used" if metrics.contains_key("percentage_used_threshold") => {
            ("percentage_used", Some("percentage_used_threshold"))
        }
        "percentage_used_threshold" => ("percentage_used", Some(key)),
        k if k.starts_with("critical_warning_") => ("critical_warning", None),
        _ => (key, None),
    }
}

/// A previous alarm is clearable only when the evidence for that specific
/// condition is present again. An unrelated missing field is immaterial.
pub(crate) fn resolved(key: &str, r: &Reading) -> bool {
    let (field, limit) = evidence(key, &r.metrics);
    r.metrics
        .get(field)
        .is_some_and(|m| !field.starts_with("ata_failure_") || m.value == 0)
        && limit.is_none_or(|k| r.metrics.contains_key(k))
}

pub(crate) fn cumulative(key: &str) -> bool {
    matches!(
        key,
        "media_errors" | "reallocated" | "crc_errors" | "command_timeout"
    )
}

/// Background counters may reset too, but never indicate media wear on their own.
pub(crate) fn counter(key: &str) -> bool {
    cumulative(key)
        || matches!(
            key,
            "power_on_hours"
                | "data_units_read"
                | "data_units_written"
                | "lbas_read"
                | "lbas_written"
                | "unsafe_shutdowns"
        )
}

fn link(key: &str) -> bool {
    matches!(key, "crc_errors" | "command_timeout")
}

pub(crate) fn interrupted_growth(key: &str, cause: &str) -> Option<String> {
    let note = if link(key) {
        "链路异常计数上升，无法确定期间增量，请检查线缆或控制器"
    } else if cumulative(key) {
        "介质错误计数上升，无法确定期间增量，仍需关注"
    } else {
        return None;
    };
    Some(format!("区间内{cause}，{note}"))
}

fn threshold(metrics: &Metrics, key: &str, unit: &str) -> Option<i128> {
    metrics.get(key).filter(|v| v.unit == unit).map(|v| v.value)
}

pub fn explain(key: &str, old: Option<&Metric>, current: &Metrics) -> (String, bool) {
    let Some(m) = current.get(key) else {
        return ("本次缺失，未知".into(), false);
    };
    let v = m.value;
    let prev = old.filter(|b| b.unit == m.unit).map(|b| b.value);
    let up = prev.is_some_and(|b| v > b);
    let down = prev.is_some_and(|b| v < b);
    let (note, bad) = match key {
        "health_passed" if v == 0 => ("厂商健康检查失败", true),
        "health_passed" => ("厂商健康检查通过", false),
        "critical_warning" if v != 0 => ("NVMe 当前严重警告", true),
        "critical_warning" => ("未置警告位", false),
        k if k.starts_with("ata_failure_") && v == 1 => ("ATA 属性当前达到厂商失败阈值", true),
        k if k.starts_with("ata_failure_") => ("ATA 属性当前未达到厂商失败阈值", false),
        k if cumulative(k) && down => ("计数器回落或重置，中断速率，不能认定修复", true),
        k if link(k) && up => ("新增链路异常，检查线缆或控制器", true),
        k if cumulative(k) && up => ("新增介质错误", true),
        k if cumulative(k) && v > 0 => ("历史存量", false),
        k if cumulative(k) => ("未见新增", false),
        k if counter(k) && down => ("使用计数回落或重置，仅作背景", false),
        "pending" | "offline_uncorrectable" if down => ("数值回落，不能认定修复", v > 0),
        "pending" | "offline_uncorrectable" if v > 0 && up => ("当前非零且有新增", true),
        "pending" | "offline_uncorrectable" if v > 0 => ("当前非零", true),
        "pending" | "offline_uncorrectable" => ("当前为零", false),
        "percentage_used"
            if v >= threshold(current, "percentage_used_threshold", &m.unit).unwrap_or(100) =>
        {
            ("寿命消耗达到或超过阈值", true)
        }
        "percentage_used" if up => ("寿命消耗上升", false),
        "percentage_used" => ("寿命消耗比例", false),
        "available_spare"
            if threshold(current, "spare_threshold", &m.unit).is_some_and(|t| v <= t) =>
        {
            ("备用空间达到或低于阈值", true)
        }
        "available_spare" if down => ("备用空间下降", false),
        "available_spare" => ("备用空间比例", false),
        "temperature"
            if threshold(current, "temperature_limit", &m.unit).is_some_and(|t| v >= t) =>
        {
            ("温度达到或超过上限", true)
        }
        "temperature" if threshold(current, "temperature_min", &m.unit).is_some_and(|t| v <= t) => {
            ("温度达到或低于下限", true)
        }
        "temperature" if up => ("温度上升", false),
        "temperature" if down => ("温度下降", false),
        "temperature" => ("当前温度", false),
        "temperature_limit"
        | "temperature_min"
        | "spare_threshold"
        | "percentage_used_threshold" => ("设备提供的阈值", false),
        k if k.starts_with("ata_normalized_") => ("ATA 厂商归一化值", false),
        k if k.starts_with("ata_raw_") => ("厂商原值，不解释", false),
        _ => ("使用背景", false),
    };
    let limit = match key {
        "percentage_used" => {
            Some(threshold(current, "percentage_used_threshold", &m.unit).unwrap_or(100))
        }
        "available_spare" => threshold(current, "spare_threshold", &m.unit),
        "temperature" if bad => threshold(current, "temperature_min", &m.unit)
            .filter(|t| v <= *t)
            .or_else(|| threshold(current, "temperature_limit", &m.unit)),
        _ => None,
    };
    let note = match limit {
        Some(limit) if bad => format!("{note} {limit} {}", m.unit),
        _ => note.into(),
    };
    if old.is_some() && prev.is_none() {
        (format!("单位变化，中断比较，{note}"), bad)
    } else {
        (note, bad)
    }
}

fn interval(a: &Sample, b_at: i64, b: &Metric, key: &str) -> Option<(i128, i64)> {
    let first = a.metrics.get(key)?;
    let elapsed = b_at.checked_sub(a.at)?;
    let diff = b.value.checked_sub(first.value)?;
    (first.unit == b.unit && elapsed > 0 && diff >= 0).then_some((diff, elapsed))
}

// Compare integer quotients, then remainders. Each denominator fits i64,
// so the cross-products of the remainders fit i128 even for NVMe counters.
fn faster((delta, seconds): (i128, i64), (prior, earlier): (i128, i64)) -> bool {
    let (s, t) = (i128::from(seconds), i128::from(earlier));
    (delta / s, (delta % s) * t) > (prior / t, (prior % t) * s)
}

fn rate((delta, seconds): (i128, i64)) -> String {
    let value = delta as f64 * 3600.0 / seconds as f64;
    let n = if value < 0.0001 && delta > 0 {
        format!("{value:.3e}")
    } else {
        format!("{value:.4}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    };
    format!("+{delta}/{seconds}秒 = {n} 次/小时")
}

pub fn analyze(at: i64, r: &Reading, previous: &[Sample]) -> Report {
    let mut out = Report {
        warnings: crate::smart::warning_causes(r)
            .into_iter()
            .map(|(key, detail)| {
                (
                    key,
                    Warning {
                        signature: "active".into(),
                        detail,
                    },
                )
            })
            .collect(),
        ..Default::default()
    };
    if !r.valid() {
        return out;
    }
    let prior = previous.first();
    if r.coverage_gap {
        out.notes
            .push("相同路径有待确认的超时记录，存在采集覆盖缺口，未将超时归盘".into());
    }
    if prior.is_none() {
        out.notes.push("建立基线".into());
    }
    let time_ok = prior.is_none_or(|s| at > s.at);
    if !time_ok {
        out.interrupted = true;
        out.notes
            .push("时间未前进，中断变化比较，保留当前健康证据".into());
    }
    if let Some(p) = prior {
        for (k, m) in &p.metrics {
            if !r.metrics.get(k).is_some_and(|n| n.unit == m.unit)
                && !k.starts_with("ata_raw_")
                && !k.starts_with("ata_failure_")
                && !k.starts_with("ata_normalized_")
            {
                out.notes.push(format!("{k} 缺失或单位变化，中断比较"));
                // Stop only that comparison. Cadence separately validates
                // the fields required for this disk's active observation.
                out.comparison_gap = true;
            }
        }
    }
    for (key, m) in &r.metrics {
        // A missing field breaks the rate interval but does not establish a
        // fresh baseline. Stop at the first actual value, even if units differ.
        let baseline = if !time_ok {
            None
        } else if cumulative(key) {
            previous.iter().find(|s| s.metrics.contains_key(key))
        } else {
            prior
        };
        let observed = baseline.and_then(|s| s.metrics.get(key));
        let old = observed.filter(|v| v.unit == m.unit);
        let (why, bad) = explain(key, observed, &r.metrics);
        let v = m.value;
        let mut detail = format!("{key} {v} {} {why}", m.unit);
        if let Some(old) = old
            && (old.value != v || bad)
        {
            detail = format!("{key} {} → {v} {} {why}", old.value, m.unit);
        }
        match key.as_str() {
            k if cumulative(k) => {
                let unit_changed = observed.is_some() && old.is_none();
                if unit_changed || old.is_some_and(|o| o.value > v) {
                    out.interrupted = true;
                }
                if let Some(p) = baseline
                    && let Some(current) = interval(p, at, m, key)
                    && current.0 > 0
                {
                    let gap = if prior.is_some_and(|last| !last.metrics.contains_key(key)) {
                        Some("字段缺失")
                    } else if r.coverage_gap {
                        Some("相同路径存在待确认超时，采集覆盖缺口")
                    } else {
                        p.interrupted.then_some("采集无效")
                    };
                    if let Some(note) = gap.and_then(|cause| interrupted_growth(key, cause)) {
                        detail = format!(
                            "{key} {} → {v} {}，首尾差值 +{}，{note}",
                            p.metrics[key].value, m.unit, current.0
                        );
                    } else if let Some(first) = previous
                        .get(1)
                        .filter(|first| !first.interrupted)
                        .and_then(|first| interval(first, p.at, &p.metrics[key], key))
                        .filter(|x| x.0 > 0)
                    {
                        detail.push_str(&format!("，前段 {}，本段 {}", rate(first), rate(current)));
                        if faster(current, first) {
                            detail.push_str("，增长加快");
                        } else {
                            detail.push_str("，持续增长");
                        }
                    } else {
                        detail.push_str(&format!("，{}", rate(current)));
                    }
                }
                if old.is_some_and(|o| o.value < v) {
                    if !link(key) {
                        out.media_growth = true;
                        out.media_counters.push(key.clone());
                    }
                    out.growth.push(detail.clone());
                }
                if v > 0 || bad || unit_changed {
                    out.notes.push(detail);
                }
            }
            "pending"
            | "offline_uncorrectable"
            | "temperature"
            | "percentage_used"
            | "available_spare" => {
                if bad {
                    if matches!(key.as_str(), "pending" | "offline_uncorrectable")
                        && old.is_some_and(|o| o.value < v)
                    {
                        out.media_growth |= !link(key);
                        out.growth.push(detail.clone());
                    }
                    let cause = match key.as_str() {
                        "temperature"
                            if threshold(&r.metrics, "temperature_min", &m.unit)
                                .is_some_and(|limit| v <= limit) =>
                        {
                            "temperature_min"
                        }
                        "temperature" => "temperature_limit",
                        "percentage_used" if v < 100 => "percentage_used_threshold",
                        _ => key.as_str(),
                    };
                    out.warnings.insert(
                        cause.into(),
                        Warning {
                            signature: format!("{v} {}", m.unit),
                            detail: detail.clone(),
                        },
                    );
                }
                if bad || old.is_some_and(|o| o.value != v) {
                    out.notes.push(detail);
                }
            }
            "health_passed" | "critical_warning" => {
                if bad {
                    for (cause, warning) in &mut out.warnings {
                        if cause.starts_with(key) {
                            warning.detail.push_str(&format!("，{detail}"));
                        }
                    }
                }
                out.notes.push(detail);
            }
            k if k.starts_with("ata_normalized_") => {
                let suffix = &k["ata_normalized_".len()..];
                if let Some(warning) = out.warnings.get_mut(&format!("ata_failure_{suffix}")) {
                    let label = suffix.replacen('_', " ", 1);
                    let detail = if let Some(old) = old {
                        format!("ATA #{label} {} → {v} {}", old.value, m.unit)
                    } else {
                        format!("ATA #{label} {v} {}", m.unit)
                    };
                    warning.signature = v.to_string();
                    warning.detail.push_str(&format!("，{detail}"));
                    out.notes.push(detail);
                }
            }
            _ => {}
        }
    }
    if r.state == State::Partial {
        out.interrupted = true
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(at: i64, v: i128, unit: &str) -> Sample {
        Sample {
            at,
            interrupted: false,
            metrics: Metrics::from([(
                "media_errors".into(),
                Metric {
                    value: v,
                    unit: unit.into(),
                },
            )]),
        }
    }
    fn evaluate(at: i64, v: i128, prev: &[Sample]) -> Report {
        analyze(
            at,
            &Reading {
                state: State::Read,
                metrics: sample(at, v, "count").metrics,
                ..Default::default()
            },
            prev,
        )
    }
    #[test]
    fn legacy_exit_warnings_survive_without_health_or_attribute_metrics() {
        for code in [8, 16, 24] {
            let mut r = crate::smart::parse("{}", "", code);
            let typed: Reading = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
            assert_eq!(analyze(0, &typed, &[]).warnings.len(), r.warnings.len());
            r.warning_causes.clear();
            r.metrics.clear();
            let legacy: Reading =
                serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
            let report = analyze(0, &legacy, &[]);
            assert!(!report.warnings.is_empty());
            for text in &r.warnings {
                assert!(
                    report
                        .warnings
                        .values()
                        .any(|warning| &warning.detail == text)
                );
            }
        }
    }

    #[test]
    fn two_intervals_with_real_durations() {
        let r = evaluate(
            25200,
            5,
            &[sample(21600, 3, "count"), sample(0, 0, "count")],
        );
        let text = &r.growth[0];
        for part in ["0.5 次/小时", "2 次/小时", "增长加快"] {
            assert!(text.contains(part), "{text}")
        }
        for prev in [
            sample(0, 3, "count"),
            sample(0, 4, "count"),
            sample(0, 0, "other"),
            sample(21601, 0, "count"),
        ] {
            assert!(
                !evaluate(25200, 5, &[sample(21600, 3, "count"), prev]).growth[0]
                    .contains("增长加快")
            );
        }
        assert!(
            !evaluate(
                43200,
                5,
                &[sample(21600, 3, "count"), sample(0, 0, "count")]
            )
            .growth[0]
                .contains("增长加快")
        );
    }
    #[test]
    fn a_recovered_counter_cannot_skip_a_changed_unit_or_reset() {
        let missing = || Sample {
            at: 20,
            metrics: Metrics::new(),
            interrupted: false,
        };
        let switched = evaluate(
            30,
            8,
            &[missing(), sample(10, 4, "sectors"), sample(0, 0, "count")],
        );
        assert!(switched.growth.is_empty() && switched.interrupted);
        assert!(switched.notes.join("").contains("单位变化"));
        let reset = evaluate(
            30,
            3,
            &[missing(), sample(10, 7, "count"), sample(0, 1, "count")],
        );
        assert!(reset.growth.is_empty() && reset.interrupted);
        assert!(reset.notes.join("").contains("计数器回落或重置"));
    }

    #[test]
    fn missing_unit_reset_and_clock_break_rates() {
        for prev in [
            sample(1, 12, "count"),
            sample(1, 0, "sectors"),
            sample(20, 0, "count"),
            Sample {
                at: 1,
                interrupted: false,
                metrics: Metrics::new(),
            },
        ] {
            let r = evaluate(10, 1, &[prev]);
            assert!(!r.notes.join("").contains("次/小时"));
        }
    }
    #[test]
    fn rates_compare_exactly_even_beyond_f64_integer_precision() {
        let n = 1i128 << 100;
        assert!(faster((n + 1, 3600), (n, 3600)));
        assert!(!faster((n, 10), (n * 2, 20)));
        assert!(!faster((n, 20), (n, 10)));
    }
    #[test]
    fn threshold_and_direction() {
        let mut m = Metrics::new();
        for (k, v, u) in [
            ("temperature", 70, "C"),
            ("temperature_limit", 70, "C"),
            ("available_spare", 5, "%"),
            ("spare_threshold", 10, "%"),
            ("percentage_used", 104, "%"),
            ("unsafe_shutdowns", 10, "count"),
        ] {
            m.insert(
                k.into(),
                Metric {
                    value: v,
                    unit: u.into(),
                },
            );
        }
        for k in ["temperature", "available_spare", "percentage_used"] {
            assert!(explain(k, None, &m).1)
        }
        assert!(!explain("unsafe_shutdowns", None, &m).1);
        m.remove("temperature_limit");
        assert!(!explain("temperature", None, &m).1);
    }
}
