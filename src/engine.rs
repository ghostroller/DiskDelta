use crate::{
    alerts,
    collect::{self, Capture, Replay},
    config::Config,
    db, events,
    model::{Reading, State, local},
};
use anyhow::Result;
use rusqlite::{Connection, params};

pub fn check(
    db: &mut Connection,
    cfg: &Config,
    trigger: &str,
    replay: Option<&Replay>,
) -> Result<()> {
    check_requested(db, cfg, trigger, replay, None)
}

/// Only boot coalescing uses the pre-lock request time. Run timestamps,
/// deadlines and log reads still use the clock after the lock is acquired.
pub fn check_requested(
    db: &mut Connection,
    cfg: &Config,
    trigger: &str,
    replay: Option<&Replay>,
    requested_at: Option<i64>,
) -> Result<()> {
    let clock = || replay.map_or_else(|| chrono::Utc::now().timestamp(), |f| f.at);
    let now = clock();
    if replay.is_none()
        && trigger == "timer"
        && crate::cadence::boot_delay_active(now, crate::cadence::boot_time(now))
    {
        return Ok(());
    }
    let scanned = collect::scan(cfg, replay);
    let out = collect::scan_output(&scanned);
    let (captures, problem) = match &scanned {
        Ok(scan) => {
            let requested_at = requested_at.unwrap_or(now);
            let captures = gather(db, cfg, trigger, replay, now, requested_at, scan)?;
            let note = if scan.devices.is_empty() {
                "未发现设备"
            } else {
                scan.warning.as_deref().unwrap_or_default()
            };
            (captures, note.to_string())
        }
        Err(e) => (vec![], format!("{e:#}")),
    };
    // Discovery time and the last proof of a path's identity are different.
    let logs = events::read(db, clock(), replay)?;
    let log_at = clock();
    let mut paths = if replay.is_none() {
        events::cached_paths(db, &logs, &captures)?
    } else {
        vec![]
    };
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO runs(at,trigger,scan,problem,scan_stderr,scan_exit,scan_timeout,log_at) VALUES(?,?,?,?,?,?,?,?)",
        params![now, trigger, out.map_or("",|o|o.stdout.as_str()), problem, out.map_or("",|o|o.stderr.as_str()), out.map(|o|o.exit),out.is_some_and(|o|o.timeout),log_at],
    )?;
    let run = tx.last_insert_rowid();
    if alerts::changed(&tx, "host", "scan", &problem, now, cfg)? {
        let brief: String = problem.chars().take(300).collect();
        alerts::enqueue(
            &tx,
            now,
            None,
            None,
            &format!("{} {brief}，请检查 smartctl、权限和设备连接", local(now)),
        )?;
    }
    let keys: Vec<_> = captures.iter().map(|c| &c.reading.identity).collect();
    let ids = db::identify(&tx, &keys)?;
    let mut ambiguous = std::collections::HashSet::new();
    for (c, &disk) in captures.iter().zip(&ids) {
        paths.push(events::Observation {
            hint: events::path(c),
            disk,
            at: c.at,
        });
        if disk.is_none()
            && let Some(serial) = c.reading.identity.serial.as_deref()
        {
            ambiguous.insert(serial);
        }
    }
    let mut issues = events::ingest(&tx, run, log_at, logs, &paths, &ambiguous, cfg)?;
    // Timer jobs use calendar minutes. Anchor the next deadline to the tick,
    // not the last disk's completion time or normal scheduler jitter.
    let tick = if trigger == "timer" {
        now - now.rem_euclid(60)
    } else {
        now
    };
    for (mut c, disk) in captures.into_iter().zip(ids) {
        save(&tx, cfg, &mut c, disk, run, tick, &mut issues)?;
    }
    events::observe(&tx, now, tick + cfg.watch_minutes * 60, issues)?;
    tx.commit()?;
    scanned.map(|_| ())
}

fn gather(
    db: &Connection,
    cfg: &Config,
    trigger: &str,
    replay: Option<&Replay>,
    now: i64,
    requested_at: i64,
    scan: &collect::Scan,
) -> Result<Vec<Capture>> {
    let devices = &scan.devices;
    let mut captures = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    let mut visited = std::collections::HashSet::new();
    let boot = if trigger == "boot" && replay.is_none() {
        // Linux and Windows subtract current uptime. Scanning may take time.
        crate::cadence::boot_time(chrono::Utc::now().timestamp())
    } else {
        None
    };
    for (i, d) in devices.iter().enumerate() {
        if crate::cadence::due(db, d, trigger, now, requested_at, boot)? {
            queue.push_back(i);
        }
    }
    let known = if queue.is_empty() || queue.len() == devices.len() {
        Vec::new()
    } else {
        db::disks(db)?
    };
    while let Some(i) = queue.pop_front() {
        if !visited.insert(i) {
            continue;
        }
        let c = collect::read(cfg, devices[i].clone(), replay);
        // When a due path now holds a different known disk, verify its former
        // slot in the same pass. Otherwise the displaced disk could be skipped.
        for disk in known
            .iter()
            .filter(|k| k.identity.overlaps(&c.reading.identity))
        {
            let mut old =
                db.prepare("SELECT path,kind FROM slots WHERE present AND last_disk=?")?;
            let mut rows = old.query([disk.id])?;
            while let Some(row) = rows.next()? {
                let (path, kind): (String, String) = (row.get(0)?, row.get(1)?);
                if let Some(j) = devices
                    .iter()
                    .position(|d| d.path == path && d.kind == kind)
                    && !visited.contains(&j)
                {
                    queue.push_back(j);
                }
            }
        }
        captures.push(c);
    }
    // A partial scan cannot prove that an omitted disk was unplugged.
    if scan.warning.is_some() {
        return Ok(captures);
    }
    let absent = db::present(db)?
        .into_iter()
        .filter(|p| !devices.iter().any(|d| d.path == p.path && d.kind == p.kind));
    captures.extend(absent.map(|device| Capture {
        enumerated: false,
        device,
        at: now,
        output: Default::default(),
        event_path: None,
        reading: Reading {
            state: State::Missing,
            detail: "上次路径未在本次枚举出现".into(),
            ..Default::default()
        },
    }));
    Ok(captures)
}

fn save(
    db: &Connection,
    cfg: &Config,
    c: &mut Capture,
    disk: Option<i64>,
    run: i64,
    start: i64,
    issues: &mut events::Evidence,
) -> Result<()> {
    let previous = db::samples(db, disk, &c.device, &mut c.reading)?;
    let r = &c.reading;
    let mut report = crate::analysis::analyze(c.at, r, &previous);
    report.log_gap = issues.gap;
    report.new_io = disk.is_some_and(|id| issues.affected.remove(&id));
    if let Some(text) = disk.and_then(|id| issues.repeated.remove(&id)) {
        report.repeated_io = true;
        report.notes.push(text.clone());
        report.growth.push(text);
    } else if report.new_io {
        report
            .notes
            .push("新增同盘 I/O 异常，建议检查链路和控制器".into());
    }
    if let Some(disk) = disk {
        report.transition = crate::cadence::update(db, cfg, disk, start, r, &mut report)?;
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
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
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
            crate::analysis::RULE_VERSION,
            reason
        ],
    )?;
    let id = db.last_insert_rowid();
    crate::alerts::record(db, cfg, c, disk, id, &report)?;
    let present = c.enumerated;
    let retry = if !present {
        None
    } else if !r.valid() {
        Some(start + cfg.retry_minutes * 60)
    } else if disk.is_none() {
        // Route the next read by slot only. Threshold warnings are derived
        // during analysis, not necessarily in the original SMART status.
        let minutes = if report.warnings.is_empty() {
            cfg.normal_minutes
        } else {
            cfg.watch_minutes
        };
        Some(start + minutes * 60)
    } else {
        None
    };
    db.execute(
        "INSERT INTO slots(path,kind,present,last_disk,retry_at,last_snapshot,event_path,verified_since) VALUES(?,?,?,?,?,?,?,?)
        ON CONFLICT(path,kind) DO UPDATE SET present=excluded.present,last_disk=excluded.last_disk,
        retry_at=excluded.retry_at,last_snapshot=excluded.last_snapshot,event_path=excluded.event_path,
        verified_since=excluded.verified_since",
        params![d.path,d.kind,present,disk,retry,id,events::path(c),disk.map(|_|c.at)],
    )?;
    Ok(())
}

#[test]
fn queued_boot_skips_only_disks_checked_around_the_request() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    let cfg = Config::default();
    let device = |name: &str| {
        serde_json::json!({
            "path":name,"kind":"nvme","raw":{"model_name":"M","serial_number":name,
                "user_capacity":{"bytes":1024},"smart_status":{"passed":true}}
        })
    };
    let timer: Replay = serde_json::from_value(serde_json::json!({
        "at":120, "devices":[device("A")]
    }))?;
    check(&mut db, &cfg, "timer", Some(&timer))?;

    // Boot queued at 121, but the previous job held the lock until 301.
    let boot: Replay = serde_json::from_value(serde_json::json!({
        "at":301, "devices":[device("A"),device("B")]
    }))?;
    check_requested(&mut db, &cfg, "boot", Some(&boot), Some(121))?;
    let captured = db
        .prepare(
            "SELECT s.path,s.at,r.at FROM snapshots s JOIN runs r ON r.id=s.run ORDER BY s.id",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(captured, [("A".into(), 120, 120), ("B".into(), 301, 301)]);
    Ok(())
}

#[test]
fn partial_scan_does_not_turn_omitted_slots_into_disconnections() -> Result<()> {
    let db = db::open(std::path::Path::new(":memory:"))?;
    db.execute(
        "INSERT INTO slots(path,kind,present) VALUES('unlisted','nvme',1)",
        [],
    )?;
    let mut scan = collect::Scan {
        devices: vec![],
        output: Default::default(),
        warning: Some("incomplete".into()),
    };
    let cfg = Config::default();
    assert!(gather(&db, &cfg, "timer", None, 0, 0, &scan)?.is_empty());
    scan.warning = None;
    let missing = gather(&db, &cfg, "timer", None, 0, 0, &scan)?;
    assert_eq!(missing[0].reading.state, State::Missing);
    assert!(!missing[0].enumerated);
    Ok(())
}
