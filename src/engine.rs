use crate::{
    collect::{self, Capture, Replay},
    config::Config,
    db,
    model::{Reading, State},
};
use anyhow::Result;
use rusqlite::{Connection, params};

pub fn check(
    db: &mut Connection,
    cfg: &Config,
    trigger: &str,
    replay: Option<&Replay>,
) -> Result<()> {
    let now = replay.map_or_else(|| chrono::Utc::now().timestamp(), |f| f.at);
    let (devices, scan) = match collect::scan(cfg, replay) {
        Ok(v) => v,
        Err(e) => {
            db.execute(
                "INSERT INTO runs(at,trigger,scan,problem) VALUES(?1,?2,'',?3)",
                params![now, trigger, format!("{e:#}")],
            )?;
            return Err(e);
        }
    };
    let problem = if devices.is_empty() {
        "未发现设备"
    } else {
        ""
    };
    if !problem.is_empty() {
        eprintln!("{problem}")
    }
    let absent = db::present(db)?
        .into_iter()
        .filter(|p| !devices.iter().any(|d| d.path == p.path && d.kind == p.kind));
    let mut captures = Vec::new();
    for d in &devices {
        if crate::cadence::due(db, d, trigger, now)? {
            captures.push(collect::read(cfg, d.clone(), replay));
        }
    }
    captures.extend(absent.map(|device| Capture {
        device,
        at: now,
        output: Default::default(),
        reading: Reading {
            state: State::Missing,
            detail: "上次路径未在本次枚举出现".into(),
            ..Default::default()
        },
    }));

    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO runs(at,trigger,scan,problem) VALUES(?1,?2,?3,?4)",
        params![now, trigger, scan, problem],
    )?;
    let run = tx.last_insert_rowid();
    for (i, c) in captures.iter().enumerate() {
        let key = &c.reading.identity;
        let duplicate = captures
            .iter()
            .enumerate()
            .any(|(j, other)| i != j && key.overlaps(&other.reading.identity));
        let disk = if duplicate {
            None
        } else {
            db::identify(&tx, key)?
        };
        save(&tx, cfg, c, disk, run)?;
    }
    tx.commit()?;
    Ok(())
}

fn save(db: &Connection, cfg: &Config, c: &Capture, disk: Option<i64>, run: i64) -> Result<()> {
    let r = &c.reading;
    let mut report = crate::analysis::analyze(c.at, r, &db::samples(db, disk)?);
    if let Some(disk) = disk {
        report.transition = crate::cadence::update(db, cfg, disk, c.at, r, &mut report)?;
    }
    let mut reasons = report.notes.clone();
    reasons.extend(r.warnings.clone());
    reasons.extend(report.transition.clone());
    if disk.is_none() && r.state != State::Missing {
        reasons.push("身份缺失或冲突，待确认".into())
    }
    let reason = reasons.join(" / ");
    let d = &c.device;
    db.execute(
        "INSERT INTO snapshots(run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
        VALUES(?,?,?,?,?,?,?,?,?,?,'v1',?)",
        params![
            run,
            disk,
            c.at,
            d.path,
            d.kind,
            c.output.stdout,
            c.output.stderr,
            c.output.exit,
            serde_json::to_string(r)?,
            r.valid(),
            reason
        ],
    )?;
    let id = db.last_insert_rowid();
    crate::alerts::record(db, cfg, c, disk, id, &report)?;
    let present = r.state != State::Missing;
    let retry = if !present {
        None
    } else if !r.valid() {
        Some(c.at + cfg.retry_minutes * 60)
    } else if disk.is_none() {
        Some(
            c.at + 60
                * if r.warnings.is_empty() {
                    cfg.normal_minutes
                } else {
                    cfg.watch_minutes
                },
        )
    } else {
        None
    };
    db.execute(
        "INSERT INTO slots(path,kind,present,last_disk,retry_at,last_snapshot) VALUES(?,?,?,?,?,?)
        ON CONFLICT(path,kind) DO UPDATE SET present=excluded.present,last_disk=excluded.last_disk,
        retry_at=excluded.retry_at,last_snapshot=excluded.last_snapshot",
        params![d.path, d.kind, present, disk, retry, id],
    )?;
    Ok(())
}
