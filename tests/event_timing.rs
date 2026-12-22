//! Deterministic replay only. No access to system logs, SMART, or desktop notifications.
use anyhow::Result;
use diskdelta::{collect::Replay, config::Config, db, engine, model::local};
use rusqlite::Connection;
use serde_json::{Value, json};

fn error(key: &str, at: i64) -> Value {
    json!({"source":"test","key":key,"kind":"timeout","at":at,"hint":"a","summary":"I/O timeout"})
}

fn check(db: &mut Connection, now: i64, events: Vec<Value>, media: i64) -> Result<()> {
    let replay: Replay = serde_json::from_value(json!({
        "at":now, "events":events,
        "devices":[{"path":"a","kind":"nvme","raw":{"model_name":"M","serial_number":"A",
            "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
            "nvme_smart_health_information_log":{"critical_warning":0,"media_errors":media}}}]
    }))?;
    engine::check(db, &Config::default(), "manual", Some(&replay))?;
    Ok(())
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
