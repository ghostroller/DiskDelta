//! Per-disk cadence. Paths route checks only. A fresh reading must prove identity.
use crate::{
    analysis::Report,
    config::Config,
    model::{Device, Reading, State},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

pub fn due(db: &Connection, d: &Device, trigger: &str, now: i64) -> Result<bool> {
    if trigger == "manual" {
        return Ok(true);
    }
    let last = db
        .query_row(
            "SELECT coalesce(s.retry_at,d.due,0),n.at,r.trigger
         FROM slots s JOIN snapshots n ON n.id=s.last_snapshot JOIN runs r ON r.id=n.run
         LEFT JOIN disks d ON d.id=s.last_disk WHERE s.present AND s.path=? AND s.kind=?",
            params![d.path, d.kind],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((due, at, source)) = last else {
        return Ok(true);
    };
    if trigger == "boot" {
        return Ok(
            !(matches!(source.as_str(), "timer" | "boot") && (0..=150).contains(&(now - at)))
        );
    }
    Ok(now >= due || now < at - 150)
}

pub fn update(
    db: &Connection,
    cfg: &Config,
    disk: i64,
    at: i64,
    r: &Reading,
    report: &mut Report,
) -> Result<Option<String>> {
    let (was, mut stable, fields, mut watch_io): (bool, u32, String, bool) = db.query_row(
        "SELECT watch,stable,watch_fields,watch_io FROM disks WHERE id=?",
        [disk],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let mut required: BTreeMap<String, String> = serde_json::from_str(&fields)?;
    let mut watch = was;
    if report.repeated_io || report.media_growth || !report.warnings.is_empty() {
        watch = true;
        watch_io |= report.repeated_io;
        stable = 0;
        for (key, m) in &r.metrics {
            if matches!(
                key.as_str(),
                "critical_warning"
                    | "health_passed"
                    | "pending"
                    | "offline_uncorrectable"
                    | "media_errors"
                    | "reallocated"
                    | "percentage_used"
                    | "available_spare"
                    | "spare_threshold"
                    | "temperature"
                    | "temperature_limit"
            ) {
                required.insert(key.clone(), m.unit.clone());
            }
        }
    } else if watch && (report.new_io || !report.growth.is_empty()) {
        stable = 0;
    } else if watch && watch_io && report.log_gap {
        report
            .notes
            .push("日志覆盖不完整，本次不计入 I/O 观察期稳定次数".into());
    } else if watch && r.state == State::Read {
        if !required
            .iter()
            .all(|(k, u)| r.metrics.get(k).is_some_and(|m| m.unit == *u))
        {
            report.interrupted = true;
            report.notes.push("观察所需字段不完整，未确认解除".into());
        }
        if report.interrupted {
            stable = 0;
        } else {
            stable += 1;
            if stable >= cfg.stable_checks {
                watch = false;
                watch_io = false;
                stable = 0;
                required.clear();
            }
        }
    }
    let minutes = if !r.valid() {
        cfg.retry_minutes
    } else if watch {
        cfg.watch_minutes
    } else {
        cfg.normal_minutes
    };
    db.execute(
        "UPDATE disks SET due=?,watch=?,stable=?,watch_fields=?,watch_io=? WHERE id=?",
        params![
            at + minutes * 60,
            watch,
            stable,
            serde_json::to_string(&required)?,
            watch_io,
            disk
        ],
    )?;
    let transition = if was == watch {
        None
    } else if watch {
        Some(format!("进入观察期，每 {} 分钟复查", cfg.watch_minutes))
    } else {
        Some(format!(
            "连续 {} 次有效检查无新增异常且无持续警告，恢复每 {} 分钟检查，保留历史并继续关注",
            cfg.stable_checks, cfg.normal_minutes
        ))
    };
    Ok(transition)
}

// A persistent calendar timer can fire immediately after power-on. Leave
// the initial two minutes to the separate delayed boot job.
pub fn boot_delay_active(now: i64) -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::process::checked(
            std::process::Command::new("/usr/sbin/sysctl").args(["-n", "kern.boottime"]),
        )
        .ok()
        .is_some_and(|value| mac_starting(&value, now))
    }
    #[cfg(target_os = "linux")]
    {
        let _ = now;
        std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .is_some_and(|n| n < 120.0)
    }
    #[cfg(windows)]
    {
        let _ = now;
        // SAFETY: GetTickCount64 takes no pointers and has no preconditions.
        unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() < 120_000 }
    }
}

#[cfg(any(target_os = "macos", test))]
fn mac_starting(output: &str, now: i64) -> bool {
    output
        .split_once("sec = ")
        .and_then(|(_, tail)| tail.split(',').next()?.parse::<i64>().ok())
        .is_some_and(|t| (0..120).contains(&(now - t)))
}

#[test]
fn timer_defers_first_two_minutes_after_boot() {
    let value = "{ sec = 150, usec = 207153 } Sat Oct 24 03:30:21 2026";
    assert!(mac_starting(value, 269));
    assert!(!mac_starting(value, 270));
    assert!(!mac_starting("unknown", 150));
}
