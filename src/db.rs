use crate::model::{Device, Identity, Reading, local};
use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use std::path::Path;

pub const VERSION: i64 = 8;

pub fn open(path: &Path) -> Result<Connection> {
    let mut db = Connection::open(path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction()?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(version <= VERSION, "数据库版本 {version} 高于程序支持版本");
    if version < 1 {
        tx.execute_batch(include_str!("001.sql"))?;
    }
    if version < 2 {
        tx.execute_batch(include_str!("002.sql"))?;
    }
    if version < 3 {
        tx.execute_batch(include_str!("003.sql"))?;
    }
    if version < 4 {
        tx.execute_batch(include_str!("004.sql"))?;
    }
    if version < 5 {
        tx.execute_batch(include_str!("005.sql"))?;
    }
    if version < 6 {
        tx.execute_batch(include_str!("006.sql"))?;
    }
    if version < 7 {
        tx.execute_batch(include_str!("007.sql"))?;
        crate::cadence::restore_ata_watch(&tx)?;
        crate::events::restore_watch(&tx, path)?;
    }
    if version < 8 {
        tx.execute_batch(include_str!("008.sql"))?;
        restore_conflicts(&tx)?;
        crate::alerts::restore_cooldowns(&tx)?;
    }
    tx.commit()?;
    Ok(db)
}

#[derive(Clone, Debug)]
pub struct Disk {
    pub id: i64,
    pub identity: Identity,
    pub due: i64,
    pub watch: bool,
    pub stable: u32,
}

pub fn disks(db: &Connection) -> Result<Vec<Disk>> {
    let mut stmt = db.prepare("SELECT id,identity,due,watch,stable FROM disks ORDER BY id")?;
    let mut rows = stmt.query([])?;
    let mut disks = Vec::new();
    while let Some(r) = rows.next()? {
        disks.push(Disk {
            id: r.get(0)?,
            identity: serde_json::from_str(&r.get::<_, String>(1)?)?,
            due: r.get(2)?,
            watch: r.get(3)?,
            stable: r.get(4)?,
        });
    }
    Ok(disks)
}

// A duplicated identifier is no longer independent evidence, even when the
// other device is asleep, no longer present, or not due for a SMART read.
fn record_duplicates(db: &Connection, keys: &[&Identity]) -> Result<()> {
    for (i, key) in keys.iter().enumerate() {
        for other in keys[..i].iter().filter(|k| key.overlaps(k)) {
            if let Some(hw) = &key.hardware
                && other.hardware.as_ref() == Some(hw)
            {
                db.execute(
                    "INSERT OR IGNORE INTO identity_conflicts VALUES(?,?)",
                    params![hw, key.serial],
                )?;
            }
            if let Some(tuple) = key.tuple()
                && other.tuple() == Some(tuple)
            {
                db.execute(
                    "INSERT OR IGNORE INTO identity_conflicts VALUES(?,?)",
                    params![serde_json::to_string(&tuple)?, key.serial],
                )?;
            }
        }
    }
    Ok(())
}

// A bridge may drop the WWN on the very next read. Keep contradictory
// identifiers disputed even if the two devices were never seen together.
fn record_conflicts(db: &Connection, known: &[Disk], key: &Identity) -> Result<()> {
    for disk in known {
        let old = &disk.identity;
        if old.overlaps(key) && old.merge(key).is_none() {
            record_duplicates(db, &[old, key])?;
        }
    }
    Ok(())
}

fn restore_conflicts(db: &Connection) -> Result<()> {
    // Prior versions left simultaneous duplicates and incompatible matches
    // unassigned, but v7 persisted only simultaneous collisions.
    // Examine one run at a time, without loading raw SMART output.
    let mut stmt =
        db.prepare("SELECT run,reading FROM snapshots WHERE disk IS NULL ORDER BY run")?;
    let mut rows = stmt.query([])?;
    let known = disks(db)?;
    let mut run = None;
    let mut group: Vec<Identity> = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        if run != Some(id) {
            record_duplicates(db, &group.iter().collect::<Vec<_>>())?;
            group.clear();
            run = Some(id);
        }
        let reading: Reading = serde_json::from_str(&row.get::<_, String>(1)?)?;
        if reading.identity.reliable() {
            record_conflicts(db, &known, &reading.identity)?;
            group.push(reading.identity);
        }
    }
    record_duplicates(db, &group.iter().collect::<Vec<_>>())
}

// Use one immutable view of the catalog. A new match must not change the
// interpretation of a later device in the same run. No catalog read on idle ticks.
pub fn identify(db: &Connection, keys: &[&Identity]) -> Result<Vec<Option<i64>>> {
    if !keys.iter().any(|k| k.reliable()) {
        return Ok(vec![None; keys.len()]);
    }
    record_duplicates(db, keys)?;
    let conflicts = db
        .prepare("SELECT key FROM identity_conflicts")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    let known = disks(db)?;
    let mut claims = std::collections::HashMap::new();
    let candidates: Vec<Option<Vec<&Disk>>> = keys
        .iter()
        .map(|key| -> Result<_> {
            // Keep the initial incompatible match pending. Future readings
            // must independently identify the device via a reliable key.
            record_conflicts(db, &known, key)?;
            let tuple_conflict = !conflicts.is_empty()
                && key.tuple().is_some()
                && conflicts.contains(&serde_json::to_string(&key.tuple())?);
            if key
                .hardware
                .as_ref()
                .is_some_and(|hw| conflicts.contains(hw))
                || (tuple_conflict && key.hardware.is_none())
            {
                return Ok(None);
            }
            // Never attach a newly learned WWN to an ambiguous tuple's old history.
            let hits: Vec<_> = known
                .iter()
                .filter(|d| {
                    if tuple_conflict {
                        key.hardware == d.identity.hardware
                    } else {
                        key.overlaps(&d.identity)
                    }
                })
                .collect();
            for d in &hits {
                *claims.entry(d.id).or_insert(0usize) += 1;
            }
            Ok(Some(hits))
        })
        .collect::<Result<_>>()?;
    let mut result = Vec::with_capacity(keys.len());
    for (i, key) in keys.iter().enumerate() {
        let id = match candidates[i].as_deref() {
            None => None,
            _ if !key.reliable() => None,
            Some([]) => {
                db.execute(
                    "INSERT INTO disks(identity,due) VALUES(?1,0)",
                    [serde_json::to_string(key)?],
                )?;
                Some(db.last_insert_rowid())
            }
            Some([disk]) if claims[&disk.id] == 1 => {
                if let Some(merged) = disk.identity.merge(key) {
                    if disk.identity != merged {
                        db.execute(
                            "UPDATE disks SET identity=?1 WHERE id=?2",
                            params![serde_json::to_string(&merged)?, disk.id],
                        )?;
                    }
                    Some(disk.id)
                } else {
                    None
                }
            }
            _ => None,
        };
        result.push(id);
    }
    Ok(result)
}

pub fn present(db: &Connection) -> Result<Vec<Device>> {
    Ok(db
        .prepare("SELECT path,kind FROM slots WHERE present=1")?
        .query_map([], |r| {
            Ok(Device {
                path: r.get(0)?,
                kind: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn status(db: &Connection) -> Result<()> {
    let view = crate::query::overview(db)?;
    if let Some(r) = view.last {
        println!(
            "最近运行 {}  {}  {} {}",
            local(r.at),
            r.trigger,
            r.problem,
            r.log_gap
        );
    } else {
        println!("暂无检查");
    }
    if view.pending > 0 {
        println!("待投递通知 {} 条", view.pending);
    }
    for item in view.disks {
        let d = item.disk;
        let evidence = item.valid.map_or_else(
            || "暂无有效快照".into(),
            |s| format!("最近有效 #{} {}", s.id, local(s.at)),
        );
        let next = if item.present {
            local(d.due)
        } else {
            "未发现或路径已变".into()
        };
        println!(
            "盘 {}  {}  快照 #{}  {evidence}  {}  稳定 {}  下次 {}",
            d.id,
            d.identity.label(),
            item.latest.id,
            if d.watch { "观察" } else { "常规" },
            d.stable,
            next
        );
    }
    for slot in view.slots {
        let s = slot.snapshot;
        let disk = s
            .disk
            .map(|id| id.to_string())
            .unwrap_or_else(|| "待确认".into());
        println!(
            "{} [{}]  盘 {}  #{}  {}  {}  {}  {} {}",
            s.path,
            s.kind,
            disk,
            s.id,
            local(s.at),
            s.reading.state.label(),
            s.reading.detail,
            s.reason,
            slot.retry_at
                .map(|v| format!("重试 {}", local(v)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

/// Read two recent observations for rates. Only walk farther back when an
/// error counter has just returned after one or more otherwise valid reads.
pub fn samples(
    db: &Connection,
    id: Option<i64>,
    device: &Device,
    current: &mut Reading,
) -> Result<Vec<crate::analysis::Sample>> {
    let Some(id) = id.filter(|_| current.valid()) else {
        return Ok(vec![]);
    };
    let mut missing: Vec<_> = current
        .metrics
        .keys()
        .filter(|key| crate::analysis::cumulative(key))
        .collect();
    let mut stmt = db.prepare(
        "SELECT s.at,s.reading,coalesce((
            SELECT NOT n.valid FROM snapshots n WHERE n.disk=s.disk AND n.id>s.id
            ORDER BY n.id LIMIT 1),0),s.id,s.path,s.kind
         FROM snapshots s WHERE s.disk=? AND s.valid ORDER BY s.id DESC",
    )?;
    let mut rows = stmt.query([id])?;
    let mut out = vec![];
    let mut newer_at = None;
    let mut newer_gap = false;
    while let Some(r) = rows.next()? {
        let at = r.get::<_, i64>(0)?;
        if newer_at.is_some_and(|newer| at >= newer) {
            break;
        }
        newer_at = Some(at);
        let reading: Reading = serde_json::from_str(&r.get::<_, String>(1)?)?;
        if out.is_empty()
            && r.get::<_, String>(4)? == device.path
            && r.get::<_, String>(5)? == device.kind
        {
            // Restrict the lookup to unassigned rows since this disk's last
            // good snapshot. The timeout never becomes evidence of ownership.
            current.coverage_gap = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM snapshots WHERE disk IS NULL AND id>?
                    AND path=? AND kind=? AND NOT valid AND json_extract(reading,'$.state')='Timeout')",
                params![r.get::<_,i64>(3)?, device.path, device.kind], |row| row.get(0)
            )?;
        }
        let needed = missing.len();
        missing.retain(|key| !reading.metrics.contains_key(*key));
        if out.len() < 2 || needed != missing.len() {
            out.push(crate::analysis::Sample {
                at,
                metrics: reading.metrics,
                interrupted: newer_gap || r.get::<_, bool>(2)?,
            });
        }
        newer_gap = reading.coverage_gap;
        if out.len() >= 2 && missing.is_empty() {
            break;
        }
    }
    Ok(out)
}

#[test]
fn migrate_v4_retains_pending_notifications_and_verified_history() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("diskdelta.sqlite");
    let old = Connection::open(&path)?;
    for sql in [
        include_str!("001.sql"),
        include_str!("002.sql"),
        include_str!("003.sql"),
        include_str!("004.sql"),
    ] {
        old.execute_batch(sql)?;
    }
    old.execute_batch("
        INSERT INTO runs(id,at,trigger,scan,problem) VALUES(1,10,'manual','','');
        INSERT INTO disks(id,identity,due,watch) VALUES(1,'{}',1810,1);
        INSERT INTO snapshots(run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
             VALUES(1,1,10,'a','sat','original','',0,'{}',1,'v1','test');
        INSERT INTO slots(path,kind,present,last_disk,last_snapshot,event_path) VALUES('a','sat',1,1,1,'a');
        INSERT INTO notifications(at,disk,snapshot,body) VALUES(10,1,1,'pending');
        INSERT INTO events(source,event_key,at,kind,summary,disk,run) VALUES('test','1',10,'Io','test',1,1);
    ")?;
    drop(old);
    for _ in 0..2 {
        let db = open(&path)?;
        let values: (i64, bool, String, String) = db.query_row(
            "SELECT verified_since,watch_io,raw,body
           FROM slots JOIN disks ON last_disk=disks.id JOIN snapshots ON last_snapshot=snapshots.id
           JOIN notifications ON notifications.snapshot=snapshots.id WHERE delivered_at IS NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        assert_eq!(values, (10, true, "original".into(), "pending".into()));
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    }
    Ok(())
}

#[test]
fn repeated_identity_only_writes_when_learning_a_new_field() -> Result<()> {
    let db = open(Path::new(":memory:"))?;
    let mut key = Identity {
        hardware: Some("wwn:demo".into()),
        ..Default::default()
    };
    let first = identify(&db, &[&key])?;
    let writes = db.total_changes();
    assert_eq!(identify(&db, &[&key])?, first);
    assert_eq!(identify(&db, &[])?, Vec::<Option<i64>>::new());
    assert_eq!(db.total_changes(), writes);
    key.serial = Some("A".into());
    assert_eq!(identify(&db, &[&key])?, first);
    assert_eq!(db.total_changes(), writes + 1);
    Ok(())
}

#[test]
fn migration_remembers_only_simultaneous_collisions_without_rewriting_snapshots() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("replay.sqlite");
    let v6 = Connection::open(&path)?;
    for sql in [
        include_str!("001.sql"),
        include_str!("002.sql"),
        include_str!("003.sql"),
        include_str!("004.sql"),
        include_str!("005.sql"),
        include_str!("006.sql"),
    ] {
        v6.execute_batch(sql)?;
    }
    v6.execute_batch(
        "INSERT INTO runs(at,trigger,scan,problem) VALUES(1,'manual','',''),(2,'manual','','')",
    )?;
    let mut r = Reading::default();
    for (run, path, hw) in [
        (1, "a", "dup"),
        (1, "b", "dup"),
        (1, "c", "unique"),
        (2, "d", "unique"),
    ] {
        r.identity.hardware = Some(hw.into());
        v6.execute(
            "INSERT INTO snapshots(run,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
          VALUES(?,1,?,'','original','',0,?,0,'v3','pending')",
            params![run, path, serde_json::to_string(&r)?],
        )?;
    }
    drop(v6);
    let db = open(&path)?;
    let dup = Identity {
        hardware: Some("dup".into()),
        ..Default::default()
    };
    assert_eq!(identify(&db, &[&dup, &r.identity])?, [None, Some(1)]);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM snapshots WHERE disk IS NULL AND rule='v3' AND raw='original'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        4
    );
    Ok(())
}
