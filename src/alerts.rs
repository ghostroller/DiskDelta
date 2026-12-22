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
    if existing.is_some_and(|(s, t)| s == signature && at >= t && at - t < cfg.remind_hours * 3600)
    {
        return Ok(false);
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
        new.push(warnings);
    }
    if !new.is_empty() {
        let text = new.join(" / ");
        let advice = if text.contains("链路")
            && report.warnings.is_empty()
            && report.growth.iter().all(|s| s.contains("链路"))
        {
            "检查线缆、供电与控制器"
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
        State::Standby | State::Missing => return Ok(()),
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
