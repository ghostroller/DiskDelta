//! Per-disk cadence. Paths route checks only. A fresh reading must prove identity.
use crate::{
    analysis::Report,
    config::Config,
    model::{Device, Reading, State},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

// Through v5, named faults were preserved only in raw data and reasons.
// Through v6, an exit-bit-only fault did not require evidence of clearance.
// Restore open observations without rewriting history or reopening closed ones.
pub(crate) fn restore_ata_watch(db: &Connection) -> Result<()> {
    let mut disks = db.prepare("SELECT id,watch_fields FROM disks WHERE watch=1")?;
    let mut faults = db.prepare(
        "SELECT raw,exit FROM snapshots WHERE disk=?1
         AND (reason LIKE '%ATA #%' OR reason LIKE '%ATA 预故障属性%'
              OR (exit BETWEEN 0 AND 255 AND (exit & 16) != 0))
         AND id > coalesce((SELECT max(id) FROM snapshots WHERE disk=?1
                           AND reason LIKE '%恢复每 %分钟检查%'),0)",
    )?;
    let mut rows = disks.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let mut required: BTreeMap<String, String> =
            serde_json::from_str(&row.get::<_, String>(1)?)?;
        let before = required.len();
        let mut snapshots = faults.query([id])?;
        while let Some(record) = snapshots.next()? {
            let reading = crate::smart::parse(&record.get::<_, String>(0)?, "", record.get(1)?);
            for (key, m) in reading.metrics {
                if key.starts_with("ata_failure_") && m.value == 1 {
                    required.insert(key, m.unit);
                }
            }
        }
        if required.len() > before {
            db.execute(
                "UPDATE disks SET watch_fields=?,stable=0,watch_smart=1 WHERE id=?",
                params![serde_json::to_string(&required)?, id],
            )?;
        }
    }
    Ok(())
}

// Timers follow calendar minutes. Manual and boot jobs keep their start time.
pub(crate) fn tick(at: i64, trigger: &str) -> i64 {
    if trigger == "timer" {
        at - at.rem_euclid(60)
    } else {
        at
    }
}

// Log-only runs may change a disk's cadence while its slot awaits a retry.
// The retry takes precedence until a new read updates the slot.
pub(crate) fn effective_due(due: i64, retry_at: Option<i64>) -> i64 {
    retry_at.unwrap_or(due)
}

/// Extra wake-ups for custom frequencies must not turn into a full device
/// enumeration, a new log run and a notification retry every minute. Keep the
/// usual local half-hour discovery and log sweep, even after a missed wake-up.
pub fn timer_needs_work<T: chrono::TimeZone>(
    db: &Connection,
    now: chrono::DateTime<T>,
) -> Result<bool> {
    use chrono::Timelike;
    let boundary = now.timestamp() - i64::from(now.minute() % 30) * 60 - i64::from(now.second());
    let now = now.timestamp();
    let last = db
        .query_row(
            "SELECT at,problem<>'' FROM runs ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?;
    let Some((at, incomplete)) = last else {
        return Ok(true);
    };
    if at < boundary || at > now + 150 {
        return Ok(true);
    }
    // An incomplete scan can leave an overdue slot untouched. Retry such
    // stale paths at the next regular sweep, without blocking other disks.
    Ok(db.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM slots s LEFT JOIN disks d ON d.id=s.last_disk
            WHERE s.present AND coalesce(s.retry_at,d.due,0) <= ?1
              AND (NOT ?2 OR coalesce(s.retry_at,d.due,0) > ?3)
        )",
        params![now, incomplete, at],
        |r| r.get(0),
    )?)
}

#[test]
fn short_wakeups_only_scan_due_disks_or_crossed_half_hours() -> Result<()> {
    let db = crate::db::open(std::path::Path::new(":memory:"))?;
    let needed =
        |second| timer_needs_work(&db, chrono::DateTime::from_timestamp(second, 0).unwrap());
    assert!(needed(1)?);
    db.execute_batch(
        "INSERT INTO runs(at,trigger,scan,problem) VALUES(100,'manual','','');
        INSERT INTO disks(identity,due) VALUES('{}',420);
        INSERT INTO slots(path,kind,present,last_disk) VALUES('/test','',1,1);",
    )?;
    assert!(!needed(360)?);
    assert!(needed(420)?);
    db.execute("UPDATE slots SET retry_at=1200", [])?;
    assert!(!needed(420)?);
    assert!(needed(1200)?);
    db.execute("UPDATE runs SET problem='missed', at=1200", [])?;
    assert!(!needed(1260)?);
    assert!(needed(600)?); // clock rollback
    db.execute("UPDATE slots SET last_disk=NULL,retry_at=1320", [])?;
    assert!(needed(1320)?);
    db.execute("UPDATE slots SET present=0", [])?;
    assert!(!needed(1320)?);
    assert!(needed(1860)?); // the 00:30 wake-up was missed
    Ok(())
}

#[derive(Copy, Clone, Default)]
pub struct BootRequest {
    pub requested_at: Option<i64>,
    /// Last run when a manual check committed during an actual lock wait.
    pub manual_run: Option<i64>,
}

impl From<Option<i64>> for BootRequest {
    fn from(requested_at: Option<i64>) -> Self {
        Self {
            requested_at,
            manual_run: None,
        }
    }
}

impl From<i64> for BootRequest {
    fn from(at: i64) -> Self {
        Self::from(Some(at))
    }
}

pub fn due(
    db: &Connection,
    d: &Device,
    trigger: &str,
    now: i64,
    request: impl Into<BootRequest>,
    boot: Option<i64>,
) -> Result<bool> {
    if trigger == "manual" {
        return Ok(true);
    }
    let last = db
        .query_row(
            "SELECT coalesce(d.due,0),s.retry_at,n.at,r.trigger,r.id
         FROM slots s JOIN snapshots n ON n.id=s.last_snapshot JOIN runs r ON r.id=n.run
         LEFT JOIN disks d ON d.id=s.last_disk WHERE s.present AND s.path=? AND s.kind=?",
            params![d.path, d.kind],
            |r| {
                Ok((
                    effective_due(r.get(0)?, r.get(1)?),
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((due, at, source, run)) = last else {
        return Ok(true);
    };
    if trigger == "boot" {
        return Ok(!recent_in_this_boot(
            &source,
            at,
            now,
            request.into(),
            boot,
            run,
        ));
    }
    Ok(now >= due || now < at - 150)
}

/// Extend the existing requirements, including any from older rule versions.
/// Normal readings taken alongside an incident are not clearance conditions.
fn require_evidence(required: &mut BTreeMap<String, String>, r: &Reading, report: &Report) {
    for cause in report.warnings.keys().chain(&report.media_counters) {
        let (field, limit) = crate::analysis::evidence(cause, &r.metrics);
        for key in std::iter::once(field).chain(limit) {
            if let Some(m) = r.metrics.get(key) {
                required.entry(key.into()).or_insert_with(|| m.unit.clone());
            } else if key == "health_passed" {
                // Exit mask 8 can be the only evidence of vendor failure.
                required.entry(key.into()).or_insert_with(|| "bool".into());
            }
        }
    }
}

pub fn update(
    db: &Connection,
    cfg: &Config,
    disk: i64,
    at: i64,
    r: &Reading,
    report: &mut Report,
) -> Result<Option<String>> {
    let (was, mut stable, fields, mut watch_io, had_smart): (bool, u32, String, bool, bool) = db
        .query_row(
            "SELECT watch,stable,watch_fields,watch_io,watch_smart FROM disks WHERE id=?",
            [disk],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    let mut required: BTreeMap<String, String> = serde_json::from_str(&fields)?;
    let mut watch = was;
    let smart_fault = report.media_growth || !report.warnings.is_empty();
    let incomplete_log = watch_io && report.log_gap;
    if incomplete_log {
        report
            .notes
            .push("日志覆盖不完整，本次不计入 I/O 观察期稳定次数".into());
    }
    if report.repeated_io || smart_fault {
        watch = true;
        watch_io |= report.repeated_io;
        stable = 0;
        require_evidence(&mut required, r, report);
    } else if watch && (report.new_io || !report.growth.is_empty()) {
        stable = 0;
    } else if watch && r.valid() {
        // Unknown legacy causes keep their previous conservative check.
        // A purely I/O-triggered watch legitimately has no SMART requirements.
        if required.is_empty() && (had_smart || !watch_io) && report.comparison_gap {
            report.interrupted = true;
            report
                .notes
                .push("旧观察未记录复核字段，缺失或单位变化时不计稳定".into());
        }
        for (key, unit) in &required {
            if r.metrics.get(key).is_some_and(|m| {
                m.unit == *unit && (!key.starts_with("ata_failure_") || m.value == 0)
            }) {
                continue;
            }
            report.interrupted = true;
            report
                .notes
                .push(format!("观察所需字段不完整，未确认解除 {key}"));
        }
        if report.interrupted {
            stable = 0;
        } else if r.state == State::Read && !incomplete_log {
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
        "UPDATE disks SET due=?1,watch=?2,stable=?3,watch_fields=?4,watch_io=?5,
         watch_smart=(watch_smart OR ?6) AND ?2 WHERE id=?7",
        params![
            at + minutes * 60,
            watch,
            stable,
            serde_json::to_string(&required)?,
            watch_io,
            smart_fault,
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

// Include checks completed while this job waited, but never a previous boot
// or a future timestamp after a clock rollback.
fn recent_in_this_boot(
    source: &str,
    at: i64,
    now: i64,
    request: BootRequest,
    boot: Option<i64>,
    run: i64,
) -> bool {
    let requested_at = request.requested_at.unwrap_or(now);
    if at > now || requested_at > now || boot.is_some_and(|start| at < start) {
        return false;
    }
    match source {
        "timer" | "boot" => at >= requested_at.saturating_sub(150),
        "manual" => request.manual_run == Some(run),
        _ => false,
    }
}

pub fn boot_time(now: i64) -> Option<i64> {
    #[cfg(target_os = "macos")]
    {
        crate::process::checked(
            std::process::Command::new("/usr/sbin/sysctl").args(["-n", "kern.boottime"]),
        )
        .ok()
        .and_then(|value| mac_boot_time(&value))
        .filter(|&t| t <= now)
    }
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/uptime").ok()?;
        let seconds = text
            .split_whitespace()
            .next()?
            .split('.')
            .next()?
            .parse::<i64>()
            .ok()?;
        Some(now - seconds)
    }
    #[cfg(windows)]
    {
        // SAFETY: GetTickCount64 takes no pointers and has no preconditions.
        let millis = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        Some(now - (millis / 1000) as i64)
    }
}

#[cfg(any(target_os = "macos", test))]
fn mac_boot_time(output: &str) -> Option<i64> {
    output
        .split_once("sec = ")?
        .1
        .split(',')
        .next()?
        .parse()
        .ok()
}

pub fn boot_delay_active(now: i64, boot: Option<i64>) -> bool {
    boot.is_some_and(|start| (0..120).contains(&(now - start)))
}

#[test]
fn timer_defers_first_two_minutes_after_boot() {
    let boot = mac_boot_time("{ sec = 150, usec = 207153 } Sat Oct 24 03:30:21 2026");
    assert!(boot_delay_active(269, boot));
    assert!(!boot_delay_active(270, boot));
    assert!(!boot_delay_active(150, mac_boot_time("unknown")));
}

#[test]
fn quick_restart_does_not_suppress_the_independent_boot_check() {
    let recent = |source, at| recent_in_this_boot(source, at, 270, 270.into(), Some(150), 1);
    assert!(!recent("timer", 149));
    assert!(recent("timer", 269));
    assert!(!recent("manual", 269));
    assert!(recent_in_this_boot("boot", 269, 270, 270.into(), None, 1));
}

#[test]
fn boot_window_includes_lock_wait_but_excludes_unrelated_samples() {
    let recent = |at, boot| recent_in_this_boot("timer", at, 501, 321.into(), boot, 1);
    assert!(!recent(170, Some(0)));
    assert!(recent(171, Some(0)));
    assert!(!recent(200, Some(201)));
    assert!(recent(201, Some(201)));
    assert!(recent(400, Some(201)));
    assert!(recent(501, Some(201)));
    assert!(!recent(502, Some(201)));
    assert!(!recent_in_this_boot(
        "timer",
        300,
        300,
        321.into(),
        Some(201),
        1
    ));
}

#[test]
fn queued_manual_requires_a_new_commit_and_the_same_boot() {
    let request = BootRequest {
        requested_at: Some(120),
        manual_run: Some(5),
    };
    let recent = |at, run| recent_in_this_boot("manual", at, 300, request, Some(100), run);
    assert!(recent(119, 5));
    assert!(!recent(119, 4));
    assert!(!recent(99, 5));
    assert!(!recent(301, 5));
}
