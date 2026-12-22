//! Offline-only checks shared by the CLI and desktop. Never invoke a real
//! collector, scheduler or notification backend.
use anyhow::Result;
use diskdelta::{
    db,
    model::{Metric, Reading, State, local},
    query::{self, Snapshot},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
    time::Instant,
};

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_diskdelta"))
        .arg("--offline")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .output()
        .unwrap()
}

fn text(dir: &Path, args: &[&str]) -> String {
    let out = cli(dir, args);
    assert!(
        out.status.success(),
        "{args:?}  {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn fixture(dir: &Path, input: Value, success: bool) {
    let file = dir.join("input.json");
    fs::write(&file, input.to_string()).unwrap();
    let out = cli(dir, &["check", "--replay", file.to_str().unwrap()]);
    assert_eq!(
        out.status.success(),
        success,
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn sample() -> Value {
    serde_json::from_str(include_str!("../examples/check-1.json")).unwrap()
}

#[test]
fn snapshots_across_missing_fields_show_risk_without_claiming_new_errors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (at, errors) in [(100, Some(0)), (200, None), (300, None), (400, Some(27))] {
        let mut input = sample();
        input["at"] = json!(at);
        let metrics = &mut input["devices"][0]["raw"]["nvme_smart_health_information_log"];
        if let Some(value) = errors {
            metrics["media_errors"] = json!(value);
        } else {
            metrics.as_object_mut().unwrap().remove("media_errors");
        }
        fixture(dir.path(), input, true);
    }
    let db = query::open(dir.path(), true)?;
    let samples = query::history(&db, Some(1), 0, 4)?;
    let points = query::trend(&samples, "media_errors");
    assert_eq!(points[1].break_reason, Some("字段缺失"));
    assert_eq!(points[3].break_reason, Some("前次缺少有效值"));
    let view = query::compare(&db, 1, Some(1), Some(4), false, false)?;
    let row = view.rows.iter().find(|r| r.key == "media_errors").unwrap();
    assert_eq!(row.delta, "+27");
    for part in ["字段缺失", "计数上升", "无法确定期间增量"] {
        assert!(row.reason.contains(part), "{}", row.reason);
    }
    assert!(!row.reason.contains("新增"));
    let result = text(
        dir.path(),
        &["diff", "--disk", "1", "--from", "1", "--to", "4"],
    );
    assert!(result.contains(&row.to_string()));
    Ok(())
}

#[test]
fn unconfirmed_timeout_breaks_the_trend_but_does_not_claim_the_snapshot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (at, errors) in [(100, Some(1)), (200, None), (300, Some(5)), (400, Some(6))] {
        let mut input = sample();
        input["at"] = json!(at);
        let device = &mut input["devices"][0];
        if let Some(value) = errors {
            device["raw"]["nvme_smart_health_information_log"]["media_errors"] = json!(value);
        } else {
            device["raw"] = json!("");
            device["timeout"] = json!(true);
        }
        fixture(dir.path(), input, true);
    }
    let db = query::open(dir.path(), true)?;
    let points = query::trend(&query::history(&db, Some(1), 0, 5)?, "media_errors");
    assert_eq!(points.len(), 3);
    assert_eq!(query::history(&db, None, 0, 5)?[0].id, 2);
    assert!(
        points[1]
            .break_reason
            .is_some_and(|s| s.contains("覆盖缺口"))
    );
    assert_eq!(points[2].break_reason, None);
    let view = query::compare(&db, 1, Some(1), Some(3), false, false)?;
    let row = view.rows.iter().find(|r| r.key == "media_errors").unwrap();
    assert_eq!(row.delta, "+4");
    assert!(row.reason.contains("覆盖缺口") && row.reason.contains("计数上升"));
    assert!(!row.reason.contains("新增"));
    Ok(())
}

#[test]
fn missing_old_or_busy_databases_are_not_created_upgraded_or_replaced() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let missing = root.join("absent");
    assert!(
        query::open(&missing, false)
            .unwrap_err()
            .to_string()
            .contains("暂无数据")
    );
    assert!(!missing.exists());
    let file = root.join("diskdelta.sqlite");
    let replay = root.join("replay.sqlite");
    let old = Connection::open(&file)?;
    old.pragma_update(None, "user_version", 5)?;
    drop(old);
    let original = fs::read(&file)?;
    assert!(
        query::open(root, false)
            .unwrap_err()
            .to_string()
            .contains("版本不兼容")
    );
    assert_eq!(fs::read(&file)?, original);
    assert!(query::open(root, true).is_err());
    assert!(!replay.exists());
    let writer = db::open(&replay)?;
    let reader = query::open(root, true)?;
    assert!(query::overview(&reader)?.last.is_none());
    assert!(reader.execute("DELETE FROM runs", []).is_err());
    writer.execute_batch("BEGIN EXCLUSIVE")?;
    assert!(
        query::open(root, true)
            .unwrap_err()
            .to_string()
            .contains("数据库忙")
    );
    writer.execute_batch("ROLLBACK")?;
    assert_eq!(fs::read(&file)?, original);
    Ok(())
}

#[cfg(unix)]
#[test]
fn unreadable_database_returns_an_access_error() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let file = root.path().join("diskdelta.sqlite");
    drop(db::open(&file)?);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000))?;
    // A privileged test user may retain read access despite Unix mode 000.
    if fs::File::open(&file).is_err() {
        let error = query::open(root.path(), false).unwrap_err();
        assert!(format!("{error:#}").contains("权限不足"));
    }
    Ok(())
}

#[test]
fn sample_views_and_cli_agree_without_writes_or_config_dependency() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for i in 1..=3 {
        let path = format!("{}/examples/check-{i}.json", env!("CARGO_MANIFEST_DIR"));
        text(root, &["check", "--replay", &path]);
    }
    let path = root.join("replay.sqlite");
    fs::write(root.join("config.toml"), "not valid [toml")?;
    let before = fs::read(&path)?;
    let db = query::open(root, true)?;
    let home = query::overview(&db)?;
    assert_eq!(home.last.unwrap().id, 3);
    assert!(home.pending > 0);
    let d = &home.disks[0];
    assert!(d.disk.watch && d.present && d.alert.as_deref().unwrap().contains("备份"));
    assert_eq!(d.valid.as_ref().unwrap().id, d.latest.id);
    let status = text(root, &["status"]);
    assert!(status.contains(&d.disk.identity.label()) && status.contains(&local(d.disk.due)));
    let history = query::history(&db, Some(1), 0, 10)?;
    assert_eq!(history.len(), 3);
    let output = text(root, &["history", "--disk", "1"]);
    for s in &history {
        assert!(
            output.contains(&s.reason) && output.contains(&local(s.at)) && output.contains(&s.rule)
        );
    }
    for note in ["0.5 次/小时", "2 次/小时", "增长加快"] {
        assert!(history[0].reason.contains(note));
    }
    let trend = query::trend(&history, "media_errors");
    assert_eq!(
        trend.iter().map(|p| p.value).collect::<Vec<_>>(),
        [Some(0), Some(3), Some(5)]
    );
    assert_eq!(
        (trend[1].at - trend[0].at, trend[2].at - trend[1].at),
        (21600, 3600)
    );
    assert!(trend.iter().all(|p| p.break_reason.is_none()));
    assert_eq!(query::run_snapshots(&db, 3)?[0].id, 3);
    for flag in ["", "--changed-only", "--abnormal-only"] {
        let mut args = vec!["diff", "--disk", "1"];
        if !flag.is_empty() {
            args.push(flag)
        }
        let cli = text(root, &args);
        let view = query::compare(
            &db,
            1,
            None,
            None,
            flag == "--changed-only",
            flag == "--abnormal-only",
        )?;
        assert_eq!((view.from.id, view.to.id), (2, 3));
        assert!(view.rows.iter().all(|row| cli.contains(&row.to_string())));
        assert!(
            view.rows
                .iter()
                .any(|row| row.key == "media_errors" && row.delta == "+2")
        );
    }
    let errors = query::events(&db, Some(1), 0, 25)?;
    assert_eq!(errors.len(), 2);
    assert!(
        errors
            .iter()
            .all(|e| e.run == 3 && e.found_at.is_some_and(|t| t > e.at) && e.kind == "Timeout")
    );
    let host = query::events(&db, None, 0, 25)?;
    assert!(host.iter().any(|e| e.kind == "Reset" && e.disk.is_none()));
    assert_eq!(query::raw(&db, 3)?.stdout, text(root, &["raw", "3"]));
    assert_eq!(fs::read(&path)?, before);
    assert!(!root.join("diskdelta.sqlite").exists());
    Ok(())
}

#[test]
fn unconfirmed_evidence_remains_searchable_after_recovery_and_a_later_timeout() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut unknown = sample();
    unknown["devices"][0]["raw"]["serial_number"] = Value::Null;
    unknown["gaps"] = json!(["日志轮转"]);
    fixture(root, unknown, true);
    let mut healthy = sample();
    healthy["at"] = json!(1767225800);
    fixture(root, healthy.clone(), true);
    healthy["at"] = json!(1767225900);
    healthy["devices"][0]["timeout"] = json!(true);
    healthy["devices"][0]["raw"]["nvme_smart_health_information_log"]["media_errors"] = json!(100);
    fixture(root, healthy, true);
    let db = query::open(root, true)?;
    let home = query::overview(&db)?;
    assert_eq!(home.slots[0].snapshot.disk, Some(1));
    assert_eq!(home.disks[0].latest.reading.state, State::Timeout);
    assert_eq!(home.disks[0].valid.as_ref().unwrap().at, 1767225800);
    let lost = query::history(&db, None, 0, 20)?;
    assert_eq!(lost.len(), 1);
    assert!(lost[0].disk.is_none());
    let unknown = text(root, &["unconfirmed"]);
    assert!(
        unknown.contains("#1 ") && unknown.contains("/dev/example") && !unknown.contains("#2 ")
    );
    assert_eq!(
        query::raw(&db, lost[0].id)?.stdout,
        text(root, &["raw", "1"])
    );
    assert_eq!(query::gaps(&db, 0, 1)?[0].id, 1);
    assert!(query::compare(&db, 1, Some(1), Some(2), false, false).is_err());
    assert!(query::compare(&db, 1, None, None, false, false).is_err());
    let diff = query::compare(&db, 1, Some(2), Some(3), false, false)?;
    assert!(
        diff.rows
            .iter()
            .all(|r| r.delta == "未知" && r.new == "未知")
    );
    let points = query::trend(&query::history(&db, Some(1), 0, 25)?, "media_errors");
    assert_eq!(points[1].value, None);
    assert_eq!(points[1].break_reason, Some("采集无效"));
    Ok(())
}

#[test]
fn failed_scans_retain_original_streams_exit_and_timeout_without_losing_the_slot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fixture(root, sample(), true);
    let db = query::open(root, true)?;
    for (idx, (stdout, stderr, exit, timeout)) in [
        ("{broken", "parse error", 0, false),
        (r#"{"devices":[]}"#, "denied", 2, false),
        ("{partial", "waiting", -1, true),
    ]
    .into_iter()
    .enumerate()
    {
        fixture(
            root,
            json!({"at":1767225800,"devices":[],"scan":{
            "stdout":stdout,"stderr":stderr,"exit":exit,"timeout":timeout}}),
            false,
        );
        let id = idx as i64 + 2;
        let s = query::scan(&db, id)?;
        assert_eq!(s.stdout, stdout);
        assert_eq!(s.stderr, stderr);
        assert_eq!((s.exit, s.timeout), (Some(exit), timeout));
        assert!(!s.run.problem.is_empty());
        let output = text(root, &["scan", &id.to_string()]);
        assert!(output.contains(stdout) && output.contains(stderr));
        assert!(query::run_snapshots(&db, id)?.is_empty());
        assert!(query::overview(&db)?.disks[0].present);
    }
    let mut partial = sample();
    partial["scan"] = json!({"stdout":r#"{"devices":[{"name":"/dev/example","type":"nvme"}]}"#,"exit":2,"stderr":"scan warning"});
    fixture(root, partial, true);
    assert_eq!(query::run_snapshots(&db, 5)?.len(), 1);
    assert_eq!(query::scans(&db, 0, 25)?.len(), 4);
    assert!(text(root, &["scan"]).contains("scan warning"));
    Ok(())
}

#[test]
fn series_discontinuities_are_explicit_and_do_not_hide_drops_in_current_values() {
    let mut series = vec![];
    for (id, at, v, unit) in [
        (1, 10, 12, "count"),
        (2, 20, 0, "count"),
        (3, 15, 1, "count"),
        (4, 25, 0, "sectors"),
        (5, 30, 0, ""),
        (6, 40, 1, "count"),
    ] {
        let mut reading = Reading {
            state: State::Read,
            ..Default::default()
        };
        reading.metrics.insert(
            "health_passed".into(),
            Metric {
                value: 1,
                unit: "bool".into(),
            },
        );
        for key in ["media_errors", "pending"] {
            if !unit.is_empty() {
                reading.metrics.insert(
                    key.into(),
                    Metric {
                        value: v,
                        unit: unit.into(),
                    },
                );
            }
        }
        series.insert(
            0,
            Snapshot {
                id,
                at,
                disk: Some(1),
                valid: true,
                reading,
                ..Default::default()
            },
        );
    }
    let points = query::trend(&series, "media_errors");
    assert_eq!(
        points.iter().map(|p| p.break_reason).collect::<Vec<_>>(),
        [
            None,
            Some("计数器重置"),
            Some("时间未前进"),
            Some("单位变化"),
            Some("字段缺失"),
            Some("前次缺少有效值")
        ]
    );
    assert_eq!(points[4].value, None);
    assert_eq!(query::trend(&series, "pending")[1].break_reason, None);
}

#[test]
fn ten_thousand_snapshots_keep_reads_paged_and_release_the_writer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fixture(root, sample(), true);
    let file = root.join("replay.sqlite");
    let writer = Connection::open(&file)?;
    writer.busy_timeout(std::time::Duration::ZERO)?;
    // Deliberately invalid TEXT for raw proves these views don't decode it.
    writer.execute_batch("WITH RECURSIVE n(v) AS (VALUES(2) UNION ALL SELECT v+1 FROM n WHERE v<10000)
        INSERT INTO snapshots(run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
        SELECT run,disk,at+v,path,kind,zeroblob(8),'',0,reading,valid,rule,reason FROM snapshots,n WHERE id=1;
        UPDATE slots SET last_snapshot=10000")?;
    let t = Instant::now();
    let db = query::open(root, true)?;
    let home = query::overview(&db)?;
    let page = query::history(&db, Some(1), 0, 25)?;
    let first = t.elapsed();
    let start = Instant::now();
    let end = query::history(&db, Some(1), 9975, 25)?;
    eprintln!(
        "10000 snapshots, overview + first page {first:?}, last page {:?}",
        start.elapsed()
    );
    assert_eq!(home.disks[0].latest.id, 10000);
    assert_eq!((page[0].id, end[24].id), (10000, 1));
    assert!(query::history(&db, Some(1), 0, 501).is_err());
    assert!(query::raw(&db, 10000).is_err());
    writer.execute_batch("BEGIN EXCLUSIVE; UPDATE disks SET due=9001; COMMIT")?;
    assert_eq!(query::overview(&db)?.disks[0].disk.due, 9001);
    Ok(())
}

#[test]
fn oversized_scan_is_marked_and_cannot_be_mistaken_for_a_complete_reply() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut writer = db::open(&root.join("replay.sqlite"))?;
    let mut out = r#"{"smartctl":{"exit_status":0}}"#.to_owned();
    const LIMIT: usize = 8 * 1024 * 1024;
    // A parseable prefix by itself must not turn into "no devices".
    out.push_str(&" ".repeat(LIMIT - out.len() - 1));
    out.push_str("设备");
    let replay: diskdelta::collect::Replay = serde_json::from_value(json!({
        "at":42, "devices":[], "scan":{"stdout":out,"stderr":"captured alongside stdout"}
    }))?;
    assert!(
        diskdelta::engine::check(&mut writer, &Default::default(), "manual", Some(&replay))
            .is_err()
    );
    let reader = query::open(root, true)?;
    let s = query::scan(&reader, 1)?;
    assert!(s.stderr.contains("captured alongside stdout"));
    assert!(s.stderr.contains("已截断") && s.run.problem.contains("8 MiB"));
    assert_eq!(s.stdout.len(), LIMIT - 1);
    assert!(query::run_snapshots(&reader, 1)?.is_empty());
    Ok(())
}

#[test]
fn diagnostics_do_not_expand_history_or_hide_the_original_error() -> Result<()> {
    let root = tempfile::tempdir()?;
    let diagnostic = format!("{} permission denied", "错误 ".repeat(4000));
    fixture(
        root.path(),
        json!({"at":21,"devices":[{"path":"a","raw":{},"stderr":diagnostic,"exit":2}]}),
        true,
    );
    let reader = query::open(root.path(), true)?;
    let snapshot = query::snapshot(&reader, 1)?;
    assert_eq!(snapshot.reading.state, State::Denied);
    assert!(snapshot.reading.detail.chars().count() < 550);
    assert_eq!(query::raw(&reader, 1)?.stderr, diagnostic);
    Ok(())
}

#[test]
fn changed_only_hides_unchanged_warnings_in_both_clients() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut fixture_value = sample();
    for (at, bits) in [(100, 4), (200, 4), (300, 8)] {
        fixture_value["at"] = json!(at);
        fixture_value["devices"][0]["raw"]["nvme_smart_health_information_log"]["critical_warning"] =
            json!(bits);
        fixture(dir.path(), fixture_value.clone(), true);
    }
    let db = query::open(dir.path(), true)?;
    for (a, b, show) in [(1, 2, false), (2, 3, true)] {
        let view = query::compare(&db, 1, Some(a), Some(b), true, false)?;
        assert_eq!(view.show_warnings, show);
        let cli = text(
            dir.path(),
            &[
                "diff",
                "--disk",
                "1",
                "--from",
                &a.to_string(),
                "--to",
                &b.to_string(),
                "--changed-only",
            ],
        );
        assert_eq!(cli.contains("健康警告"), show);
    }
    assert!(query::compare(&db, 1, Some(1), Some(2), false, false)?.show_warnings);
    Ok(())
}

#[test]
fn event_discovery_uses_log_completion_and_keeps_legacy_times_unknown() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = db::open(&dir.path().join("replay.sqlite"))?;
    db.execute_batch(
        "INSERT INTO runs(at,trigger,scan,problem,log_at) VALUES
        (100,'manual','','',NULL), (150,'manual','','',240), (240,'manual','','',260);
        INSERT INTO events(source,event_key,at,kind,summary,run) VALUES
        ('test','legacy',120,'Io','',1), ('test','during',180,'Timeout','',2),
        ('test','skew',270,'Io','',3)",
    )?;
    let events = query::events(&db, None, 0, 10)?;
    assert!(events[0].discovery().contains("时钟"));
    assert_eq!(events[1].found_at, Some(240));
    assert!(events[1].discovery().contains(&local(240)));
    assert!(events[2].found_at.is_none());
    let output = text(dir.path(), &["events"]);
    for e in events {
        assert!(output.contains(&e.discovery()));
    }
    Ok(())
}

#[test]
fn many_disks_and_old_paths_keep_recent_removals_and_history_accessible() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fixture(root, sample(), true);
    let writer = Connection::open(root.join("replay.sqlite"))?;
    writer.execute_batch("BEGIN;
        WITH RECURSIVE n(v) AS (VALUES(2) UNION ALL SELECT v+1 FROM n WHERE v<256)
        INSERT INTO disks(id,identity,due) SELECT v,json_object('hardware','id-'||v),0 FROM n;
        INSERT INTO snapshots(run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
        SELECT 1,d.id,s.at,'slot-'||d.id,s.kind,zeroblob(8),'',0,s.reading,1,s.rule,'' FROM snapshots s,disks d WHERE s.id=1 AND d.id>1;
        INSERT INTO slots(path,kind,present,last_disk,last_snapshot)
        SELECT path,kind,disk<=16,disk,id FROM snapshots WHERE id>1;
        WITH RECURSIVE n(v) AS (VALUES(1) UNION ALL SELECT v+1 FROM n WHERE v<10000)
        INSERT INTO snapshots(run,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
        SELECT 1,10,'removed-'||v,'sat',zeroblob(8),'',0,reading,0,rule,'removed' FROM snapshots,n WHERE id=1;
        INSERT INTO slots(path,kind,present,last_snapshot)
        SELECT path,kind,0,id FROM snapshots WHERE disk IS NULL;
        INSERT INTO runs(at,trigger,scan,problem) VALUES(100,'manual','','');
        UPDATE snapshots SET run=2 WHERE id=257;
        COMMIT")?;
    let db = query::open(root, true)?;
    let t = Instant::now();
    let home = query::overview(&db)?;
    eprintln!("256 disks, 10000 old slots, overview {:?}", t.elapsed());
    assert_eq!(home.disks.len(), 256);
    assert_eq!(home.disks.iter().filter(|d| d.present).count(), 16);
    assert_eq!(home.slots.len(), 17);
    assert!(
        home.slots
            .iter()
            .any(|s| !s.present && s.snapshot.id == 257)
    );
    assert_eq!(query::history(&db, None, 9975, 25)?.len(), 25);
    Ok(())
}

#[test]
fn abnormal_view_includes_an_intervening_reset_even_if_endpoints_match() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (at, n) in [(100, 0), (200, 27), (300, 0), (400, 0)] {
        let mut input = sample();
        input["at"] = json!(at);
        let m = &mut input["devices"][0]["raw"]["nvme_smart_health_information_log"];
        m["media_errors"] = json!(n);
        m["unsafe_shutdowns"] = json!(n);
        fixture(dir.path(), input, true);
    }
    let db = query::open(dir.path(), true)?;
    let diff =
        |a, b, changed, abnormal| query::compare(&db, 1, Some(a), Some(b), changed, abnormal);
    let all = diff(1, 3, false, false)?;
    let expected = all.rows.iter().find(|r| r.key == "media_errors").unwrap();
    assert_eq!(expected.delta, "+0");
    assert!(expected.reason.contains("重置"));
    let bad = diff(1, 3, false, true)?;
    assert_eq!(bad.rows.len(), 1);
    assert_eq!(bad.rows[0].to_string(), expected.to_string());
    assert!(
        text(
            dir.path(),
            &[
                "diff",
                "--disk",
                "1",
                "--from",
                "1",
                "--to",
                "3",
                "--abnormal-only"
            ]
        )
        .contains(&expected.to_string())
    );
    assert!(diff(1, 3, true, false)?.rows.is_empty());
    assert!(diff(3, 1, false, true)?.rows.is_empty());
    assert!(diff(3, 4, false, true)?.rows.is_empty());
    Ok(())
}

#[test]
fn notifications_distinguish_duplicate_labels_after_a_path_swap() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (at, paths, bits) in [(100, ["a", "b"], 8), (200, ["b", "a"], 12)] {
        let mut input = sample();
        input["at"] = json!(at);
        let devices: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let mut device = input["devices"][0].clone();
                device["path"] = json!(path);
                device["raw"]["wwn"] = json!({"naa":5,"oui":123,"id":i+10});
                device["raw"]["nvme_smart_health_information_log"]["critical_warning"] =
                    json!(bits);
                device["exit"] = json!(4);
                device
            })
            .collect();
        input["devices"] = json!(devices);
        fixture(dir.path(), input, true);
    }
    let db = query::open(dir.path(), true)?;
    let mut rows = db.prepare("SELECT disk,body FROM notifications ORDER BY id")?;
    let notices = rows
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(notices.len(), 6);
    for (disk, body) in notices {
        assert!(body.starts_with(&format!("盘 {disk}  ")), "{body}");
        assert!(body.contains("DEMO-A"));
    }
    Ok(())
}

#[test]
fn event_and_correction_keep_the_disk_id_but_unknown_paths_do_not_claim_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let event = |kind: &str, at| json!({"source":"test","kind":kind,"at":at,"key":format!("e{at}"),"hint":"/dev/example","summary":kind});
    for (at, events) in [
        (100, vec![]),
        (200, vec![event("timeout", 120), event("timeout", 150)]),
        (300, vec![event("disconnect", 135)]),
    ] {
        let mut input = sample();
        input["at"] = json!(at);
        input["events"] = json!(events);
        fixture(dir.path(), input, true);
    }
    fixture(
        dir.path(),
        json!({"at":400,"devices":[{"path":"unknown","kind":"nvme","exit":3,"stderr":"permission denied","raw":{}}]}),
        true,
    );
    let db = query::open(dir.path(), true)?;
    let mut stmt = db.prepare("SELECT body FROM notifications ORDER BY id")?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        rows[0].starts_with("盘 1  ") && rows[0].contains("超时"),
        "{rows:?}"
    );
    assert!(
        rows[1].starts_with("盘 1  ") && rows[1].contains("更正"),
        "{rows:?}"
    );
    assert!(
        !rows[2].starts_with("盘 ") && rows[2].contains("unknown") && rows[2].contains("待确认"),
        "{rows:?}"
    );
    Ok(())
}
