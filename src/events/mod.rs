mod linux;
mod macos;
mod windows;

use crate::{
    alerts,
    collect::{Capture, Replay},
    config::Config,
    db,
    model::local,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Io,
    Timeout,
    Reset,
    Disconnect,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Event {
    key: String,
    at: i64,
    source: String,
    kind: Kind,
    hint: Option<String>,
    serial: Option<String>,
    summary: String,
}

#[derive(Clone, Default, Debug, Deserialize)]
#[serde(default)]
pub struct Batch {
    events: Vec<Event>,
    cursor: String,
    gaps: Vec<String>,
}

pub fn read(db: &Connection, now: i64, replay: Option<&Replay>) -> Result<Batch> {
    if let Some(f) = replay {
        return Ok(f.logs.clone());
    }
    let cursor: Option<String> = db
        .query_row(
            "SELECT token FROM log_cursor WHERE source=?",
            [std::env::consts::OS],
            |r| r.get(0),
        )
        .optional()?;
    let result = match std::env::consts::OS {
        "windows" => windows::read(cursor.as_deref(), now),
        "macos" => macos::read(cursor.as_deref(), now),
        _ => linux::read(cursor.as_deref(), now),
    };
    Ok(result.unwrap_or_else(|e| Batch {
        gaps: vec![format!("系统日志读取失败，保留上次游标。{e:#}")],
        ..Default::default()
    }))
}

pub fn path(c: &Capture) -> String {
    if let Some(p) = &c.event_path {
        return p.clone();
    }
    let p = &c.device.path;
    if cfg!(windows)
        && let Some(s) = p.strip_prefix("/dev/sd")
        && s.len() == 1
        && s.as_bytes()[0].is_ascii_lowercase()
    {
        return format!("/dev/pd{}", s.as_bytes()[0] - b'a');
    }
    p.clone()
}

// Store the log before attempting attribution. Errors without corroborating
// identity remain visible at host level, even if their message mentions a disk.
pub fn ingest(
    db: &Connection,
    run: i64,
    now: i64,
    mut batch: Batch,
    confirmed: &[(String, i64)],
) -> Result<BTreeMap<i64, String>> {
    let disks = db::disks(db)?;
    let mut affected = HashSet::new();
    for event in batch.events {
        if event.key.is_empty() || event.source.is_empty() || event.at < 0 || event.at > now + 60 {
            batch.gaps.push("缺少事件标识、来源或有效时间".into());
            continue;
        }
        let disk = event.serial.as_ref().and_then(|s| {
            let mut hits = disks
                .iter()
                .filter(|d| d.identity.serial.as_ref() == Some(s));
            let id = hits.next()?.id;
            let conflict = event
                .hint
                .as_ref()
                .is_some_and(|hint| confirmed.iter().any(|(p, d)| p == hint && *d != id));
            (hits.next().is_none() && !conflict && event.kind != Kind::Reset).then_some(id)
        });
        let added=db.execute("INSERT INTO events(source,event_key,at,kind,hint,serial,summary,disk,run) VALUES(?,?,?,?,?,?,?,?,?)
            ON CONFLICT(source,event_key) DO NOTHING",
            params![event.source,event.key,event.at,format!("{:?}",event.kind),event.hint,event.serial,
             event.summary.replace(char::is_control," ").chars().take(240).collect::<String>(),disk,run])?;
        if added > 0
            && matches!(event.kind, Kind::Io | Kind::Timeout)
            && let Some(id) = disk
        {
            affected.insert(id);
        }
    }
    // Resolve path-only evidence between two matching observations. This also
    // picks up events logged during timer wakes with no SMART queries due.
    for (hint, id) in confirmed {
        if confirmed.iter().filter(|(p, _)| p == hint).count() != 1 {
            continue;
        }
        let lower:Option<i64>=db.query_row("SELECT CASE WHEN count(*)=1 AND max(s.last_disk)=? THEN max(n.at) END
            FROM slots s JOIN snapshots n ON n.id=s.last_snapshot WHERE s.present AND s.event_path=?",
            params![id,hint],|r|r.get(0))?;
        let Some(lower) = lower else { continue };
        let changed=db.execute("UPDATE events SET disk=?1 WHERE hint=?2 AND disk IS NULL AND serial IS NULL
            AND at BETWEEN ?3 AND ?4 AND kind IN ('Io','Timeout')
            AND NOT EXISTS(SELECT 1 FROM events WHERE hint=?2 AND kind='Disconnect' AND at BETWEEN ?3 AND ?4)",
            params![id,hint,lower,now])?;
        if changed > 0 {
            affected.insert(*id);
        }
    }
    if !batch.cursor.is_empty() {
        db.execute("INSERT INTO log_cursor VALUES(?,?) ON CONFLICT(source) DO UPDATE SET token=excluded.token",params![std::env::consts::OS,batch.cursor])?;
    }
    if !batch.gaps.is_empty() {
        batch.gaps.sort();
        batch.gaps.dedup();
        let gap = format!(
            "日志覆盖缺口 {}",
            batch
                .gaps
                .join(" / ")
                .chars()
                .take(1024)
                .collect::<String>()
        );
        db.execute("UPDATE runs SET log_gap=? WHERE id=?", params![gap, run])?;
        eprintln!("{gap}");
    }
    let mut problems = BTreeMap::new();
    for id in affected {
        let (n, t): (i64, i64) = db.query_row(
            "SELECT count(*),coalesce(sum(kind='Timeout'),0) FROM events
            WHERE disk=? AND at BETWEEN ? AND ? AND kind IN ('Io','Timeout')",
            params![id, now - 86400, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if n >= 2 {
            problems.insert(id,format!("近 24 小时同盘 I/O 异常 {n} 次，其中超时 {t} 次。请检查链路、控制器并备份，不推断介质故障"));
        }
    }
    Ok(problems)
}

// Repeated serial-identified errors can arrive before the next SMART check.
pub fn observe(
    db: &Connection,
    cfg: &Config,
    now: i64,
    problems: BTreeMap<i64, String>,
) -> Result<()> {
    for (id, text) in problems {
        db.execute(
            "UPDATE disks SET watch=1,stable=0,due=min(due,?) WHERE id=?",
            params![now + cfg.watch_minutes * 60, id],
        )?;
        let identity: String =
            db.query_row("SELECT identity FROM disks WHERE id=?", [id], |r| r.get(0))?;
        let name = serde_json::from_str::<crate::model::Identity>(&identity)?.label();
        alerts::enqueue(
            db,
            now,
            Some(id),
            None,
            &format!("{name} {} {text}，进入观察期", local(now)),
        )?;
    }
    Ok(())
}

pub fn list(db: &Connection, disk: Option<i64>) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT e.at,e.source,e.event_key,e.kind,e.hint,e.disk,e.summary,e.run
        FROM events e WHERE ?1 IS NULL OR e.disk=?1 ORDER BY e.at DESC,e.id DESC",
    )?;
    let mut rows = stmt.query([disk])?;
    while let Some(r) = rows.next()? {
        let target = r
            .get::<_, Option<i64>>(5)?
            .map(|n| format!("盘 {n}"))
            .unwrap_or_else(|| "主机/控制器，未归盘".into());
        println!(
            "{}  {}  {}  {}  {}  {}  运行 #{}  {}",
            local(r.get(0)?),
            target,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            r.get::<_, i64>(7)?,
            r.get::<_, String>(6)?
        );
    }
    let mut gaps = db.prepare("SELECT at,log_gap FROM runs WHERE log_gap!='' ORDER BY id DESC")?;
    let mut rows = gaps.query([])?;
    while let Some(r) = rows.next()? {
        println!("{}  {}", local(r.get(0)?), r.get::<_, String>(1)?);
    }
    Ok(())
}
