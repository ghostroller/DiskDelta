//! Exercise the hidden request protocol with temporary storage, synthetic
//! captures and an in-process notification sink. Never call native services.
use anyhow::{Result, bail};
use diskdelta::{
    collect::Replay,
    config::Config,
    control::{self, Outcome, Reply},
    db, engine,
};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(all(windows, feature = "app"))]
#[test]
fn windows_schedule_reply_crosses_processes_and_enforces_desktop_guards() -> Result<()> {
    use diskdelta::control::windows::channel::Channel;
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("授权测试 数据");
    // Use the real CLI and return channel, never runas or a live change.
    for (version, op, expected) in [
        (VERSION, "install", "离线回放"),
        ("old-version", "install", "版本不匹配"),
        (VERSION, "uninstall-verified", "离线回放"),
        ("old-version", "uninstall-verified", "版本不匹配"),
        (VERSION, "uninstall", "仅支持安装计划"),
        (VERSION, "preview-uninstall", "仅支持安装计划"),
        (VERSION, "status", "仅支持安装计划"),
        (VERSION, "check", "仅支持安装计划"),
    ] {
        let channel = Channel::create()?;
        let output = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
            .args(["--offline", "--data-dir"])
            .arg(&dir)
            .args(["desktop", version, op, "--schedule-reply"])
            .arg(channel.id.to_string())
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        let reply = channel.receive()?;
        assert_eq!(reply.outcome, Outcome::Failed);
        assert!(reply.lines.join("").contains(expected));
        assert!(!dir.exists());
    }
    Ok(())
}

#[cfg(all(windows, feature = "app"))]
#[test]
fn protected_writes_reject_arbitrary_paths_offline_and_malformed_requests() -> Result<()> {
    use diskdelta::control::windows::{DataWrite, channel::Channel};
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("not-a-system-directory");
    for (op, offline, values, expected) in [
        ("check", false, false, "自选路径"),
        ("flush", true, false, "离线"),
        ("frequency", false, true, "自选路径"),
        ("frequency", true, true, "离线"),
    ] {
        let channel = Channel::create()?;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_diskdelta"));
        if offline {
            cmd.arg("--offline");
        } else {
            cmd.arg("--data-dir").arg(&dir);
        }
        cmd.args(["desktop", VERSION, op, "--data-reply"])
            .arg(channel.id.to_string());
        if values {
            cmd.args(["--minutes", "360", "30", "60", "45", "15", "10"]);
        }
        let output = cmd.output()?;
        assert!(output.status.success(), "{:?}", output.stderr);
        let reply = channel.receive()?;
        assert_eq!(reply.outcome, Outcome::Failed);
        assert!(reply.lines.join("").contains(expected));
        assert!(!dir.exists());
    }
    let valid = [360, 30, 60, 45, 15, 10];
    assert_eq!(
        DataWrite::decode(Some("frequency"), &valid)?.arguments(),
        "frequency --minutes 360 30 60 45 15 10"
    );
    for op in [
        "install",
        "check",
        "flush",
        "uninstall",
        "preview-uninstall",
        "status",
    ] {
        assert!(DataWrite::decode(Some(op), &valid).is_err());
    }
    for values in [
        [360, 30, 60, 45, 100, 10],
        [0, 30, 60, 45, 15, 10],
        [360, 30, 60, 45, 15, 10081],
    ] {
        assert!(DataWrite::decode(Some("frequency"), &values).is_err());
    }
    Ok(())
}

fn desktop(dir: &Path, args: &[&str]) -> Reply {
    let output = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--data-dir")
        .arg(dir)
        .arg("desktop")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Parsing the entire stream rejects any accidental ordinary CLI output.
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn rejects_version_offline_and_unknown_operations_before_any_changes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("没有数据 here");
    for (args, expected) in [
        (
            vec![concat!(env!("CARGO_PKG_VERSION"), "-other"), "flush"],
            "版本不匹配",
        ),
        (vec![VERSION, "flush", "--offline"], "离线回放"),
        (vec![VERSION, "bogus"], "不受支持"),
        (vec![VERSION], "缺少操作"),
    ] {
        let reply = desktop(&dir, &args);
        assert_eq!(reply.outcome, Outcome::Failed);
        assert_eq!(reply.run, None);
        assert!(reply.lines.join("").contains(expected));
        assert!(!dir.exists());
    }
    let help = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--help")
        .output()?;
    assert!(!String::from_utf8(help.stdout)?.contains("desktop"));
    let offline = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--data-dir")
        .arg(&dir)
        .args(["--offline", "devices"])
        .output()?;
    assert!(!offline.status.success());
    assert!(String::from_utf8(offline.stderr)?.contains("离线模式"));
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn contention_skips_both_writers_and_invalid_config_cannot_claim_a_run() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    // Also prevents a real check if the lock behavior regresses.
    fs::write(dir.join("config.toml"), "watch_minutes = 0")?;
    let lock = fs::File::create(dir.join("diskdelta.lock"))?;
    lock.lock()?;
    // Elevated Windows runners cannot use an untrusted temp directory for
    // live writes. The guard must reject the request before touching the lock.
    #[cfg(windows)]
    if diskdelta::schedule::is_windows_admin()?
        && (diskdelta::protection::storage(dir).is_err()
            || diskdelta::protection::program(Path::new(env!("CARGO_BIN_EXE_diskdelta"))).is_err())
    {
        for op in ["check", "flush"] {
            let reply = desktop(dir, &[VERSION, op]);
            assert_eq!(reply.outcome, Outcome::Failed);
            assert!(reply.lines.join("").contains("权限检查"));
            assert_eq!(reply.run, None);
        }
        assert!(!dir.join("diskdelta.sqlite").exists());
        return Ok(());
    }
    for op in ["check", "flush"] {
        let r = desktop(dir, &[VERSION, op]);
        assert_eq!(r.outcome, Outcome::Skipped);
        assert_eq!(r.run, None);
        assert!(!dir.join("diskdelta.sqlite").exists());
    }
    drop(lock);
    let failed = desktop(dir, &[VERSION, "check"]);
    assert_eq!(failed.outcome, Outcome::Failed);
    assert_eq!(failed.run, None);
    assert!(failed.lines.join("").contains("config.toml"));
    let flushed = desktop(dir, &[VERSION, "flush"]);
    assert_eq!(flushed.outcome, Outcome::Done);
    assert!(flushed.lines.join("").contains("待投递 0"));
    assert!(!dir.join("replay.sqlite").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn desktop_diagnostics_do_not_mix_json_with_human_output() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let tool = dir.join("模拟 SMART");
    fs::write(
        &tool,
        r#"#!/bin/sh
case "$*" in
    -V) echo 'synthetic 1' ;;
    '--scan -j') echo '{"devices":[{"name":"fake"}]}' ;;
    *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700))?;
    fs::write(
        dir.join("config.toml"),
        format!(
            "smartctl = {}",
            toml::Value::String(tool.display().to_string())
        ),
    )?;
    let ok = desktop(dir, &[VERSION, "doctor"]);
    let optional_missing = ok.lines.iter().any(|s| s.starts_with("缺少"));
    assert_eq!(
        ok.outcome,
        if optional_missing {
            Outcome::Partial
        } else {
            Outcome::Done
        }
    );
    assert!(ok.lines.join("").contains("扫描发现 1 个设备路径"));
    fs::write(
        &tool,
        "#!/bin/sh\nif [ \"$1\" = -V ]; then echo 'synthetic 1'; else echo '{\"devices\":[{\"name\":\"fake\"}]}'; echo 'partial scan' >&2; exit 2; fi\n",
    )?;
    let partial = desktop(dir, &[VERSION, "doctor"]);
    assert_eq!(partial.outcome, Outcome::Partial);
    assert!(partial.lines.join("").contains("partial scan"));
    fs::write(
        dir.join("config.toml"),
        "smartctl = '/definitely-missing/diskdelta-smartctl-fixture'",
    )?;
    let fail = desktop(dir, &[VERSION, "doctor"]);
    assert_eq!(fail.outcome, Outcome::Failed);
    assert!(fail.lines.join("").contains("无法启动"));
    assert!(!dir.join("diskdelta.sqlite").exists());
    Ok(())
}

fn drive() -> Value {
    json!({"path":"A","kind":"sat","raw":{
        "model_name":"Fixture","serial_number":"A","user_capacity":{"bytes":4096},
        "smart_status":{"passed":true},"temperature":{"current":30}
    }})
}

fn run(db: &mut rusqlite::Connection, input: Value) -> Result<Reply> {
    let fixture: Replay = serde_json::from_value(input)?;
    control::check(
        db,
        |db| engine::check(db, &Config::default(), "manual", Some(&fixture)),
        |_| Ok(()),
    )
}

#[test]
fn reports_only_new_records_with_per_disk_status_and_previous_valid_time() -> Result<()> {
    let mut db = db::open(Path::new(":memory:"))?;
    let first = run(&mut db, json!({"at":0,"devices":[drive()]}))?;
    assert_eq!((first.outcome, first.run), (Outcome::Done, Some(1)));
    assert!(first.lines[0].contains("采集完成"));
    assert!(first.lines.join("").contains("已读取"));
    let mut failed = drive();
    failed["timeout"] = json!(true);
    let mut other = drive();
    other["path"] = json!("B");
    other["raw"]["serial_number"] = json!("B");
    let partial = run(&mut db, json!({"at":60,"devices":[failed,other]}))?;
    assert_eq!((partial.outcome, partial.run), (Outcome::Partial, Some(2)));
    for text in [
        "运行 #2",
        "采集部分失败",
        "上次有效读数 #1",
        "超时",
        "Fixture / B",
        "已读取",
    ] {
        assert!(
            partial.lines.join("").contains(text),
            "{text}: {:?}",
            partial.lines
        );
    }
    let gap = run(
        &mut db,
        json!({"at":90,"devices":[drive(),other],"gaps":["denied"]}),
    )?;
    assert_eq!((gap.outcome, gap.run), (Outcome::Partial, Some(3)));
    assert!(gap.lines.join("").contains("日志覆盖缺口"));
    assert!(gap.lines.join("").contains("denied"));
    let no_run = control::check(&mut db, |_| Ok(()), |_| Ok(())).unwrap_err();
    assert!(no_run.to_string().contains("未生成新的运行记录"));
    let invalid = control::check(&mut db, |_| bail!("cannot commit"), |_| Ok(())).unwrap_err();
    assert!(invalid.to_string().contains("cannot commit"));
    Ok(())
}

#[test]
fn distinguishes_partial_scan_and_total_scan_failure_with_committed_diagnostics() -> Result<()> {
    let mut db = db::open(Path::new(":memory:"))?;
    let partial = run(
        &mut db,
        json!({"at":0,"devices":[drive()],"scan":{
            "stdout":json!({"devices":[{"name":"A","type":"sat"}]}).to_string(),
            "stderr":"bridge error","exit":2
        }}),
    )?;
    assert_eq!((partial.outcome, partial.run), (Outcome::Partial, Some(1)));
    assert!(partial.lines.join("").contains("bridge error"));
    let failure = run(
        &mut db,
        json!({"at":30,"devices":[],"scan":{
            "stdout":"broken","stderr":"no permission","exit":1
        }}),
    )?;
    assert_eq!((failure.outcome, failure.run), (Outcome::Failed, Some(2)));
    assert!(failure.lines.join("").contains("no permission"));
    let empty = run(&mut db, json!({"at":60,"devices":[]}))?;
    assert_eq!((empty.outcome, empty.run), (Outcome::Failed, Some(3)));
    Ok(())
}

#[test]
fn undelivered_notifications_remain_pending_and_can_be_flushed() -> Result<()> {
    let mut db = db::open(Path::new(":memory:"))?;
    let mut hot = drive();
    hot["raw"]["temperature"]["op_limit_max"] = json!(25);
    let fixture: Replay = serde_json::from_value(json!({"at":5,"devices":[hot]}))?;
    let reply = control::check(
        &mut db,
        |db| engine::check(db, &Config::default(), "manual", Some(&fixture)),
        |_| bail!("no session"),
    )?;
    assert_eq!((reply.outcome, reply.run), (Outcome::Partial, Some(1)));
    assert!(reply.lines[0].contains("采集完成"));
    assert!(reply.lines[1].contains("本次投递通知 0 条，待投递 1 条"));
    assert!(reply.lines.join("").contains("no session"));
    let blocked = control::flush(&db, |_| bail!("no session"))?;
    assert_eq!(blocked.outcome, Outcome::Failed);
    assert!(blocked.lines.join("").contains("待投递 1"));
    let sent = control::flush(&db, |_| Ok(()))?;
    assert_eq!(sent.outcome, Outcome::Done);
    assert!(sent.lines.join("").contains("本次补发 1 条，待投递 0 条"));
    Ok(())
}

#[test]
fn distinguishes_standby_from_partial_and_total_failure() -> Result<()> {
    let mut db = db::open(Path::new(":memory:"))?;
    let mut a = drive();
    a["exit"] = json!(3);
    a["raw"]["power_mode"] = json!("STANDBY");
    let standby = run(&mut db, json!({"at":0,"devices":[a]}))?;
    assert_eq!(standby.outcome, Outcome::Partial);
    assert!(standby.lines[0].contains("休眠跳过"));
    let mut b = drive();
    b["path"] = json!("B");
    b["raw"]["serial_number"] = json!("B");
    b["timeout"] = json!(true);
    let mixed = run(&mut db, json!({"at":30,"devices":[a,b]}))?;
    assert_eq!(mixed.outcome, Outcome::Partial);
    assert!(mixed.lines[0].contains("采集部分失败"));
    a["timeout"] = json!(true);
    let failed = run(&mut db, json!({"at":60,"devices":[a,b]}))?;
    assert_eq!(failed.outcome, Outcome::Failed);
    assert!(failed.lines[0].contains("采集失败"));
    b["timeout"] = json!(false);
    a["timeout"] = json!(false);
    let some = run(&mut db, json!({"at":90,"devices":[a,b]}))?;
    assert_eq!(some.outcome, Outcome::Partial);
    assert!(some.lines[0].contains("部分盘休眠跳过"));
    Ok(())
}

#[test]
fn one_batch_does_not_claim_to_have_delivered_the_entire_queue() -> Result<()> {
    let db = db::open(Path::new(":memory:"))?;
    for i in 0..21 {
        diskdelta::alerts::enqueue(&db, i, None, None, "fixture")?;
    }
    let sent = control::flush(&db, |_| Ok(()))?;
    assert_eq!(sent.outcome, Outcome::Partial);
    assert!(sent.lines.join("").contains("本次补发 20 条，待投递 1 条"));
    Ok(())
}

#[cfg(windows)]
#[test]
fn scheduled_flush_waits_for_the_current_writer_then_reopens_the_queue() -> Result<()> {
    // The protected path check intentionally rejects live writes in a
    // user-owned temp folder when running as an elevated test runner.
    if diskdelta::schedule::is_windows_admin()? {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let writer = fs::File::create(dir.join("diskdelta.lock"))?;
    writer.lock()?;
    let mut flush = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--data-dir")
        .arg(dir)
        .arg("flush")
        .spawn()?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(flush.try_wait()?.is_none());
    assert!(!dir.join("diskdelta.sqlite").exists());
    drop(writer);
    assert!(flush.wait()?.success());
    assert!(dir.join("diskdelta.sqlite").exists());
    Ok(())
}

#[test]
fn closing_the_desktop_reply_pipe_does_not_crash_the_paired_cli() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("目录 with spaces");
    // The GUI owns the read end and can disappear between spawn and reply.
    // An empty queue exercises the same reply path without touching a session.
    let (read, write) = std::io::pipe()?;
    drop(read);
    let output = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--data-dir")
        .arg(&dir)
        .args(["desktop", VERSION, "flush"])
        .stdout(write)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    #[cfg(windows)]
    if diskdelta::schedule::is_windows_admin()? {
        // The target does not exist. A privileged caller cannot create an
        // arbitrary directory through the desktop protocol.
        assert!(!dir.exists());
        assert_eq!(desktop(&dir, &[VERSION, "flush"]).outcome, Outcome::Failed);
        return Ok(());
    }
    assert!(dir.join("diskdelta.sqlite").is_file());
    assert_eq!(desktop(&dir, &[VERSION, "flush"]).outcome, Outcome::Done);
    Ok(())
}

#[test]
fn an_inflight_check_commits_once_after_the_window_disconnects() -> Result<()> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("检查中 断开");
    fs::create_dir(&dir)?;
    let fixture = dir.join("输入.json");
    fs::write(&fixture, include_str!("../examples/check-2.json"))?;
    // Hold the writer behind the same SQLite boundary as a concurrent reader.
    // The real check executable runs only against a replay, with no OS calls.
    let db = db::open(&dir.join("replay.sqlite"))?;
    db.execute_batch("BEGIN EXCLUSIVE")?;
    let mut check = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--data-dir")
        .arg(&dir)
        .args(["--offline", "check", "--replay"])
        .arg(fixture)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.join("replay.lock").exists() && Instant::now() < deadline {
        if check.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let started = dir.join("replay.lock").exists() && check.try_wait()?.is_none();
    drop(check.stdout.take());
    db.execute_batch("COMMIT")?;
    assert!(check.wait()?.success() && started);
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM snapshots WHERE valid", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    assert!(!dir.join("diskdelta.sqlite").exists());
    Ok(())
}
