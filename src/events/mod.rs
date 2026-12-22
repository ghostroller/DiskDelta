mod linux;
mod macos;
mod windows;

use crate::model::Identity;
use crate::{
    alerts,
    collect::{Capture, Replay},
    db,
    model::local,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub(crate) fn linux_nvme_path(path: &str, id: &Identity) -> Option<String> {
    linux::namespace(std::path::Path::new("/sys"), path, id)
}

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

#[derive(Default)]
pub struct Evidence {
    pub affected: HashSet<i64>,
    pub repeated: BTreeMap<i64, String>,
    pub gap: bool,
}

// Store the log before attempting attribution. Errors without corroborating
// identity remain visible at host level, even if their message mentions a disk.
pub fn ingest(
    db: &Connection,
    run: i64,
    now: i64,
    mut batch: Batch,
    confirmed: &[(String, i64)],
    ambiguous: &HashSet<&str>,
    cfg: &crate::config::Config,
) -> Result<Evidence> {
    let disks = if batch.events.iter().any(|e| e.serial.is_some()) {
        db::disks(db)?
    } else {
        vec![]
    };
    let mut fresh = BTreeMap::<i64, BTreeSet<i64>>::new();
    let mut corrected = BTreeSet::new();
    for event in batch.events {
        if event.key.is_empty() || event.source.is_empty() || event.at < 0 || event.at > now + 60 {
            batch.gaps.push("缺少事件标识、来源或有效时间".into());
            continue;
        }
        let disk = event
            .serial
            .as_ref()
            .filter(|s| !ambiguous.contains(s.as_str()))
            .and_then(|s| {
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
        let added = db.execute(
            "INSERT INTO events(source,event_key,at,kind,hint,serial,summary,disk,run,assigned_run)
            VALUES(?,?,?,?,?,?,?,?,?,?)
            ON CONFLICT(source,event_key) DO NOTHING",
            params![
                event.source,
                event.key,
                event.at,
                format!("{:?}", event.kind),
                event.hint,
                event.serial,
                event
                    .summary
                    .replace(char::is_control, " ")
                    .chars()
                    .take(240)
                    .collect::<String>(),
                disk,
                run,
                disk.map(|_| run)
            ],
        )?;
        if added == 0 {
            continue;
        }
        if event.kind == Kind::Disconnect
            && let Some(hint) = event.hint
        {
            let reason = format!(
                "运行 #{run} 更正，补读到 {} 的断开事件 #{}，撤销此前按路径归属的盘 ",
                local(event.at),
                db.last_insert_rowid()
            );
            let mut retract = db.prepare(
                "UPDATE events SET original_disk=disk,disk=NULL,corrected_run=?3,correction=?4 || disk
                 WHERE hint=?1 AND disk IS NOT NULL AND serial IS NULL AND kind IN ('Io','Timeout')
                 AND ?2 BETWEEN path_from AND path_to RETURNING original_disk")?;
            let mut ids = retract.query(params![hint, event.at, run, reason])?;
            while let Some(row) = ids.next()? {
                corrected.insert(row.get::<_, i64>(0)?);
            }
        } else if matches!(event.kind, Kind::Io | Kind::Timeout)
            && let Some(id) = disk
        {
            fresh.entry(id).or_default().insert(event.at);
        }
    }
    // Resolve path-only evidence between two matching observations. This also
    // picks up events logged during timer wakes with no SMART queries due.
    for (hint, id) in confirmed {
        if confirmed.iter().filter(|(p, _)| p == hint).count() != 1 {
            continue;
        }
        let lower: Option<i64> = db.query_row(
            "SELECT CASE WHEN count(*)=1 AND max(s.last_disk)=? THEN max(s.verified_since) END
            FROM slots s WHERE s.present AND s.event_path=?",
            params![id, hint],
            |r| r.get(0),
        )?;
        let Some(lower) = lower else { continue };
        // Save the closest pair of observations surrounding each event.
        // A disconnect in a different interval must not erase this match.
        let mut resolve=db.prepare("UPDATE events SET disk=?1,assigned_run=?5,
            path_from=coalesce((SELECT max(at) FROM snapshots WHERE disk=?1 AND at BETWEEN ?3 AND events.at),?3),
            path_to=coalesce((SELECT min(at) FROM snapshots WHERE disk=?1 AND at BETWEEN events.at AND ?4),?4)
            WHERE hint=?2 AND disk IS NULL AND serial IS NULL AND corrected_run IS NULL
            AND at BETWEEN ?3 AND ?4 AND kind IN ('Io','Timeout')
            AND NOT EXISTS(SELECT 1 FROM events WHERE hint=?2 AND kind='Disconnect' AND at BETWEEN ?3 AND ?4) RETURNING at")?;
        let mut times = resolve.query(params![id, hint, lower, now, run])?;
        while let Some(row) = times.next()? {
            fresh.entry(*id).or_default().insert(row.get(0)?);
        }
    }
    for id in corrected {
        reconcile_watch(db, id, now, cfg.normal_minutes)?;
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
    let mut evidence = Evidence {
        gap: !batch.gaps.is_empty(),
        ..Default::default()
    };
    for (id, times) in fresh {
        if let Some(text) = repeated(db, id, now, &times)? {
            db.execute(
                "UPDATE disks SET io_since_run=? WHERE id=? AND NOT watch_io",
                params![run, id],
            )?;
            evidence.affected.insert(id);
            evidence.repeated.insert(id, text);
        } else if times.last().is_some_and(|t| *t >= now - 86400) {
            evidence.affected.insert(id);
        }
    }
    Ok(evidence)
}

// Re-evaluate only the active I/O episode. A valid pair involving an event
// assigned during this episode, or a separate SMART reason, can keep watch.
fn reconcile_watch(db: &Connection, id: i64, now: i64, normal_minutes: i64) -> Result<()> {
    let updated = db.execute(
        "UPDATE disks SET watch_io=0,io_since_run=NULL,watch=watch_smart,
          stable=CASE WHEN watch_smart THEN stable ELSE 0 END,
          watch_fields=CASE WHEN watch_smart THEN watch_fields ELSE '{}' END,
          due=CASE WHEN watch_smart THEN due ELSE
            coalesce((SELECT at FROM snapshots WHERE disk=?1 ORDER BY id DESC LIMIT 1)+?2,due) END
         WHERE id=?1 AND watch_io AND NOT EXISTS(
           SELECT 1 FROM events a WHERE a.disk=?1 AND a.kind IN ('Io','Timeout')
             AND a.assigned_run>=coalesce(disks.io_since_run,0)
             AND EXISTS(SELECT 1 FROM events b WHERE b.disk=?1 AND b.kind IN ('Io','Timeout')
               AND b.id<>a.id AND b.at BETWEEN a.at-86400 AND a.at+86400))",
        params![id, normal_minutes * 60],
    )?;
    if updated > 0 {
        let key: String =
            db.query_row("SELECT identity FROM disks WHERE id=?", [id], |r| r.get(0))?;
        let label = serde_json::from_str::<crate::model::Identity>(&key)?.label();
        alerts::enqueue(
            db,
            now,
            Some(id),
            None,
            &format!(
                "{label} {} 归属更正，补读到断开记录，已撤销本次重复 I/O 的观察依据。请核对设备连接及独立 SMART 证据",
                local(now)
            ),
        )?;
    }
    Ok(())
}

// Anchor a rolling day on occurrence time, not discovery time. A late record
// can precede or follow a previously stored one. Every selected window must
// contain fresh evidence, so replaying a page cannot repeat an alert.
fn repeated(db: &Connection, id: i64, now: i64, fresh: &BTreeSet<i64>) -> Result<Option<String>> {
    let mut window = db.prepare(
        "SELECT count(*), sum(kind='Timeout'), min(at), max(at) FROM events
         WHERE disk=?1 AND kind IN ('Io','Timeout') AND at BETWEEN (
            SELECT max(at) - 86400 FROM events WHERE disk=?1 AND kind IN ('Io','Timeout')
                AND at BETWEEN ?2 AND ?2+86400
         ) AND ?2+86400 HAVING count(*)>=2",
    )?;
    for at in fresh.iter().rev() {
        let pair: Option<(i64, i64, i64, i64)> = window
            .query_row(params![id, at], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()?;
        if let Some((n, t, first, last)) = pair {
            let late = if first < now - 86400 {
                "补读历史事件，"
            } else {
                ""
            };
            return Ok(Some(format!(
                "{late}{} 至 {}，24 小时内同盘 I/O 异常 {n} 次，其中超时 {t} 次。请检查链路、控制器并备份，不推断介质故障",
                local(first),
                local(last)
            )));
        }
    }
    Ok(None)
}

// Repeated serial-identified errors can arrive before the next SMART check.
pub fn observe(db: &Connection, now: i64, watch_due: i64, mut evidence: Evidence) -> Result<()> {
    for id in evidence.affected {
        let Some(text) = evidence.repeated.remove(&id) else {
            db.execute("UPDATE disks SET stable=0 WHERE id=? AND watch", [id])?;
            continue;
        };
        db.execute(
            "UPDATE disks SET watch=1,watch_io=1,stable=0,due=min(due,?) WHERE id=?",
            params![watch_due, id],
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
    list_to(db, disk, &mut std::io::stdout().lock())
}

fn list_to(db: &Connection, disk: Option<i64>, out: &mut impl std::io::Write) -> Result<()> {
    const PAGE: usize = 128;
    for offset in (0..).step_by(PAGE) {
        let events = crate::query::events(db, disk, offset, PAGE)?;
        for e in &events {
            let target = e
                .disk
                .map(|n| format!("盘 {n}"))
                .unwrap_or_else(|| "主机/控制器，未归盘".into());
            let advice = match e.kind.as_str() {
                "Timeout" | "Reset" => "  建议检查链路、供电或控制器",
                _ => "",
            };
            writeln!(
                out,
                "{}  事件 #{}  {target}  {}  {}  {}  {}  {}  发现于运行 #{}  {}  {}{advice}",
                local(e.at),
                e.id,
                e.source,
                e.key,
                e.kind,
                e.hint.as_deref().unwrap_or_default(),
                e.serial.as_deref().unwrap_or_default(),
                e.run,
                local(e.found_at),
                e.summary
            )?;
            if !e.correction.is_empty() {
                writeln!(out, "  {}", e.correction)?;
            }
        }
        if events.len() < PAGE {
            break;
        }
    }
    for offset in (0..).step_by(PAGE) {
        let gaps = crate::query::gaps(db, offset, PAGE)?;
        for r in &gaps {
            writeln!(out, "{}  运行 #{}  {}", local(r.at), r.id, r.log_gap)?;
        }
        if gaps.len() < PAGE {
            break;
        }
    }
    Ok(())
}

#[test]
fn cli_paginates_corrected_events_and_distinguishes_discovery_times() -> Result<()> {
    let db = crate::db::open(":memory:".as_ref())?;
    db.execute_batch("
        INSERT INTO disks(id,identity,due) VALUES(1,'{}',0);
        INSERT INTO runs(id,at,trigger,scan,problem,log_gap) VALUES(1,100,'manual','','','缺口');
        WITH RECURSIVE nums(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM nums WHERE x<129)
        INSERT INTO events(at,source,event_key,kind,summary,run,original_disk,corrected_run,correction)
           SELECT 1,'kernel',x,'Io','old',1,1,1,'更正记录' FROM nums;")?;
    let mut buf = Vec::new();
    list_to(&db, Some(1), &mut buf)?;
    let output = String::from_utf8(buf)?;
    assert_eq!(output.matches("更正记录").count(), 129);
    assert!(output.contains(&local(1)) && output.contains(&local(100)));
    assert!(output.contains("主机/控制器，未归盘") && output.contains("缺口"));
    Ok(())
}

// A path-only error may arrive while SMART is not due. Check cached OS
// metadata on demand. Never issue an extra SMART query to resolve a log.
pub fn cached_paths(
    db: &Connection,
    batch: &Batch,
    captures: &[Capture],
) -> Result<Vec<(String, i64)>> {
    cached_with(db, batch, captures, cache_matches)
}

fn cached_with(
    db: &Connection,
    batch: &Batch,
    captures: &[Capture],
    verify: impl Fn(&str, &str, &Identity) -> Option<bool>,
) -> Result<Vec<(String, i64)>> {
    let hints: HashSet<_> = batch
        .events
        .iter()
        .filter(|e| e.serial.is_none() && matches!(e.kind, Kind::Io | Kind::Timeout))
        .filter_map(|e| e.hint.as_deref())
        .collect();
    let mut verified = Vec::new();
    if hints.is_empty() {
        return Ok(verified);
    }
    let known = db::disks(db)?;
    for hint in hints {
        let mut stmt=db.prepare("SELECT path,kind,last_disk FROM slots WHERE present AND event_path=? AND last_disk IS NOT NULL")?;
        let mut rows = stmt.query([hint])?;
        let Some(row) = rows.next()? else { continue };
        let (path, kind, id): (String, String, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
        if rows.next()?.is_some()
            || captures
                .iter()
                .any(|c| c.device.path == path && c.device.kind == kind)
        {
            continue;
        }
        let Some(disk) = known.iter().find(|d| d.id == id) else {
            continue;
        };
        let Some(serial) = disk.identity.serial.as_deref() else {
            continue;
        };
        if known
            .iter()
            .filter(|d| d.identity.serial.as_deref() == Some(serial))
            .count()
            != 1
        {
            continue;
        }
        if verify(hint, &path, &disk.identity) == Some(true) {
            verified.push((hint.to_string(), id));
        }
    }
    Ok(verified)
}

fn cache_matches(hint: &str, path: &str, identity: &Identity) -> Option<bool> {
    use std::process::Command;
    let serial = identity.serial.as_deref()?;
    match std::env::consts::OS {
        "macos" => {
            let registry = crate::process::checked(Command::new("/usr/sbin/ioreg").args([
                "-r",
                "-c",
                "IONVMeBlockStorageDevice",
                "-d",
                "3",
                "-l",
                "-w0",
            ]))
            .ok()?;
            let (_, bsd) =
                crate::collect::mac_media(&registry, identity.model.as_deref()?, serial)?;
            Some(bsd? == hint)
        }
        "linux" => {
            if hint != path {
                return Some(linux_nvme_path(path, identity)? == hint);
            }
            let block = hint.strip_prefix("/dev/")?;
            if !block.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let device = std::fs::read_to_string(format!("/sys/class/block/{block}/dev")).ok()?;
            let cache =
                std::fs::read_to_string(format!("/run/udev/data/b{}", device.trim())).ok()?;
            Some(
                cache
                    .lines()
                    .any(|l| l.strip_prefix("E:ID_SERIAL_SHORT=") == Some(serial)),
            )
        }
        "windows" => {
            let index = hint.strip_prefix("/dev/pd")?.parse::<u32>().ok()?;
            let shell = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
            let output = crate::process::checked(Command::new(shell).args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("(Get-CimInstance Win32_DiskDrive -Filter 'Index={index}').SerialNumber"),
            ]))
            .ok()?;
            Some(output.trim() == serial)
        }
        _ => None,
    }
}

#[test]
fn cached_metadata_confirms_a_path_only_when_identity_matches() -> Result<()> {
    let db = crate::db::open(std::path::Path::new(":memory:"))?;
    let identity = crate::model::Identity {
        serial: Some("A".into()),
        model: Some("M".into()),
        capacity: Some(10),
        hardware: None,
    };
    let id = crate::db::identify(&db, &[&identity])?[0].unwrap();
    db.execute("INSERT INTO slots(path,kind,present,last_disk,event_path) VALUES('x','sat',1,?,'/dev/sda')",[id])?;
    let logs = Batch {
        events: vec![Event {
            hint: Some("/dev/sda".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(cached_with(&db, &logs, &[], |_, _, _| None)?.is_empty());
    assert!(
        cached_with(&db, &logs, &[], |_, _, id| Some(
            id.serial.as_deref() == Some("other")
        ))?
        .is_empty()
    );
    let found = cached_with(&db, &logs, &[], |p, path, id| {
        Some(p == "/dev/sda" && path == "x" && id == &identity)
    })?;
    assert_eq!(found, vec![("/dev/sda".into(), id)]);
    Ok(())
}
