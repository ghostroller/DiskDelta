//! Deterministic replay only. No access to system logs, SMART, or desktop notifications.
use anyhow::Result;
use diskdelta::{collect::Replay, config::Config, db, engine, model::local};
use rusqlite::Connection;
use serde_json::{Value, json};

fn error(key: &str, at: i64) -> Value {
    json!({"source":"test","key":key,"kind":"timeout","at":at,"hint":"a","summary":"I/O timeout"})
}

fn identified(key: &str, at: i64, serial: &str) -> Value {
    let mut e = error(key, at);
    e["serial"] = json!(serial);
    e
}

fn drive(path: &str, serial: &str, media: i64) -> Value {
    json!({"path":path,"kind":"nvme","raw":{"model_name":"M","serial_number":serial,
        "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
        "nvme_smart_health_information_log":{"critical_warning":0,"media_errors":media}}})
}

fn run(db: &mut Connection, trigger: &str, input: Value) -> Result<()> {
    let replay: Replay = serde_json::from_value(input)?;
    engine::check(db, &Config::default(), trigger, Some(&replay))
}

fn check(db: &mut Connection, now: i64, events: Vec<Value>, media: i64) -> Result<()> {
    run(
        db,
        "manual",
        json!({"at":now, "events":events, "devices":[drive("a","A",media)]}),
    )
}

fn notification_count(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT count(*) FROM notifications", [], |r| r.get(0))?)
}

#[test]
fn delayed_pair_reports_occurrence_times_only_once() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 0, vec![], 0)?;
    let batch = vec![error("a", 40), error("b", 60)];
    check(&mut db, 90_060, batch.clone(), 0)?;
    assert_eq!(notification_count(&db)?, 1);
    let text: String = db.query_row("SELECT body FROM notifications", [], |r| r.get(0))?;
    for part in [
        local(40),
        local(60),
        "超时 2 次".to_string(),
        "补读".to_string(),
    ] {
        assert!(text.contains(&part), "{text}");
    }
    check(&mut db, 90_160, batch, 0)?;
    assert_eq!(notification_count(&db)?, 1);
    Ok(())
}

#[test]
fn out_of_order_pages_use_occurrence_time_and_skip_isolated_errors() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 0, vec![], 0)?;
    check(
        &mut db,
        220_000,
        vec![error("newer", 86_501), error("old", 100)],
        0,
    )?;
    assert_eq!(notification_count(&db)?, 0);
    check(&mut db, 221_000, vec![error("late", 86_490)], 0)?;
    assert_eq!(notification_count(&db)?, 1);
    Ok(())
}

fn disconnect(at: i64) -> Value {
    json!({"source":"test","key":"detached","kind":"disconnect","at":at,"hint":"a","summary":"removed"})
}

fn watch(db: &Connection) -> Result<(bool, bool)> {
    Ok(db.query_row("SELECT watch,watch_io FROM disks", [], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?)
}

#[test]
fn io_watch_during_a_retry_reports_the_time_the_timer_will_use() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let d = drive("a", "A", 0);
    check(&mut db, 0, vec![], 0)?;
    let mut failed = d.clone();
    failed["timeout"] = json!(true);
    run(&mut db, "manual", json!({"at":60,"devices":[failed]}))?;
    let events = [identified("one", 110, "A"), identified("two", 120, "A")];
    run(
        &mut db,
        "timer",
        json!({"at":180,"devices":[d],"events":events}),
    )?;
    let view = diskdelta::query::overview(&db)?;
    assert!(view.disks[0].watch_io);
    assert_eq!(view.slots[0].retry_at, Some(3660));
    assert_eq!(view.disks[0].disk.due, 3660);
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--data-dir")
        .arg(dir.path())
        .args(["--offline", "status"])
        .output()?;
    assert!(status.status.success());
    let text = String::from_utf8(status.stdout)?;
    assert!(
        text.contains(&local(3660)) && !text.contains(&local(1980)),
        "{text}"
    );
    for (at, latest) in [(1980, 60), (3659, 60), (3660, 3660)] {
        run(&mut db, "timer", json!({"at":at,"devices":[d]}))?;
        assert_eq!(diskdelta::query::overview(&db)?.disks[0].latest.at, latest);
    }
    Ok(())
}

#[test]
fn corrected_io_deadline_preserves_the_original_tick_smart_watch_and_retry() -> Result<()> {
    for (source, media, timeout, due) in [
        ("timer", 0, false, 43200),
        ("manual", 0, false, 43204),
        ("boot", 0, false, 43204),
        ("timer", 1, false, 23400),
        ("timer", 0, true, 25200),
    ] {
        let mut db = db::open(":memory:".as_ref())?;
        check(&mut db, 0, vec![], 0)?;
        let mut d = drive("a", "A", media);
        d["timeout"] = json!(timeout);
        let events = [error("one", 20000), error("two", 20001)];
        run(
            &mut db,
            source,
            json!({"at":21604,"devices":[d],"events":events}),
        )?;
        assert_eq!(watch(&db)?, (true, true));
        d["timeout"] = json!(false);
        run(
            &mut db,
            "timer",
            json!({"at":21700,"devices":[d],"events":[disconnect(19000)]}),
        )?;
        let view = diskdelta::query::overview(&db)?;
        assert_eq!(watch(&db)?, (media != 0, false));
        assert_eq!(view.slots[0].retry_at, timeout.then_some(25200));
        assert_eq!(
            view.disks[0].disk.due, due,
            "{source}, media={media}, timeout={timeout}"
        );
        for (at, latest) in [(due - 1, 21604), (due, due)] {
            run(&mut db, "timer", json!({"at":at,"devices":[d]}))?;
            assert_eq!(diskdelta::query::overview(&db)?.disks[0].latest.at, latest);
        }
    }
    Ok(())
}

#[test]
fn late_detach_retracts_path_evidence_but_preserves_the_original_decision() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    check(&mut db, 200, vec![error("a", 120), error("b", 150)], 0)?;
    assert_eq!(watch(&db)?, (true, true));
    check(&mut db, 300, vec![disconnect(135)], 0)?;
    assert_eq!(watch(&db)?, (false, false));
    let count: i64 = db.query_row(
        "SELECT count(*) FROM events WHERE disk IS NULL AND original_disk=1
        AND corrected_run=3 AND correction LIKE '%断开%' AND summary='I/O timeout'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 2);
    let reason: String =
        db.query_row("SELECT reason FROM snapshots WHERE run=2", [], |r| r.get(0))?;
    assert!(reason.contains("超时 2 次"));
    let count = notification_count(&db)?;
    check(
        &mut db,
        500,
        vec![disconnect(135), error("a", 120), error("c", 350)],
        0,
    )?;
    assert_eq!(notification_count(&db)?, count);
    assert_eq!(watch(&db)?, (false, false));
    Ok(())
}

#[test]
fn unrelated_smart_or_serial_evidence_survives_a_late_detach() -> Result<()> {
    for media in [0, 1] {
        let mut db = db::open(":memory:".as_ref())?;
        check(&mut db, 100, vec![], 0)?;
        let mut records = vec![error("a", 120), error("b", 150)];
        if media == 0 {
            for key in ["s1", "s2"] {
                let mut e = error(key, 165);
                e["serial"] = json!("A");
                records.push(e);
            }
        }
        check(&mut db, 200, records, media)?;
        check(&mut db, 300, vec![disconnect(110)], media)?;
        assert_eq!(watch(&db)?, (true, media == 0));
        let kept: i64 = db.query_row("SELECT count(disk) FROM events", [], |r| r.get(0))?;
        assert_eq!(kept, if media == 0 { 2 } else { 0 });
    }
    Ok(())
}

#[test]
fn disconnect_outside_the_verification_interval_keeps_prior_evidence() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    check(&mut db, 200, vec![error("a", 120), error("b", 150)], 0)?;
    check(&mut db, 400, vec![disconnect(250)], 0)?;
    assert_eq!(watch(&db)?, (true, true));
    assert_eq!(
        db.query_row("SELECT count(disk) FROM events", [], |r| r.get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn late_detach_in_an_earlier_interval_never_masks_a_later_pair() -> Result<()> {
    for page in 0..3 {
        let mut db = db::open(":memory:".as_ref())?;
        check(&mut db, 100, vec![], 0)?;
        let mut batches = [
            vec![],
            vec![error("boundary", 200), error("a", 210), error("b", 225)],
            vec![],
        ];
        batches[page].push(disconnect(130));
        for (at, batch) in [200, 300, 400].into_iter().zip(batches) {
            check(&mut db, at, batch, 0)?;
        }
        assert_eq!(watch(&db)?, (true, true));
        assert_eq!(notification_count(&db)?, 1);
        assert_eq!(
            db.query_row("SELECT count(disk) FROM events", [], |r| r.get::<_, i64>(0))?,
            2
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM events WHERE disk=1 AND path_from=200 AND path_to=300",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
    }
    Ok(())
}

#[test]
fn conflicting_cached_identity_breaks_the_interval_without_smart() -> Result<()> {
    use diskdelta::events::{self, Observation};
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    db.execute(
        "INSERT INTO runs(at,trigger,scan,problem,log_at) VALUES(150,'timer','','',150)",
        [],
    )?;
    let mismatch = Observation {
        hint: "a".into(),
        disk: None,
        at: 150,
    };
    events::ingest(
        &db,
        2,
        150,
        Default::default(),
        &[mismatch],
        &Default::default(),
        &Config::default(),
    )?;
    check(&mut db, 200, vec![error("a", 130), error("b", 170)], 0)?;
    assert_eq!(watch(&db)?, (false, false));
    assert_eq!(
        db.query_row("SELECT count(disk) FROM events", [], |r| r.get::<_, i64>(0))?,
        0
    );
    check(&mut db, 300, vec![error("c", 210), error("d", 225)], 0)?;
    assert_eq!(watch(&db)?, (true, true));
    Ok(())
}

#[test]
fn log_reader_time_cannot_extend_a_disks_own_observation() -> Result<()> {
    use diskdelta::events::{self, Observation};
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    // The first disk completed at 200. Another drive kept the run busy until 300.
    db.execute(
        "INSERT INTO runs(at,trigger,scan,problem,log_at) VALUES(200,'manual','','',300)",
        [],
    )?;
    let batch = serde_json::from_value(json!({"events":[error("late",210),error("later",225)]}))?;
    let confirmation = Observation {
        hint: "a".into(),
        disk: Some(1),
        at: 200,
    };
    let result = events::ingest(
        &db,
        2,
        300,
        batch,
        &[confirmation],
        &Default::default(),
        &Config::default(),
    )?;
    assert!(result.affected.is_empty());
    assert_eq!(
        db.query_row("SELECT count(disk) FROM events", [], |r| r.get::<_, i64>(0))?,
        0
    );
    check(&mut db, 400, vec![], 0)?;
    assert_eq!(watch(&db)?, (true, true));
    assert_eq!(db.query_row(
        "SELECT count(*) FROM events WHERE disk=1 AND path_from=200 AND path_to=400 AND run=2 AND assigned_run=3",
        [], |r| r.get::<_,i64>(0))?,2);
    Ok(())
}

#[test]
fn idle_serial_conflict_never_alerts_regardless_of_arrival_order() -> Result<()> {
    let devices = [drive("a", "A", 0), drive("b", "B", 0)];
    let events = [
        identified("first", 130, "B"),
        identified("second", 150, "B"),
    ];
    for arrival in [180, 200, 220] {
        let mut db = db::open(":memory:".as_ref())?;
        for at in [100, 180, 200, 220, 240] {
            let trigger = if matches!(at, 100 | 200) {
                "manual"
            } else {
                "timer"
            };
            let mut input = json!({"at":at, "devices":devices});
            if at == arrival || at == 240 {
                input["events"] = json!(events);
            }
            run(&mut db, trigger, input)?;
            assert_eq!(notification_count(&db)?, 0, "arrival={arrival}, at={at}");
        }
        for (sql, count) in [
            ("SELECT count(*) FROM events WHERE disk IS NULL", 2),
            ("SELECT count(*) FROM disks WHERE watch OR watch_io", 0),
            ("SELECT count(*) FROM snapshots", 4),
        ] {
            assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0))?, count);
        }
    }
    Ok(())
}

#[test]
fn current_observation_and_serial_only_matches_are_immediate() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    let mut alone = identified("serial", 130, "A");
    alone["hint"] = Value::Null;
    run(
        &mut db,
        "manual",
        json!({"at":200,"devices":[drive("a","B",0)],"events":[alone,identified("current",190,"B")]}),
    )?;
    let count: i64 = db.query_row(
        "SELECT count(*) FROM events WHERE assigned_run=2
           AND ((serial='A' AND disk=1) OR (serial='B' AND disk=2))",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 2);
    Ok(())
}

#[test]
fn a_verified_path_cannot_resolve_a_duplicate_serial() -> Result<()> {
    let mut other = drive("b", "A", 0);
    other["raw"]["model_name"] = json!("Other");
    let devices = [drive("a", "A", 0), other];
    let mut db = db::open(":memory:".as_ref())?;
    run(&mut db, "manual", json!({"at":100,"devices":devices}))?;
    let events = [
        identified("first", 130, "A"),
        identified("second", 150, "A"),
    ];
    run(
        &mut db,
        "timer",
        json!({"at":180,"devices":devices,"events":events}),
    )?;
    run(&mut db, "manual", json!({"at":200,"devices":devices}))?;
    let count: i64 = db.query_row("SELECT count(disk) FROM events", [], |r| r.get(0))?;
    assert_eq!(count, 0);
    assert_eq!(notification_count(&db)?, 0);
    Ok(())
}

#[test]
fn interval_rechecks_serials_when_a_hardware_id_gains_a_serial() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    let mut device = drive("a", "A", 0);
    device["raw"]["wwn"] = json!({"naa":5,"oui":123,"id":99});
    device["raw"]["serial_number"] = Value::Null;
    run(&mut db, "manual", json!({"at":100, "devices":[device]}))?;
    let events = [
        identified("first", 130, "A"),
        identified("second", 150, "A"),
        identified("other", 160, "B"),
    ];
    run(
        &mut db,
        "timer",
        json!({"at":180,"devices":[device],"events":events}),
    )?;
    assert_eq!(notification_count(&db)?, 0);
    device["raw"]["serial_number"] = json!("A");
    run(&mut db, "manual", json!({"at":200, "devices":[device]}))?;
    assert_eq!(notification_count(&db)?, 1);
    run(
        &mut db,
        "timer",
        json!({"at":220,"devices":[device],"events":events}),
    )?;
    assert_eq!(notification_count(&db)?, 1);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM events WHERE disk=1 AND run=2 AND assigned_run=3 AND serial='A'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM events WHERE disk IS NULL AND serial='B'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}

#[test]
fn rollback_disconnect_cannot_retract_or_block_another_epochs_evidence() -> Result<()> {
    for late in [false, true] {
        let mut db = db::open(":memory:".as_ref())?;
        check(&mut db, 100, vec![], 0)?;
        // Before rollback, the later pair was already proven. When its page
        // arrives after rollback, only the earlier unambiguous times are usable.
        let pair = if late {
            vec![error("one", 120), identified("two", 140, "A")]
        } else {
            vec![error("one", 200), error("two", 240)]
        };
        check(&mut db, 300, if late { vec![] } else { pair.clone() }, 0)?;
        let b = drive("a", "B", 0);
        run(&mut db, "manual", json!({"at":150,"devices":[b]}))?;
        let mut detached = disconnect(220);
        detached["serial"] = json!("B");
        run(
            &mut db,
            "manual",
            json!({"at":250,"devices":[b],"events":[detached]}),
        )?;
        run(
            &mut db,
            "timer",
            json!({"at":400,"devices":[b],"events":pair}),
        )?;
        assert_eq!(notification_count(&db)?, 1, "late={late}");
        assert!(
            db.query_row("SELECT watch_io FROM disks WHERE id=1", [], |r| r
                .get::<_, bool>(0))?
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM events WHERE disk=1 AND corrected_run IS NULL",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
    }
    Ok(())
}

#[test]
fn rollback_keeps_explainable_future_events_and_advances_past_bad_times() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    let d = drive("a", "A", 0);
    check(&mut db, 100, vec![], 0)?;
    run(
        &mut db,
        "manual",
        json!({"at":300,"devices":[d],"cursor":"c1"}),
    )?;
    let mut pair = [
        identified("first", 230, "A"),
        identified("second", 250, "A"),
    ];
    for e in &mut pair {
        e["hint"] = Value::Null;
    }
    let events = json!([
        pair[0],
        pair[1],
        identified("contradiction", 260, "A"),
        error("path", 270)
    ]);
    run(
        &mut db,
        "manual",
        json!({"at":150,"devices":[d],"events":events,"cursor":"c2"}),
    )?;
    assert_eq!(notification_count(&db)?, 1);
    let saved: i64 = db.query_row(
        "SELECT count(*) FROM events WHERE run=3
         AND ((disk=1 AND at IN (230,250)) OR (disk IS NULL AND at IN (260,270)))",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(saved, 4);
    assert_eq!(
        db.query_row("SELECT token FROM log_cursor", [], |r| r
            .get::<_, String>(0))?,
        "c2"
    );
    let next = [
        error("still_covered", 300),
        error("bad", 301),
        error("negative", -1),
    ];
    run(
        &mut db,
        "timer",
        json!({"at":160,"devices":[d],"events":next,"cursor":"c3"}),
    )?;
    assert!(
        db.query_row("SELECT log_gap FROM runs WHERE id=4", [], |r| r
            .get::<_, String>(0))?
            .contains("有效时间")
    );
    run(
        &mut db,
        "timer",
        json!({"at":400,"devices":[d],"events":events,"cursor":"c4"}),
    )?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))?,
        5
    );
    assert_eq!(
        db.query_row("SELECT token FROM log_cursor", [], |r| r
            .get::<_, String>(0))?,
        "c4"
    );
    assert_eq!(notification_count(&db)?, 1);
    Ok(())
}

#[test]
fn delayed_serials_must_agree_with_the_owner_at_occurrence() -> Result<()> {
    for idle in [false, true] {
        for (serial, owner) in [("A", Some(1_i64)), ("B", None)] {
            let mut db = db::open(":memory:".as_ref())?;
            check(&mut db, 100, vec![], 0)?;
            check(&mut db, 200, vec![], 0)?;
            let mut replay: Replay = serde_json::from_value(json!({
                "at":300,"devices":[{"path":"a","kind":"nvme","raw":{"model_name":"M","serial_number":"B",
                "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
                "nvme_smart_health_information_log":{"critical_warning":0,"media_errors":0}}}]
            }))?;
            if idle {
                engine::check(&mut db, &Config::default(), "manual", Some(&replay))?;
                replay.at = 400;
            }
            let events = [
                identified("first", 130, serial),
                identified("second", 150, serial),
            ];
            replay.logs = serde_json::from_value(json!({"events":events}))?;
            let trigger = if idle { "timer" } else { "manual" };
            engine::check(&mut db, &Config::default(), trigger, Some(&replay))?;
            replay.at += 60;
            replay.logs =
                serde_json::from_value(json!({"events":[events[0],events[1],disconnect(135)]}))?;
            engine::check(&mut db, &Config::default(), "timer", Some(&replay))?;
            assert_eq!(db.query_row(
                "SELECT count(*) FROM events WHERE disk IS ? AND kind='Timeout' AND corrected_run IS NULL",
                [owner], |r| r.get::<_,i64>(0)
            )?, 2, "serial={serial}, idle={idle}");
            assert_eq!(
                db.query_row("SELECT count(*) FROM snapshots", [], |r| r.get::<_, i64>(0))?,
                3
            );
            assert_eq!(
                db.query_row(
                    "SELECT max(id) FROM disks WHERE watch AND watch_io",
                    [],
                    |r| r.get::<_, Option<i64>>(0)
                )?,
                owner
            );
            assert_eq!(notification_count(&db)?, i64::from(owner.is_some()));
        }
    }
    Ok(())
}

#[test]
fn rollback_blocks_ambiguous_path_evidence_but_not_a_serial_alone() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    check(&mut db, 300, vec![], 0)?;
    check(&mut db, 200, vec![], 0)?;
    let mut alone = identified("alone", 230, "A");
    alone["hint"] = Value::Null;
    check(
        &mut db,
        400,
        vec![alone, identified("ambiguous", 250, "A")],
        0,
    )?;
    assert_eq!(notification_count(&db)?, 0);
    assert_eq!(
        db.query_row("SELECT event_key FROM events WHERE disk=1", [], |r| r
            .get::<_, String>(0))?,
        "alone"
    );
    Ok(())
}

#[test]
fn delayed_events_use_verified_history_even_after_a_swap_or_an_idle_tick() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    check(&mut db, 200, vec![], 0)?;
    let mut replay: Replay = serde_json::from_value(json!({
        "at":300,"devices":[{"path":"a","kind":"nvme","raw":{"model_name":"M","serial_number":"B",
        "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
        "nvme_smart_health_information_log":{"critical_warning":0,"media_errors":0}}}]
    }))?;
    engine::check(&mut db, &Config::default(), "manual", Some(&replay))?;
    replay.at = 400;
    replay.logs = serde_json::from_value(
        json!({"events":[error("a",130),error("b",150),error("unknown",240)]}),
    )?;
    engine::check(&mut db, &Config::default(), "timer", Some(&replay))?;
    replay.at = 500;
    replay.logs = Default::default();
    engine::check(&mut db, &Config::default(), "timer", Some(&replay))?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshots", [], |r| r.get::<_, i64>(0))?,
        3
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM event_intervals", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM events WHERE disk=1", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM events WHERE disk IS NULL AND at=240",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    assert_eq!(notification_count(&db)?, 1);
    Ok(())
}

#[test]
fn rollback_never_reuses_an_older_path_owner() -> Result<()> {
    let mut db = db::open(":memory:".as_ref())?;
    check(&mut db, 100, vec![], 0)?;
    check(&mut db, 300, vec![], 0)?;
    check(&mut db, 200, vec![], 0)?;
    check(
        &mut db,
        400,
        vec![error("a", 230), error("b", 250), error("ok", 350)],
        0,
    )?;
    assert_eq!(
        db.query_row("SELECT count(disk) FROM events", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        db.query_row("SELECT at FROM events WHERE disk IS NOT NULL", [], |r| r
            .get::<_, i64>(0))?,
        350
    );
    assert_eq!(notification_count(&db)?, 0);
    Ok(())
}

#[test]
fn v5_and_v6_watch_fields_are_not_evidence_of_a_smart_fault() -> Result<()> {
    for (version, corrected) in [(5, false), (6, false), (6, true)] {
        for media in [0, 1] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("replay.sqlite");
            let legacy = Connection::open(&path)?;
            for sql in [
                include_str!("../src/001.sql"),
                include_str!("../src/002.sql"),
                include_str!("../src/003.sql"),
                include_str!("../src/004.sql"),
                include_str!("../src/005.sql"),
            ] {
                legacy.execute_batch(sql)?;
            }
            legacy.execute_batch("
                INSERT INTO runs VALUES(1,100,'manual','','',''),(2,200,'manual','','','');
                INSERT INTO disks VALUES(1,'{\"serial\":\"A\",\"model\":\"M\",\"capacity\":1024}',2000,1,0,'{\"media_errors\":\"count\"}',1);
                INSERT INTO slots VALUES('a','nvme',1,1,NULL,NULL,'a',100);
                INSERT INTO events(source,event_key,at,kind,hint,summary,disk,run)
                    VALUES('test','a',120,'Timeout','a','timeout',1,2),('test','b',140,'Timeout','a','timeout',1,2);")?;
            for (run, errors) in [(1, 0), (2, media)] {
                let reading = json!({"identity":{"serial":"A","model":"M","capacity":1024},
                    "state":"Read","detail":"","warnings":[],"metrics":{"media_errors":{"unit":"count","value":errors}}});
                legacy.execute("INSERT INTO snapshots VALUES(?1,?1,1,?1*100,'a','nvme','original','',0,?2,1,'v2','historic')",
                    rusqlite::params![run,reading.to_string()])?;
            }
            legacy.execute("UPDATE slots SET last_snapshot=2", [])?;
            if version == 6 {
                legacy.execute_batch(include_str!("../src/006.sql"))?;
            }
            if corrected {
                std::fs::write(dir.path().join("config.toml"), "normal_minutes = 120")?;
                legacy.execute_batch("
                    INSERT INTO runs(id,at,trigger,scan,problem) VALUES(3,250,'timer','','');
                    UPDATE events SET original_disk=disk,disk=NULL,corrected_run=3,correction='prior correction';
                    UPDATE disks SET watch_io=0;")?;
            }
            drop(legacy);
            let mut current = db::open(&path)?;
            if corrected {
                assert_eq!(
                    current.query_row("SELECT due FROM disks", [], |r| r.get::<_, i64>(0))?,
                    if media == 0 { 200 + 120 * 60 } else { 2000 }
                );
            } else {
                check(&mut current, 300, vec![disconnect(135)], media)?;
            }
            assert_eq!(watch(&current)?, (media != 0, false));
            assert_eq!(
                current.query_row(
                    "SELECT count(*) FROM events WHERE original_disk=1",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                2
            );
            assert_eq!(
                current.query_row(
                    "SELECT count(*) FROM snapshots WHERE rule='v2' AND raw='original'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                2
            );
            assert_eq!(
                current.query_row("SELECT count(log_at) FROM runs", [], |r| r.get::<_, i64>(0))?,
                i64::from(!corrected)
            );
        }
    }
    Ok(())
}
