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
