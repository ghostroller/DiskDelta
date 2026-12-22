//! Keep an independent writer active between short read transactions.
use anyhow::Result;
use diskdelta::query;
use rusqlite::Connection;

fn seed(db: &Connection) -> Result<()> {
    db.execute_batch(
        "INSERT INTO disks(id,identity,due) VALUES(1,'{}',0);
        WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<50)
        INSERT INTO runs(at,trigger,scan,problem,log_gap)
        SELECT i,'manual','','bad scan','gap' FROM seq;
        INSERT INTO events(at,run,source,event_key,kind,summary,disk)
        SELECT at/4,id,'test',id,'Io','a',1 FROM runs;
        UPDATE events SET disk=NULL, original_disk=1,correction='detached' WHERE id%2=0;",
    )?;
    Ok(())
}

#[test]
fn concurrent_appends_and_late_arrivals_do_not_shift_event_pages() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let writer = diskdelta::db::open(&dir.path().join("replay.sqlite"))?;
    seed(&writer)?;
    let db = query::open(dir.path(), true)?;
    let initial = query::PageStart::events(&db)?;
    let first = query::events(&db, Some(1), initial, 25)?;
    assert_eq!(first.last().unwrap().id, 26);
    assert!(db.is_autocommit());
    writer.execute_batch(
        "INSERT INTO events(at,run,source,event_key,kind,summary,disk)
        VALUES(99,50,'test','latest','Io','b',1),(4,50,'test','late','Io','b',1);",
    )?;
    let next = query::events(&db, Some(1), initial.after_event(first.last().unwrap()), 25)?;
    assert_eq!(query::events(&db, Some(1), initial, 25)?[0].id, 50);
    assert_eq!(query::events(&db, None, initial, 100)?.len(), 50);
    assert_eq!(
        next.iter().map(|e| e.id).collect::<Vec<_>>(),
        (1..=25).rev().collect::<Vec<_>>()
    );
    assert_eq!(query::events(&db, None, 0, 100)?.len(), 52);
    Ok(())
}

#[test]
fn scan_and_gap_pages_stay_put_while_new_runs_arrive() -> Result<()> {
    let db = diskdelta::db::open(":memory:".as_ref())?;
    seed(&db)?;
    let first = query::gaps(&db, 0, 25)?;
    let next = query::PageStart::through(first.last().unwrap().id - 1);
    db.execute(
        "INSERT INTO runs(at,trigger,scan,problem,log_gap) VALUES(51,'manual','','failed','gap')",
        [],
    )?;
    for page in [query::scans(&db, next, 25)?, query::gaps(&db, next, 25)?] {
        assert_eq!(page[0].id, 25);
        assert_eq!(page[24].id, 1);
    }
    Ok(())
}

#[test]
fn upgrade_failure_rolls_back_indexes_and_preserves_pending_messages() -> Result<()> {
    use std::fs;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("diskdelta.sqlite");
    let db = Connection::open(&path)?;
    for version in 1..=7 {
        let sql =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("src/{version:03}.sql"));
        db.execute_batch(&fs::read_to_string(sql)?)?;
    }
    db.execute_batch(
        "INSERT INTO runs(at,trigger,scan,problem) VALUES(1,'timer','','');
        INSERT INTO notifications(at,body) VALUES(1,'pending');
        INSERT INTO snapshots(run,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
           VALUES(1,1,'a','sat','original','',0,'broken',0,'v4','old');",
    )?;
    assert!(diskdelta::db::open(&path).is_err());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        7
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='event_time'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    db.execute(
        "UPDATE snapshots SET reading=?",
        [serde_json::to_string(&diskdelta::model::Reading::default())?],
    )?;
    drop(db);
    for _ in 0..2 {
        let db = diskdelta::db::open(&path)?;
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM notifications WHERE delivered_at IS NULL AND body='pending'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        assert_eq!(
            db.query_row("SELECT raw FROM snapshots", [], |r| r.get::<_, String>(0))?,
            "original"
        );
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            diskdelta::db::VERSION
        );
    }
    Ok(())
}
