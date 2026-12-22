//! Pure comparisons. The caller supplies prior valid samples, newest first.
use crate::model::{Metric, Metrics, Reading, State};

pub const RULE_VERSION: &str = "v3";

pub struct Sample {
    pub at: i64,
    pub metrics: Metrics,
}

#[derive(Default, Debug)]
pub struct Report {
    pub notes: Vec<String>,
    /// Current evidence for reminder deduplication. No historical delta here.
    pub warnings: Vec<String>,
    /// User-visible evidence, including any comparable previous readings.
    pub warning_details: Vec<String>,
    pub growth: Vec<String>,
    pub interrupted: bool,
    pub media_growth: bool,
    pub repeated_io: bool,
    pub new_io: bool,
    pub log_gap: bool,
    pub transition: Option<String>,
}

fn cumulative(key: &str) -> bool {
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
        warnings: r.warnings.clone(),
        warning_details: r.warnings.clone(),
        ..Default::default()
    };
    if !r.valid() {
        return out;
    }
    let prior = previous.first();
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
                out.interrupted = true;
            }
        }
    }
    for (key, m) in &r.metrics {
        let old = prior
            .filter(|_| time_ok)
            .and_then(|s| s.metrics.get(key))
            .filter(|v| v.unit == m.unit);
        let (why, bad) = explain(key, old, &r.metrics);
        let v = m.value;
        let mut detail = format!("{key} {v} {} {why}", m.unit);
        if let Some(old) = old
            && (old.value != v || bad)
        {
            detail = format!("{key} {} → {v} {} {why}", old.value, m.unit);
        }
        match key.as_str() {
            k if cumulative(k) => {
                if old.is_some_and(|o| o.value > v) {
                    out.interrupted = true;
                }
                if let Some(p) = prior.filter(|_| time_ok)
                    && let Some(current) = interval(p, at, m, key)
                    && current.0 > 0
                {
                    let before = previous
                        .get(1)
                        .and_then(|first| interval(first, p.at, &p.metrics[key], key));
                    if let Some(first) = before.filter(|x| x.0 > 0) {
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
                    out.media_growth |= !link(key);
                    out.growth.push(detail.clone());
                }
                if v > 0 || bad {
                    out.notes.push(detail);
                }
            }
            "pending"
            | "offline_uncorrectable"
            | "temperature"
            | "percentage_used"
            | "available_spare" => {
                if bad {
                    out.warning_details.push(detail.clone());
                    if matches!(key.as_str(), "pending" | "offline_uncorrectable")
                        && old.is_some_and(|o| o.value < v)
                    {
                        out.media_growth |= !link(key);
                        out.growth.push(detail.clone());
                    }
                    // Keep the persistent signature independent of its first delta.
                    out.warnings.push(format!(
                        "{key} {v} {} {}",
                        m.unit,
                        explain(key, None, &r.metrics).0
                    ));
                }
                if bad || old.is_some_and(|o| o.value != v) {
                    out.notes.push(detail);
                }
            }
            "health_passed" | "critical_warning" => {
                if bad {
                    out.warning_details.push(detail.clone());
                }
                out.notes.push(detail);
            }
            k if k.starts_with("ata_normalized_") => {
                let suffix = &k["ata_normalized_".len()..];
                if r.metrics
                    .get(&format!("ata_failure_{suffix}"))
                    .is_some_and(|v| v.value == 1)
                {
                    let label = suffix.replacen('_', " ", 1);
                    let detail = if let Some(old) = old {
                        format!("ATA #{label} {} → {v} {}", old.value, m.unit)
                    } else {
                        format!("ATA #{label} {v} {}", m.unit)
                    };
                    out.warnings.push(format!("{key} {v} {}", m.unit));
                    out.warning_details.push(detail.clone());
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
    fn missing_unit_reset_and_clock_break_rates() {
        for prev in [
            sample(1, 12, "count"),
            sample(1, 0, "sectors"),
            sample(20, 0, "count"),
            Sample {
                at: 1,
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
