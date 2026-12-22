use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};

pub struct Observation {
    pub hint: String,
    pub disk: Option<i64>,
    pub at: i64,
}

// Restore the original run's schedule even when a slow disk completed later.
pub(super) fn normal_due(db: &Connection, id: i64, minutes: i64) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT r.at,r.trigger FROM snapshots s JOIN runs r ON r.id=s.run
         WHERE s.disk=? ORDER BY s.id DESC LIMIT 1",
            [id],
            |row| Ok(crate::cadence::tick(row.get(0)?, &row.get::<_, String>(1)?) + minutes * 60),
        )
        .optional()?)
}

// v5 collected watch_fields even for pure I/O observations. v6 interpreted
// those fields as a SMART fault. Recover the cause from the open episode only.
pub(crate) fn restore_watch(db: &Connection, path: &std::path::Path) -> Result<()> {
    let mut old = db.prepare(
        "SELECT id,watch_io,coalesce((SELECT max(run) FROM snapshots WHERE disk=d.id
           AND reason LIKE '%恢复每 %分钟检查%'),0) AS closed
         FROM disks d WHERE watch AND watch_smart AND io_since_run IS NULL
           AND watch_fields NOT LIKE '%ata_failure_%' AND (watch_io OR EXISTS
             (SELECT 1 FROM events WHERE original_disk=d.id AND corrected_run>closed))",
    )?;
    let disks = old
        .query_map([], |r| Ok((r.get(0)?, r.get::<_, bool>(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let normal = std::cell::LazyCell::new(|| {
        path.parent()
            .and_then(|dir| crate::config::Config::read(dir).ok())
            .unwrap_or_default()
            .normal_minutes
    });
    for (id, io, closed) in disks {
        if smart_evidence(db, id, closed)? {
            continue;
        }
        db.execute(
            "UPDATE disks SET watch_smart=0,watch=?2,
            stable=CASE WHEN ?2 THEN stable ELSE 0 END,
            due=CASE WHEN ?2 THEN due ELSE coalesce(?3,due) END,
            watch_fields=CASE WHEN ?2 THEN watch_fields ELSE '{}' END WHERE id=?1",
            params![id, io, normal_due(db, id, *normal)?],
        )?;
    }
    db.execute(
        "UPDATE disks SET io_since_run=(SELECT min(id) FROM runs WHERE id>
        coalesce((SELECT max(run) FROM snapshots WHERE disk=disks.id
          AND reason LIKE '%恢复每 %分钟检查%'),0)) WHERE watch_io AND io_since_run IS NULL",
        [],
    )?;
    Ok(())
}

fn smart_evidence(db: &Connection, disk: i64, closed: i64) -> Result<bool> {
    use crate::{analysis, model::Reading};
    let mut samples =
        db.prepare("SELECT run,at,reading FROM snapshots WHERE disk=? AND run>=? ORDER BY id")?;
    let mut rows = samples.query(params![disk, closed])?;
    let mut prior = None;
    let mut seen = false;
    while let Some(row) = rows.next()? {
        let at = row.get(1)?;
        let Ok(reading) = serde_json::from_str::<Reading>(&row.get::<_, String>(2)?) else {
            return Ok(true); // incomplete legacy evidence cannot safely clear a watch
        };
        if row.get::<_, i64>(0)? > closed {
            seen = true;
            let evidence = analysis::analyze(at, &reading, prior.as_slice());
            if evidence.media_growth || !evidence.warnings.is_empty() {
                return Ok(true);
            }
        }
        if reading.valid() {
            prior = Some(analysis::Sample {
                at,
                metrics: reading.metrics,
                interrupted: false,
            });
        }
    }
    Ok(!seen)
}

pub(super) fn clock_rollback(db: &Connection, run: i64, now: i64) -> Result<bool> {
    let previous: Option<i64> = db
        .query_row(
            "SELECT coalesce(log_at,at) FROM runs WHERE id<? ORDER BY id DESC LIMIT 1",
            [run],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(last) = previous.filter(|&last| last > now) {
        db.execute("INSERT INTO clock_gaps VALUES(?,?)", [now, last])?;
        db.execute("UPDATE slots SET verified_since=NULL WHERE present", [])?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn in_rollback(db: &Connection, at: i64) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM clock_gaps WHERE ? BETWEEN first_at AND last_at")?
        .exists([at])?)
}

// A clock rollback can put a shorter, later interval inside an older one.
// Both ends must cover the event even when the event predates the overlap.
pub(super) fn compatible(
    db: &Connection,
    hint: &str,
    at: i64,
    disk: i64,
    observations: &[Observation],
) -> Result<bool> {
    let (rollback, owner): (bool, Option<i64>) = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM clock_gaps WHERE ?2 BETWEEN first_at AND last_at),
          (SELECT disk FROM event_intervals
           WHERE hint=?1 AND path_from<?2 AND path_to>=?2 ORDER BY path_to LIMIT 1)",
        params![hint, at],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if rollback {
        return Ok(false);
    }
    if let Some(owner) = owner {
        return Ok(owner == disk);
    }
    // A new observation supersedes a stale slot. On an idle tick the slot
    // can rule out an immediate assignment, but cannot prove one by itself.
    let mut current = observations
        .iter()
        .filter(|p| p.hint == hint)
        .filter_map(|p| p.disk);
    if let Some(first) = current.next() {
        return Ok(first == disk && current.next().is_none());
    }
    Ok(!db
        .prepare("SELECT 1 FROM slots WHERE present AND event_path=? AND last_disk<>?")?
        .exists(params![hint, disk])?)
}

pub(super) fn resolve(
    db: &Connection,
    run: i64,
    observations: &[Observation],
    mut lookup: impl FnMut(&str) -> Result<Option<i64>>,
    fresh: &mut BTreeMap<i64, BTreeSet<i64>>,
) -> Result<()> {
    let mut intervals = BTreeMap::new();
    // A newly closed interval may cover an earlier, inconclusive serial.
    // Seek only the pending events for this path and time range.
    let mut pending = db.prepare(
        "SELECT serial FROM events WHERE disk IS NULL AND hint=? AND at>? AND at<=?
          AND serial IS NOT NULL AND corrected_run IS NULL AND kind IN ('Io','Timeout')",
    )?;
    for observation in observations {
        let hint = &observation.hint;
        let unique = observations.iter().filter(|o| &o.hint == hint).count() == 1;
        let Some(disk) = observation.disk.filter(|_| unique) else {
            // An explicit mismatch from cached OS metadata also breaks the span,
            // even if this disk was not due for SMART on this tick.
            db.execute(
                "UPDATE slots SET verified_since=NULL WHERE present AND event_path=?",
                [hint],
            )?;
            continue;
        };
        let from: Option<i64> = db.query_row(
            "SELECT CASE WHEN count(*)=1 AND max(last_disk)=? THEN max(verified_since) END
             FROM slots WHERE present AND event_path=?",
            params![disk, hint],
            |row| row.get(0),
        )?;
        let to = observation.at;
        db.execute(
            "UPDATE slots SET verified_since=? WHERE present AND event_path=? AND last_disk=?",
            params![to, hint, disk],
        )?;
        if let Some(from) = from.filter(|&from| from < to) {
            let added = db.execute(
                "INSERT OR IGNORE INTO event_intervals VALUES(?,?,?,?)",
                params![hint, from, to, disk],
            )?;
            if added > 0 {
                let mut serial = None;
                let mut candidates = pending.query(params![hint, from, to])?;
                while let Some(row) = candidates.next()? {
                    let candidate: String = row.get(0)?;
                    if lookup(&candidate)? == Some(disk) {
                        serial = Some(candidate);
                        break;
                    }
                }
                intervals.insert((hint.clone(), to), serial);
            }
        }
    }

    // Use (from, to] so an event on a shared boundary is considered in
    // exactly one interval, regardless of when the log page arrived.
    let mut pages = db.prepare(
        "SELECT DISTINCT hint,(SELECT min(path_to) FROM event_intervals
            WHERE hint=e.hint AND path_from<e.at AND path_to>=e.at)
         FROM events e WHERE e.run=? AND hint IS NOT NULL AND disk IS NULL
              AND serial IS NULL AND kind IN ('Io','Timeout')",
    )?;
    let mut rows = pages.query([run])?;
    while let Some(row) = rows.next()? {
        if let Some(to) = row.get::<_, Option<i64>>(1)? {
            intervals.entry((row.get(0)?, to)).or_default();
        }
    }
    let mut resolve = db.prepare(
        "UPDATE events SET disk=i.disk,assigned_run=?1,path_from=i.path_from,path_to=i.path_to
         FROM event_intervals i WHERE i.hint=?2 AND i.path_to=?3
           AND events.hint=i.hint AND events.disk IS NULL
           AND events.corrected_run IS NULL AND events.kind IN ('Io','Timeout')
           AND events.at>i.path_from AND events.at<=i.path_to
           AND NOT EXISTS (SELECT 1 FROM clock_gaps WHERE events.at BETWEEN first_at AND last_at)
           AND (events.serial=?4 OR (events.serial IS NULL AND NOT EXISTS (
             SELECT 1 FROM events d WHERE d.hint=i.hint AND d.kind='Disconnect'
             AND d.at BETWEEN i.path_from AND i.path_to
             AND NOT EXISTS (SELECT 1 FROM clock_gaps WHERE d.at BETWEEN first_at AND last_at))))
         RETURNING disk,at",
    )?;
    for ((hint, to), serial) in intervals {
        let mut times = resolve.query(params![run, hint, to, serial])?;
        while let Some(row) = times.next()? {
            fresh.entry(row.get(0)?).or_default().insert(row.get(1)?);
        }
    }
    Ok(())
}
