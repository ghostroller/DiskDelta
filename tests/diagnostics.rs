//! The output pipe is optional. The check transaction is not.
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, io, process::Command};

fn replay(dir: &std::path::Path, warning: bool, gap: bool) -> Result<Command> {
    let mut input: Value = serde_json::from_str(include_str!("../examples/check-3.json"))?;
    if warning {
        input["devices"][0]["raw"]["nvme_smart_health_information_log"]["critical_warning"] =
            json!(8);
    }
    if gap {
        input["gaps"] = json!(["test journal gap"]);
    }
    input["cursor"] = json!("committed");
    let file = dir.join("input.json");
    fs::write(&file, input.to_string())?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_diskdelta"));
    cmd.arg("--data-dir")
        .arg(dir)
        .args(["--offline", "check", "--replay"])
        .arg(file);
    Ok(cmd)
}

fn counts(db: &Connection) -> Result<[i64; 5]> {
    Ok(db.query_row(
        "SELECT (SELECT count(*) FROM runs), (SELECT count(*) FROM snapshots),
         (SELECT count(*) FROM events), (SELECT count(*) FROM log_cursor WHERE token='committed'),
         (SELECT count(*) FROM notifications WHERE delivered_at IS NULL)",
        [],
        |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]),
    )?)
}

#[test]
fn closing_diagnostic_pipes_does_not_roll_back_or_repeat_the_check() -> Result<()> {
    for (warning, gap) in [(true, false), (false, true), (true, true)] {
        let temp = tempfile::tempdir()?;
        let mut cmd = replay(temp.path(), warning, gap)?;
        let (read, write) = io::pipe()?;
        drop(read);
        cmd.stderr(write);
        if gap && warning {
            let (read, write) = io::pipe()?;
            drop(read);
            cmd.stdout(write);
        }
        let out = cmd.output()?;
        assert!(
            out.status.success(),
            "warning={warning}, gap={gap}: {}",
            out.status
        );
        let db = Connection::open(temp.path().join("replay.sqlite"))?;
        assert_eq!(counts(&db)?, [1, 1, 3, 1, i64::from(warning)]);
        let message: String = db.query_row("SELECT log_gap FROM runs", [], |r| r.get(0))?;
        assert_eq!(message.contains("test journal gap"), gap);
    }
    Ok(())
}

#[test]
fn aborted_notification_does_not_publish_uncommitted_diagnostics() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let db = diskdelta::db::open(&temp.path().join("replay.sqlite"))?;
    db.execute_batch(
        "CREATE TRIGGER reject_issue AFTER INSERT ON slots
        BEGIN SELECT raise(ABORT,'simulated write error'); END;",
    )?;
    let out = replay(temp.path(), true, true)?.output()?;
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("simulated write error"), "{err}");
    assert!(
        !err.contains("介质只读") && !err.contains("test journal gap"),
        "{err}"
    );
    assert_eq!(counts(&db)?, [0; 5]);
    Ok(())
}
