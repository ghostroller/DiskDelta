//! Launch only the replay CLI. The process lock and SQLite commits are real.
use anyhow::{Result, bail, ensure};
use rusqlite::Connection;
use serde_json::json;
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn start(dir: &Path, source: &str, at: i64, disks: &[&str]) -> Result<Child> {
    let devices: Vec<_> = disks
        .iter()
        .map(|name| {
            json!({
                "path":name, "kind":"nvme", "raw":{"model_name":"M", "serial_number":name,
                "user_capacity":{"bytes":1024},"smart_status":{"passed":true}}
            })
        })
        .collect();
    let fixture = dir.join(format!("{source}-{at}.json"));
    fs::write(&fixture, json!({"at":at,"devices":devices}).to_string())?;
    Ok(Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--data-dir")
        .arg(dir)
        .args(["--offline", "check", "--trigger", source, "--replay"])
        .arg(fixture)
        .stderr(Stdio::piped())
        .spawn()?)
}

fn finish(child: Child, success: bool) -> Result<()> {
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success() == success,
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

fn samples(db: &Connection) -> Result<Vec<(String, i64)>> {
    Ok(db
        .prepare("SELECT path,at FROM snapshots ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn queued_boot(dir: &Path) -> Result<Child> {
    let mut boot = start(dir, "boot", 121, &["A", "B"])?;
    // The manual process cannot release the lock until the test commits.
    thread::sleep(Duration::from_millis(if cfg!(windows) { 500 } else { 250 }));
    ensure!(
        boot.try_wait()?.is_none(),
        "boot did not wait for the writer"
    );
    Ok(boot)
}

#[test]
fn boot_waiting_for_manual_only_reads_the_remaining_disk() -> Result<()> {
    for rollback in [false, true] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let db = diskdelta::db::open(&dir.join("replay.sqlite"))?;
        let lock = dir.join("replay.lock");
        if rollback {
            finish(start(dir, "manual", 119, &["A"])?, true)?;
            // Observe only the next child's file creation, not the fixture's.
            fs::remove_file(&lock)?;
            db.execute_batch(
                "CREATE TRIGGER reject_sample AFTER INSERT ON snapshots
                WHEN NEW.at=120 BEGIN SELECT raise(ABORT,'rollback manual'); END;",
            )?;
        }
        db.execute_batch("BEGIN EXCLUSIVE")?;
        let mut manual = start(dir, "manual", 120, &["A"])?;
        let deadline = Instant::now() + Duration::from_secs(3);
        // Probing with try_lock can acquire the file just before the manual
        // process, causing the CLI to correctly skip its check. Observe file
        // creation without competing with either process for the lock.
        while !lock.is_file() && manual.try_wait()?.is_none() {
            ensure!(Instant::now() < deadline, "manual lock file not created");
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(50));
        if let Some(status) = manual.try_wait()? {
            let out = manual.wait_with_output()?;
            bail!(
                "manual exited before boot ({status}, rollback={rollback}): {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let boot = queued_boot(dir)?;
        ensure!(
            manual.try_wait()?.is_none(),
            "manual exited while boot queued"
        );
        db.execute_batch("COMMIT")?;
        finish(manual, !rollback)?;
        finish(boot, true)?;
        let expected = if rollback {
            vec![("A".into(), 119), ("A".into(), 121), ("B".into(), 121)]
        } else {
            vec![("A".into(), 120), ("B".into(), 121)]
        };
        assert_eq!(samples(&db)?, expected);
    }
    Ok(())
}

#[test]
fn recent_manual_and_a_lock_without_a_check_do_not_replace_boot() -> Result<()> {
    for contended in [false, true] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        finish(start(dir, "manual", 120, &["A"])?, true)?;
        let boot = if contended {
            // Simulate flush holding the process lock without touching notifications.
            let flush = fs::File::open(dir.join("replay.lock"))?;
            flush.lock()?;
            queued_boot(dir)?
        } else {
            start(dir, "boot", 121, &["A", "B"])?
        };
        finish(boot, true)?;
        finish(start(dir, "manual", 122, &["A", "B"])?, true)?;
        let db = diskdelta::db::open(&dir.join("replay.sqlite"))?;
        assert_eq!(
            samples(&db)?,
            [
                ("A".into(), 120),
                ("A".into(), 121),
                ("B".into(), 121),
                ("A".into(), 122),
                ("B".into(), 122)
            ]
        );
    }
    Ok(())
}

#[test]
fn manual_does_not_stamp_linked_or_nonempty_locks() -> Result<()> {
    for kind in [
        "hardlink",
        "nonempty",
        #[cfg(unix)]
        "symlink",
    ] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let lock = dir.join("replay.lock");
        let original = dir.join("other");
        match kind {
            "hardlink" => {
                fs::File::create(&original)?;
                fs::hard_link(&original, &lock)?;
            }
            #[cfg(unix)]
            "symlink" => {
                fs::File::create(&original)?;
                std::os::unix::fs::symlink(&original, &lock)?;
            }
            _ => fs::write(&lock, "preserve")?,
        }
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::OpenOptions::new()
            .write(true)
            .open(&lock)?
            .set_modified(old)?;
        let contents = fs::read(&lock)?;
        finish(start(dir, "manual", 120, &["A"])?, true)?;
        assert_eq!(fs::metadata(&lock)?.modified()?, old, "{kind}");
        assert_eq!(fs::read(&lock)?, contents);
    }
    Ok(())
}
