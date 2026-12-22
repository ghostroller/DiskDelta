use crate::model::{Device, Identity, Reading, local};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

pub fn open(path: &Path) -> Result<Connection> {
    let mut db = Connection::open(path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction()?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(version <= 5, "数据库版本 {version} 高于程序支持版本");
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
    tx.commit()?;
    Ok(db)
}

#[derive(Debug)]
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

// Caller also rejects identities duplicated in this scan, before any writes.
pub fn identify(db: &Connection, key: &Identity) -> Result<Option<i64>> {
    if !key.reliable() {
        return Ok(None);
    }
    let known = disks(db)?;
    let mut hits = known.iter().filter(|d| key.overlaps(&d.identity));
    if let Some(d) = hits.next() {
        if hits.next().is_some() {
            return Ok(None);
        }
        let Some(merged) = d.identity.merge(key) else {
            return Ok(None);
        };
        db.execute(
            "UPDATE disks SET identity=?1 WHERE id=?2",
            params![serde_json::to_string(&merged)?, d.id],
        )?;
        Ok(Some(d.id))
    } else {
        db.execute(
            "INSERT INTO disks(identity,due) VALUES(?1,0)",
            [serde_json::to_string(key)?],
        )?;
        Ok(Some(db.last_insert_rowid()))
    }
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
    let last = db
        .query_row(
            "SELECT at,trigger,problem || ' ' || log_gap FROM runs ORDER BY id DESC LIMIT 1",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((at, trigger, problem)) = last {
        println!("最近运行 {}  {trigger}  {problem}", local(at))
    } else {
        println!("暂无检查");
    }
    let pending: i64 = db.query_row(
        "SELECT count(*) FROM notifications WHERE delivered_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    if pending > 0 {
        println!("待投递通知 {pending} 条");
    }
    for d in disks(db)? {
        let present: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM slots WHERE present AND last_disk=?)",
            [d.id],
            |r| r.get(0),
        )?;
        let last: i64 =
            db.query_row("SELECT max(id) FROM snapshots WHERE disk=?", [d.id], |r| {
                r.get(0)
            })?;
        let valid: Option<(i64, i64)> = db
            .query_row(
                "SELECT id,at FROM snapshots WHERE disk=? AND valid ORDER BY id DESC LIMIT 1",
                [d.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let evidence = valid.map_or_else(
            || "暂无有效快照".into(),
            |(id, t)| format!("最近有效 #{id} {}", local(t)),
        );
        let next = if present {
            local(d.due)
        } else {
            "未发现或路径已变".into()
        };
        println!(
            "盘 {}  {}  快照 #{last}  {evidence}  {}  稳定 {}  下次 {}",
            d.id,
            d.identity.label(),
            if d.watch { "观察" } else { "常规" },
            d.stable,
            next
        );
    }
    let mut stmt=db.prepare("SELECT s.path,s.kind,s.retry_at,n.disk,n.id,n.at,n.reading,n.reason FROM slots s JOIN snapshots n ON s.last_snapshot=n.id ORDER BY s.path")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let reading: Reading = serde_json::from_str(&r.get::<_, String>(6)?)?;
        let disk = r
            .get::<_, Option<i64>>(3)?
            .map(|id| id.to_string())
            .unwrap_or_else(|| "待确认".into());
        println!(
            "{} [{}]  盘 {}  #{}  {}  {}  {}  {} {}",
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            disk,
            r.get::<_, i64>(4)?,
            local(r.get(5)?),
            reading.state.label(),
            reading.detail,
            r.get::<_, String>(7)?,
            r.get::<_, Option<i64>>(2)?
                .map(|v| format!("重试 {}", local(v)))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn samples(db: &Connection, id: Option<i64>) -> Result<Vec<crate::analysis::Sample>> {
    let mut stmt = db.prepare(
        "SELECT at,reading FROM snapshots WHERE disk=? AND valid ORDER BY id DESC LIMIT 2",
    )?;
    let mut rows = stmt.query([id])?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        let reading: Reading = serde_json::from_str(&r.get::<_, String>(1)?)?;
        out.push(crate::analysis::Sample {
            at: r.get(0)?,
            metrics: reading.metrics,
        });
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
