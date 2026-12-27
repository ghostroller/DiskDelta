//! Transactional notification outbox. A read failure must never clear a warning.
use crate::{
    analysis::Report,
    collect::Capture,
    config::Config,
    model::{Identity, Reading, State, local},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

fn signature(r: &Reading, disk: Option<i64>, text: &str) -> Result<String> {
    if text.is_empty() || disk.is_some() {
        Ok(text.into())
    } else {
        Ok(serde_json::to_string(&(&r.identity, text))?)
    }
}

/// Split v7 cooldowns only when one notification snapshot proves the subject.
/// In particular, a path's current occupant cannot inherit an old access issue.
pub(crate) fn restore_cooldowns(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT i.subject,i.kind,i.signature,i.last_alert,min(s.id)
         FROM issues i JOIN notifications n ON n.at=i.last_alert
         JOIN snapshots s ON s.id=n.snapshot
         WHERE (i.kind='health' AND i.subject=coalesce('disk:'||s.disk,'path:'||s.path||':'||s.kind))
            OR (i.kind='access' AND s.disk IS NOT NULL AND i.subject='path:'||s.path||':'||s.kind)
         GROUP BY i.subject,i.kind HAVING min(s.id)=max(s.id)"
    )?;
    let prior = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (subject, kind, old, at, id) in prior {
        if kind == "access" {
            db.execute(
                "INSERT OR IGNORE INTO issues SELECT 'disk:'||disk,'access',?,? FROM snapshots WHERE id=?",
                params![old, at, id],
            )?;
            db.execute(
                "DELETE FROM issues WHERE subject=? AND kind='access'",
                [subject],
            )?;
            continue;
        }
        let (disk, stored, parsed) = db.query_row(
            "SELECT disk,reading,raw,stderr,exit FROM snapshots WHERE id=?",
            [id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, String>(1)?,
                    crate::smart::parse(
                        &row.get::<_, String>(2)?,
                        &row.get::<_, String>(3)?,
                        row.get(4)?,
                    ),
                ))
            },
        )?;
        let Ok(mut r) = serde_json::from_str::<Reading>(&stored) else {
            continue;
        };
        // Keep verified SCT thresholds and the actual state from the snapshot.
        r.warning_causes = parsed.warning_causes;
        r.warnings = parsed.warnings;
        for (key, warning) in crate::analysis::analyze(at, &r, &[]).warnings {
            db.execute(
                "INSERT OR IGNORE INTO issues VALUES(?,?,?,?)",
                params![
                    subject,
                    format!("health:{key}"),
                    signature(&r, disk, &warning.signature)?,
                    at
                ],
            )?;
        }
    }
    db.execute("DELETE FROM issues WHERE kind='health'", [])?;
    Ok(())
}

pub fn enqueue(
    db: &Connection,
    at: i64,
    disk: Option<i64>,
    snapshot: Option<i64>,
    body: &str,
) -> Result<()> {
    let labelled = disk.map(|id| format!("盘 {id}  {body}"));
    let body = labelled.as_deref().unwrap_or(body);
    db.execute(
        "INSERT INTO notifications(at,disk,snapshot,body) VALUES(?,?,?,?)",
        params![at, disk, snapshot, body],
    )?;
    Ok(())
}

pub fn changed(
    db: &Connection,
    subject: &str,
    kind: &str,
    signature: &str,
    at: i64,
    cfg: &Config,
) -> Result<bool> {
    let existing = db
        .query_row(
            "SELECT signature,last_alert FROM issues WHERE subject=? AND kind=?",
            params![subject, kind],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    if signature.is_empty() {
        if existing.is_some() {
            db.execute(
                "DELETE FROM issues WHERE subject=? AND kind=?",
                params![subject, kind],
            )?;
        }
        return Ok(false);
    }
    // A bridge can still report "now" while omitting its normalized value.
    // Keep the last numeric evidence so its return is not a new failure.
    let mut signature = signature;
    if let Some((old, _)) = &existing
        && kind.starts_with("health:ata_failure_")
        && old != signature
        && (signature == "active"
            || serde_json::from_str::<(Identity, String)>(old).is_ok_and(|(id, _)| {
                serde_json::to_string(&(id, "active")).is_ok_and(|s| s == signature)
            }))
    {
        signature = old;
    }
    if let Some((s, t)) = &existing
        && s == signature
    {
        if at < *t {
            // Re-anchor the cooldown after a clock correction. A backward
            // jump is not new evidence and must not silence reminders forever.
            db.execute(
                "UPDATE issues SET last_alert=? WHERE subject=? AND kind=?",
                params![at, subject, kind],
            )?;
            return Ok(false);
        }
        if at - t < cfg.remind_hours * 3600 {
            return Ok(false);
        }
    }
    db.execute(
        "INSERT INTO issues VALUES(?,?,?,?) ON CONFLICT(subject,kind) DO UPDATE SET
        signature=excluded.signature,last_alert=excluded.last_alert",
        params![subject, kind, signature, at],
    )?;
    Ok(true)
}

pub fn record(
    db: &Connection,
    cfg: &Config,
    c: &Capture,
    disk: Option<i64>,
    snapshot: i64,
    report: &Report,
) -> Result<()> {
    let r = &c.reading;
    let path = &c.device.path;
    let slot = format!("path:{path}:{}", c.device.kind);
    // Only a continuous occupancy can share path-scoped reminders. Keep
    // disk-scoped history and pending deliveries across removals.
    if !c.enumerated || disk.is_some() {
        db.execute("DELETE FROM issues WHERE subject=?", [&slot])?;
    }
    if !c.enumerated {
        return Ok(());
    }
    let subject = disk
        .map(|d| format!("disk:{d}"))
        .unwrap_or_else(|| slot.clone());
    let label = if disk.is_some() {
        r.identity.label()
    } else {
        path.clone()
    };
    let mut new = report.growth.clone();
    if r.state == State::Read {
        let prior = db
            .prepare("SELECT kind FROM issues WHERE subject=? AND kind GLOB 'health:*'")?
            .query_map([&subject], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for kind in prior {
            let key = &kind["health:".len()..];
            if !report.warnings.contains_key(key) && crate::analysis::resolved(key, r) {
                db.execute(
                    "DELETE FROM issues WHERE subject=? AND kind=?",
                    params![subject, kind],
                )?;
            }
        }
    }
    for (key, warning) in &report.warnings {
        if changed(
            db,
            &subject,
            &format!("health:{key}"),
            &signature(r, disk, &warning.signature)?,
            c.at,
            cfg,
        )? && !new.contains(&warning.detail)
        {
            new.push(warning.detail.clone());
        }
    }
    if let Some(transition) = &report.transition {
        if new.is_empty() {
            enqueue(
                db,
                c.at,
                disk,
                Some(snapshot),
                &format!("{label}  {}  {transition}", local(c.at)),
            )?;
        } else {
            new.push(transition.clone());
        }
    }
    if !new.is_empty() {
        let text = new.join(" / ");
        let advice = if text.contains("链路")
            && report.warnings.is_empty()
            && report.growth.iter().all(|s| s.contains("链路"))
        {
            "检查线缆、供电与控制器"
        } else if text.contains("温度") {
            "尽快备份重要数据，检查环境温度和散热"
        } else {
            "尽快备份重要数据并检查设备"
        };
        enqueue(
            db,
            c.at,
            disk,
            Some(snapshot),
            &format!("{label}  {}  {text}。{advice}", local(c.at)),
        )?;
    }
    let problem = match r.state {
        State::Standby => return Ok(()),
        State::Read if disk.is_some() => String::new(),
        State::Read => "身份缺失或冲突，待确认".into(),
        _ => format!(
            "{} {} {}",
            r.state.label(),
            r.detail,
            if disk.is_none() { "待确认" } else { "" }
        ),
    };
    if changed(
        db,
        &subject,
        "access",
        &signature(r, disk, &problem)?,
        c.at,
        cfg,
    )? {
        enqueue(
            db,
            c.at,
            disk,
            Some(snapshot),
            &format!(
                "{label}  {}  {problem}。请核对设备、访问权限及桥接支持",
                local(c.at)
            ),
        )?;
    }
    Ok(())
}

const BATCH: usize = 20;

#[cfg(any(windows, test))]
pub(crate) enum PopupDelivery {
    Deferred,
    Acknowledged,
}

/// Acknowledgement comes from the rendered window. The reader in that
/// process must be able to read the committed rows before we mark anything.
#[cfg(any(windows, test))]
pub(crate) fn flush_popup(
    db: &Connection,
    show: impl FnOnce(&[i64]) -> Result<PopupDelivery>,
) -> Result<()> {
    let ids = db
        .prepare("SELECT id FROM notifications WHERE delivered_at IS NULL ORDER BY id LIMIT ?")?
        .query_map([BATCH as i64], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if ids.is_empty() || matches!(show(&ids)?, PopupDelivery::Deferred) {
        return Ok(());
    }
    // A later enqueue must not be marked as delivered by this popup.
    let tx = db.unchecked_transaction()?;
    let at = chrono::Utc::now().timestamp();
    {
        let mut mark = tx.prepare(
            "UPDATE notifications SET delivered_at=? WHERE id=? AND delivered_at IS NULL",
        )?;
        for id in ids {
            mark.execute(params![at, id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

// Deliver only committed records. A failed attempt leaves this and later rows pending.
pub fn flush(db: &Connection, send: impl Fn(&str) -> Result<()>) -> Result<()> {
    for _ in 0..BATCH {
        let pending = db
            .query_row(
                "SELECT id,body FROM notifications WHERE delivered_at IS NULL ORDER BY id LIMIT 1",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((id, body)) = pending else { break };
        send(&body)?;
        db.execute(
            "UPDATE notifications SET delivered_at=? WHERE id=?",
            params![chrono::Utc::now().timestamp(), id],
        )?;
    }
    Ok(())
}

#[test]
fn one_window_acknowledges_only_the_requested_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("diskdelta.sqlite");
    let db = crate::db::open(&path)?;
    flush_popup(&db, |_| panic!("empty queue"))?;
    for id in 1..=22 {
        enqueue(&db, id, None, None, "test")?;
    }
    db.execute("UPDATE notifications SET delivered_at=10 WHERE id=2", [])?;
    flush_popup(&db, |ids| {
        assert_eq!(ids, (1..=21).filter(|i| *i != 2).collect::<Vec<_>>());
        let other = Connection::open(&path)?;
        other.busy_timeout(std::time::Duration::ZERO)?;
        // Even a second writer may commit while the popup is being drawn.
        enqueue(&other, 23, None, None, "later")?;
        Ok(PopupDelivery::Acknowledged)
    })?;
    flush_popup(&db, |ids| {
        assert_eq!(ids, &[22, 23]);
        Ok(PopupDelivery::Acknowledged)
    })?;
    flush_popup(&db, |_| panic!("already acknowledged"))?;
    Ok(())
}

#[test]
fn locked_or_unacknowledged_popup_preserves_the_whole_batch_until_unlock() -> Result<()> {
    let db = crate::db::open(std::path::Path::new(":memory:"))?;
    for text in ["first", "second", "third"] {
        enqueue(&db, 0, None, None, text)?;
    }
    flush_popup(&db, |ids| {
        assert_eq!(ids, &[1, 2, 3]);
        Ok(PopupDelivery::Deferred)
    })?;
    for failure in ["launch failed", "no acknowledgement", "session changed"] {
        let result = flush_popup(&db, |ids| {
            assert_eq!(ids, &[1, 2, 3]);
            anyhow::bail!(failure)
        });
        assert!(result.is_err());
    }
    flush_popup(&db, |ids| {
        assert_eq!(ids, &[1, 2, 3]);
        Ok(PopupDelivery::Acknowledged)
    })?;
    flush_popup(&db, |_| panic!("duplicate delivery on next unlock"))?;
    Ok(())
}

#[test]
fn session_failure_is_retried_and_delivery_is_recorded() {
    let db = crate::db::open(std::path::Path::new(":memory:")).unwrap();
    enqueue(&db, 0, None, None, "sample").unwrap();
    assert!(flush(&db, |_| anyhow::bail!("no session")).is_err());
    let sent = std::cell::Cell::new(0);
    for _ in 0..2 {
        flush(&db, |s| {
            assert_eq!(s, "sample");
            sent.set(sent.get() + 1);
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(sent.get(), 1);
}
