//! Transactional notification outbox. A read failure must never clear a warning.
use crate::{
    analysis::Report,
    collect::Capture,
    config::Config,
    model::{State, local},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

pub fn enqueue(
    db: &Connection,
    at: i64,
    disk: Option<i64>,
    snapshot: Option<i64>,
    body: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO notifications(at,disk,snapshot,body) VALUES(?,?,?,?)",
        params![at, disk, snapshot, body],
    )?;
    eprintln!("{body}");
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
    if let Some((s, t)) = existing
        && s == signature
    {
        if at < t {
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
    if !c.enumerated {
        db.execute("DELETE FROM issues WHERE subject=?", [&slot])?;
        return Ok(());
    }
    if disk.is_some() {
        db.execute(
            "DELETE FROM issues WHERE subject=? AND kind='health'",
            [&slot],
        )?;
    } else if let Some(previous) = db
        .query_row(
            "SELECT n.reading FROM slots s JOIN snapshots n ON n.id=s.last_snapshot
         WHERE s.path=? AND s.kind=? AND EXISTS(SELECT 1 FROM issues WHERE subject=?)",
            params![path, c.device.kind, slot],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        let last: crate::model::Reading = serde_json::from_str(&previous)?;
        if last.state == State::Missing || last.identity.merge(&r.identity).is_none() {
            db.execute("DELETE FROM issues WHERE subject=?", [&slot])?;
        }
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
    let warnings = report.warnings.join("，");
    if (!warnings.is_empty() || (r.state == State::Read && !report.interrupted))
        && changed(db, &subject, "health", &warnings, c.at, cfg)?
    {
        for detail in &report.warning_details {
            if !new.contains(detail) {
                new.push(detail.clone());
            }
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
    if changed(db, &slot, "access", &problem, c.at, cfg)? {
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

// Deliver only committed records. A failed attempt leaves this and later rows pending.
pub fn flush(db: &Connection, send: impl Fn(&str) -> Result<()>) -> Result<()> {
    for _ in 0..20 {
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
