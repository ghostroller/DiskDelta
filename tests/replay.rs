use rusqlite::Connection;
use serde_json::{Value, json};
use std::process::{Command, Output};
use tempfile::TempDir;

struct Lab(TempDir);
impl Lab {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_diskdelta"));
        cmd.arg("--data-dir").arg(self.0.path()).arg("--offline");
        cmd
    }
    fn run(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    fn input(&self, fixture: Value, args: &[&str]) -> Output {
        let file = self.0.path().join("sample.json");
        std::fs::write(&file, fixture.to_string()).unwrap();
        let out = self
            .command()
            .args(["check", "--replay"])
            .arg(file)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn check(&self, at: i64, devices: Vec<Value>) -> String {
        let out = self.input(json!({"at":at,"devices":devices}), &[]);
        String::from_utf8(out.stderr).unwrap()
    }
    fn db(&self) -> Connection {
        Connection::open(self.0.path().join("replay.sqlite")).unwrap()
    }
    fn query<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        self.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

fn drive(path: &str, serial: &str, errors: u64) -> Value {
    json!({"path":path,"kind":"nvme","raw":{"model_name":"D","serial_number":serial,
        "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
        "nvme_smart_health_information_log":{"critical_warning":0,"media_errors":errors}}})
}

#[test]
fn same_model_swaps_then_replacement_gets_fresh_baseline() {
    let l = Lab::new();
    assert!(
        l.check(0, vec![drive("a", "A", 0), drive("b", "B", 0)])
            .is_empty()
    );
    l.check(100, vec![drive("a", "B", 0), drive("b", "A", 0)]);
    l.check(200, vec![drive("a", "C", 0), drive("b", "A", 0)]);
    assert_eq!(
        l.query::<String>(
            "SELECT group_concat(disk) FROM (SELECT disk FROM snapshots ORDER BY id)"
        ),
        "1,2,2,1,3,1"
    );
    assert!(l.run(&["status"]).contains("盘 3"));
    assert_eq!(
        serde_json::from_str::<Value>(&l.run(&["raw", "3"])).unwrap()["serial_number"],
        "B"
    );
    assert!(!l.0.path().join("diskdelta.sqlite").exists());
}

#[test]
fn no_merging_ambiguous_or_conflicting_keys() {
    let l = Lab::new();
    let mut a = drive("a", "A", 0);
    a["raw"]["wwn"] = json!({"naa":5,"oui":123,"id":99});
    l.check(0, vec![a.clone()]);
    a["raw"]["serial_number"] = json!("B");
    assert!(l.check(60, vec![a]).contains("待确认"));
    l.check(120, vec![drive("a", "A", 0), drive("b", "A", 0)]);
    let mut unknown = drive("a", "A", 1);
    unknown["raw"]["serial_number"] = Value::Null;
    l.check(180, vec![unknown]);
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM snapshots"), 1);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE disk IS NULL AND valid=1"),
        4
    );
}

#[test]
fn usb_failure_does_not_hide_nvme_critical_warning() {
    let l = Lab::new();
    let mut n = drive("n", "N", 0);
    n["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(4);
    let out = l.check(
        0,
        vec![
            json!({"path":"usb","raw":{},"exit":2,"stderr":"Unknown USB bridge"}),
            n,
        ],
    );
    assert!(
        out.contains("设备不支持") && out.contains("可靠性下降"),
        "{out}"
    );
    assert_eq!(l.query::<i64>("SELECT sum(valid) FROM snapshots"), 1);
}

#[test]
fn no_false_growth_for_preexisting_reallocations() {
    let l = Lab::new();
    let ata = json!({"path":"a","kind":"sat","raw":{"model_name":"D","serial_number":"A",
      "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
      "ata_smart_attributes":{"table":[{"id":5,"name":"Reallocated_Sector_Ct","raw":{"value":3}}]}}});
    for at in [0, 21600] {
        assert!(l.check(at, vec![ata.clone()]).is_empty())
    }
    let history = l.run(&["history", "--disk", "1"]);
    assert_eq!(history.matches("历史存量").count(), 2);
    assert!(!history.contains("新增介质"));
    assert!(
        !l.run(&["diff", "--disk", "1", "--changed-only"])
            .contains("reallocated")
    );
}

#[test]
fn rates_failure_preserves_valid_baseline_and_reset_breaks_segment() {
    let l = Lab::new();
    l.check(0, vec![drive("a", "A", 0)]);
    l.check(21600, vec![drive("a", "A", 3)]);
    let out = l.check(25200, vec![drive("a", "A", 5)]);
    assert!(out.contains("增长加快") && out.contains("0.5 次/小时") && out.contains("2 次/小时"));
    let mut failed = drive("a", "A", 0);
    failed["timeout"] = json!(true);
    failed["raw"]["nvme_smart_health_information_log"] = Value::Null;
    l.check(26000, vec![failed]);
    assert!(
        l.run(&["diff", "--disk", "1", "--abnormal-only"])
            .contains("3\t5\t+2")
    );
    assert!(
        l.run(&["diff", "--disk", "1", "--from", "2", "--to", "4"])
            .contains("3\t未知\t未知")
    );
    assert!(l.check(28800, vec![drive("a", "A", 12)]).contains("5 → 12"));
    l.check(32400, vec![drive("a", "A", 0)]);
    assert!(l.run(&["history", "--disk", "1"]).contains("不能认定修复"));
    assert!(
        !l.check(36000, vec![drive("a", "A", 1)])
            .contains("增长加快")
    );
}

#[test]
fn a_failed_read_interrupts_rates_without_losing_the_counter_baseline() {
    let l = Lab::new();
    let both = |n| vec![drive("a", "A", n), drive("b", "B", n)];
    l.check(0, both(0));
    l.check(21600, both(3));
    let mut next = both(4);
    next[0]["timeout"] = json!(true);
    l.check(23000, next);
    l.check(25200, both(5));
    let note = l.query::<String>("SELECT reason FROM snapshots WHERE disk=1 AND run=4");
    for expected in ["3 → 5", "+2", "计数上升", "采集无效"] {
        assert!(note.contains(expected), "{note}");
    }
    assert!(!note.contains("次/小时") && !note.contains("增长加快"));
    let diff = l.run(&["diff", "--disk", "1"]);
    assert!(diff.contains("采集无效") && diff.contains("+2") && diff.contains("计数上升"));
    l.check(27000, both(7));
    let a = l.query::<String>("SELECT reason FROM snapshots WHERE disk=1 AND run=5");
    let b = l.query::<String>("SELECT reason FROM snapshots WHERE disk=2 AND run=5");
    assert!(a.contains("4 次/小时") && !a.contains("增长加快"), "{a}");
    assert!(b.contains("增长加快"), "{b}");
    l.check(27900, both(9));
    let a = l.query::<String>("SELECT reason FROM snapshots WHERE disk=1 AND run=6");
    assert!(
        a.contains("增长加快") && a.contains("4 次/小时") && a.contains("8 次/小时"),
        "{a}"
    );
}

#[test]
fn recovered_media_errors_warn_without_bridging_the_missing_field() {
    for skipped in [1, 4] {
        let lab = Lab::new();
        lab.check(0, vec![drive("a", "A", 0)]);
        let mut incomplete = drive("a", "A", 0);
        incomplete["raw"]["nvme_smart_health_information_log"]
            .as_object_mut()
            .unwrap()
            .remove("media_errors");
        for i in 1..=skipped {
            lab.check(60 * i, vec![incomplete.clone(), drive("b", "B", 88)]);
        }
        let warning = lab.check(60 * (skipped + 1), vec![drive("x", "A", 27)]);
        for text in [
            "0 → 27",
            "首尾差值 +27",
            "字段缺失",
            "计数上升",
            "进入观察期",
        ] {
            assert!(warning.contains(text), "{warning}");
        }
        for text in ["历史存量", "次/小时", "新增介质错误", "增长加快"] {
            assert!(!warning.contains(text), "{warning}");
        }
        let resumed = lab.check(60 * (skipped + 2), vec![drive("x", "A", 60)]);
        assert!(
            resumed.contains("次/小时") && !resumed.contains("增长加快"),
            "{resumed}"
        );
        let continuous = lab.check(60 * (skipped + 3), vec![drive("x", "A", 100)]);
        assert!(continuous.contains("增长加快"), "{continuous}");
    }
}

#[test]
fn missing_ata_fields_interrupt_only_the_affected_counters() {
    let lab = Lab::new();
    let sata = |crc: Option<u64>, reallocated| {
        let mut device = drive("a", "A", 0);
        device["kind"] = json!("sat");
        device["raw"]["nvme_smart_health_information_log"] = Value::Null;
        device["raw"]["ata_smart_attributes"] = json!({"table":[
            {"id":199,"name":"UDMA_CRC_Error_Count","raw":{"value":crc}},
            {"id":5,"name":"Reallocated_Sector_Ct","raw":{"value":reallocated}}
        ]});
        device
    };
    lab.check(0, vec![sata(Some(1), 0)]);
    lab.check(60, vec![sata(None, 0)]);
    let warning = lab.check(120, vec![sata(Some(3), 0)]);
    assert!(
        warning.contains("链路异常计数上升")
            && warning.contains("首尾差值 +2")
            && !warning.contains("介质错误")
            && !warning.contains("次/小时"),
        "{warning}"
    );
    assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 0);
    lab.check(180, vec![sata(None, 1)]);
    let both = lab.check(240, vec![sata(Some(7), 3)]);
    assert!(
        both.contains("首尾差值 +4") && both.contains("增长加快") && both.contains("120 次/小时"),
        "{both}"
    );
}

#[test]
fn first_higher_reading_after_a_partial_result_does_not_count_as_stable() {
    let lab = Lab::new();
    lab.check(0, vec![drive("a", "A", 0)]);
    lab.check(60, vec![drive("a", "A", 1)]);
    let mut partial = drive("a", "A", 0);
    partial["exit"] = json!(4);
    partial["raw"]["nvme_smart_health_information_log"]["media_errors"] = Value::Null;
    lab.check(120, vec![partial]);
    assert!(
        lab.check(180, vec![drive("a", "A", 27)])
            .contains("首尾差值 +26")
    );
    assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 0);
    for at in [240, 300] {
        lab.check(at, vec![drive("a", "A", 27)]);
    }
    assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 2);
    assert!(
        lab.check(360, vec![drive("a", "A", 27)])
            .contains("恢复每 360 分钟")
    );
}

#[test]
fn unknown_timeout_marks_coverage_only_on_same_path_and_confirmed_endpoints() {
    let lab = Lab::new();
    let pair = |n| vec![drive("a", "A", n), drive("b", "B", n)];
    lab.check(0, pair(0));
    lab.check(21600, pair(3));
    let timeout = json!({"path":"a","kind":"nvme","raw":"","timeout":true});
    lab.check(23000, vec![timeout.clone(), drive("b", "B", 3)]);
    lab.check(25200, pair(5));
    let a = lab.query::<String>("SELECT reason FROM snapshots WHERE disk=1 AND run=4");
    assert!(
        a.contains("覆盖缺口")
            && a.contains("+2")
            && !a.contains("次/小时")
            && !a.contains("增长加快"),
        "{a}"
    );
    assert_eq!(
        lab.query::<i64>("SELECT count(*) FROM snapshots WHERE disk IS NULL AND run=3"),
        1
    );
    assert_eq!(
        lab.query::<i64>(
            "SELECT count(*) FROM snapshots WHERE run=4 AND json_extract(reading,'$.coverage_gap')"
        ),
        1
    );
    lab.check(27000, pair(7));
    let resumed = lab.query::<String>("SELECT reason FROM snapshots WHERE disk=1 AND run=5");
    assert!(
        resumed.contains("4 次/小时") && !resumed.contains("增长加快"),
        "{resumed}"
    );
    lab.check(27900, pair(9));
    assert!(
        lab.query::<String>("SELECT reason FROM snapshots WHERE disk=1 AND run=6")
            .contains("增长加快")
    );
    lab.check(28000, vec![timeout]);
    lab.check(28100, vec![drive("a", "C", 333)]);
    let replacement = lab.query::<String>("SELECT reason FROM snapshots WHERE disk=3");
    assert!(
        replacement.contains("建立基线") && !replacement.contains("覆盖缺口"),
        "{replacement}"
    );
}

#[test]
fn invalid_nvme_warning_source_cannot_clear_a_known_failure() {
    for (bad, reverse) in [
        (json!(256), false),
        (json!("not-a-number"), true),
        (json!(-1), true),
    ] {
        let lab = Lab::new();
        let mut d = drive("a", "A", 0);
        d["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(8);
        lab.check(0, vec![d.clone()]);
        let invalid = |good| {
            let mut partial = d.clone();
            let (first, second) = if reverse {
                (json!(good), bad.clone())
            } else {
                (bad.clone(), json!(good))
            };
            partial["raw"]["nvme_smart_health_information_log"]["critical_warning"] = first;
            partial["raw"]["smart_status"]["nvme"] = json!({"value":second});
            partial
        };
        for t in [60, 120, 180] {
            lab.check(t, vec![invalid(0)]);
        }
        assert_eq!(lab.query::<i64>("SELECT count(*) FROM snapshots WHERE json_extract(reading,'$.state')='Partial' AND reading LIKE '%警告位%'"),3);
        assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 1);
        assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 0);
        let added = lab.check(240, vec![invalid(12)]);
        assert!(
            added.contains("可靠性下降") && !added.contains("介质只读"),
            "{added}"
        );
        assert!(!lab.check(300, vec![d]).contains("介质只读"));
        for t in [360, 420, 480] {
            lab.check(t, vec![drive("a", "A", 0)]);
        }
        assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 0);
    }
}

#[test]
fn smart_exit_failure_overrides_contradictory_health_without_losing_raw_evidence() {
    for json_status in [false, true] {
        let l = Lab::new();
        let mut d = drive("a", "A", 0);
        l.check(0, vec![d.clone()]);
        if json_status {
            d["raw"]["smartctl"] = json!({"exit_status":8});
        } else {
            d["exit"] = json!(8);
        }
        let out = l.check(60, vec![d.clone()]);
        assert!(out.contains("证据冲突") && out.contains("失败"), "{out}");
        let raw: Value = serde_json::from_str(&l.run(&["raw", "2"])).unwrap();
        assert_eq!(raw["smart_status"]["passed"], true);
        for flag in ["--abnormal-only", "--changed-only"] {
            let diff = l.run(&["diff", "--disk", "1", flag]);
            assert!(
                diff.contains("证据冲突")
                    && diff.contains("健康检查失败")
                    && !diff.contains("健康检查通过"),
                "{diff}"
            );
        }
        for at in [120, 180, 240] {
            l.check(at, vec![d.clone()]);
        }
        assert_eq!(l.query::<i64>("SELECT stable FROM disks"), 0);
        assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 1);
        d["raw"]["smart_status"] = Value::Null;
        l.check(300, vec![d]);
        let reason = l.query::<String>("SELECT reason FROM snapshots ORDER BY id DESC LIMIT 1");
        assert!(
            reason.contains("失败")
                && !reason.contains("证据冲突")
                && !reason.contains("健康检查通过")
        );
        let good = drive("a", "A", 0);
        l.check(360, vec![good]);
        let reason = l.query::<String>("SELECT reason FROM snapshots ORDER BY id DESC LIMIT 1");
        assert!(reason.contains("健康检查通过") && !reason.contains("证据冲突"));
    }
}

#[test]
fn access_issues_follow_the_confirmed_disk_across_swaps_and_moves() {
    let l = Lab::new();
    let partial = |path, serial| {
        let mut d = drive(path, serial, 0);
        d["exit"] = json!(4);
        d
    };
    assert!(l.check(0, vec![partial("a", "A")]).contains("D / A"));
    assert!(l.check(60, vec![partial("a", "B")]).contains("D / B"));
    assert!(l.check(120, vec![partial("a", "B")]).is_empty());
    assert!(l.check(180, vec![partial("b", "B")]).is_empty());
    assert!(l.check(240, vec![drive("b", "B", 0)]).is_empty());
    assert!(l.check(300, vec![partial("b", "B")]).contains("部分可读"));
    assert_eq!(l.query::<i64>("SELECT count(*) FROM notifications"), 3);
}

#[test]
fn each_warning_has_its_own_evidence_clearance_and_reminder_time() {
    let l = Lab::new();
    let read = |at, mask: Option<u8>, temp, limit: Option<i64>| {
        let mut d = drive("a", "A", 0);
        d["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(mask);
        d["raw"]["temperature"] = json!({"current":temp,"op_limit_max":limit});
        l.check(at, vec![d])
    };
    let first = read(0, Some(8), 65, Some(60));
    assert!(
        first.contains("介质只读") && first.contains("上限 60"),
        "{first}"
    );
    assert!(read(60, Some(8), 65, None).is_empty());
    assert!(read(120, Some(8), 65, Some(60)).is_empty());
    assert!(read(180, None, 65, Some(60)).is_empty());
    let extra = read(240, Some(12), 65, Some(60));
    assert!(
        extra.contains("可靠性下降") && !extra.contains("介质只读") && !extra.contains("上限"),
        "{extra}"
    );
    assert!(read(300, Some(8), 65, Some(60)).is_empty());
    let worse = read(360, Some(8), 70, Some(60));
    assert!(
        worse.contains("65 → 70") && !worse.contains("介质只读"),
        "{worse}"
    );
    assert!(read(420, Some(8), 40, Some(60)).is_empty());
    let back = read(480, Some(12), 70, Some(60));
    assert!(
        back.contains("可靠性下降") && back.contains("上限") && !back.contains("介质只读"),
        "{back}"
    );
    let due = read(86400, Some(12), 70, Some(60));
    assert!(
        due.contains("介质只读") && !due.contains("可靠性下降") && !due.contains("上限"),
        "{due}"
    );
    assert_eq!(l.query::<i64>("SELECT count(*) FROM notifications"), 5);
}

#[test]
fn persistent_warning_reminders_and_new_evidence() {
    let l = Lab::new();
    let mut n = drive("n", "N", 0);
    n["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(8);
    assert!(l.check(0, vec![n.clone()]).contains("介质只读"));
    assert!(l.check(600, vec![n.clone()]).is_empty());
    assert!(l.check(86400, vec![n.clone()]).contains("介质只读"));
    n["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(4);
    assert!(l.check(87000, vec![n]).contains("可靠性下降"));
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM notifications WHERE delivered_at IS NULL"),
        3
    );
}

impl Lab {
    fn tick(&self, at: i64, trigger: &str, devices: Vec<Value>) -> String {
        let out = self.input(json!({"at":at,"devices":devices}), &["--trigger", trigger]);
        String::from_utf8(out.stderr).unwrap()
    }
}

#[test]
fn watch_uses_triggered_media_counter_without_requiring_background_values() {
    let lab = Lab::new();
    for (at, count) in [(0, 0), (1800, 1)] {
        let mut d = drive("a", "A", count);
        d["raw"]["temperature"] = json!({"current":42,"op_limit_max":60});
        d["raw"]["power_on_time"] = json!({"hours":100});
        lab.check(at, vec![d]);
    }
    let view = diskdelta::query::overview(&lab.db()).unwrap();
    let disk = &view.disks[0];
    assert!(disk.watch_smart && !disk.watch_io);
    assert_eq!(
        disk.watch_fields.keys().collect::<Vec<_>>(),
        ["media_errors"]
    );
    for (at, stable) in [(3600, 1), (5400, 2)] {
        lab.check(at, vec![drive("a", "A", 1)]);
        assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), stable);
    }
    assert!(
        lab.check(7200, vec![drive("a", "A", 1)])
            .contains("恢复每 360 分钟")
    );
    let reason = lab.query::<String>("SELECT reason FROM snapshots WHERE at=3600");
    assert!(
        reason.contains("temperature 缺失") && !reason.contains("未确认解除 temperature"),
        "{reason}"
    );
    assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 0);
}

#[test]
fn watch_keeps_existing_legacy_requirements_even_on_new_growth() {
    let lab = Lab::new();
    lab.check(0, vec![drive("a", "A", 0)]);
    lab.db()
        .execute_batch(
            "UPDATE disks SET watch=1,watch_smart=1,
       watch_fields='{\"temperature\":\"°C\",\"media_errors\":\"count\"}';
       UPDATE snapshots SET rule='v5';",
        )
        .unwrap();
    for i in 1..=5 {
        lab.check(i * 1800, vec![drive("a", "A", 1)]);
        assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 0);
    }
    assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 1);
    assert!(
        lab.query::<String>("SELECT watch_fields FROM disks")
            .contains("temperature")
    );
}

#[test]
fn watch_with_unknown_legacy_cause_still_rejects_newly_missing_fields() {
    for (smart, io) in [(true, false), (true, true), (false, false)] {
        let lab = Lab::new();
        let mut d = drive("a", "A", 0);
        d["raw"]["temperature"] = json!({"current":42});
        lab.check(0, vec![d]);
        lab.db()
            .execute(
                "UPDATE disks SET watch=1,watch_smart=?,watch_io=?,stable=2,watch_fields='{}'",
                rusqlite::params![smart, io],
            )
            .unwrap();
        lab.check(1800, vec![drive("a", "A", 0)]);
        assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 1);
        assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 0);
    }
}

#[test]
fn watch_keeps_required_fields_across_a_timeout_and_a_log_gap() {
    let lab = Lab::new();
    lab.check(0, vec![drive("a", "A", 0)]);
    lab.input(json!({"at":60,"devices":[drive("a","A",1)],"events":[event("one",30,"io","a"),event("two",40,"timeout","a")]}),&[]);
    for at in [120, 180] {
        lab.check(at, vec![drive("a", "A", 1)]);
    }
    assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 2);
    lab.check(
        240,
        vec![json!({"path":"a","kind":"nvme","raw":"","timeout":true})],
    );
    let mut incomplete = drive("a", "A", 1);
    incomplete["raw"]["nvme_smart_health_information_log"]["media_errors"] = Value::Null;
    lab.input(
        json!({"at":300,"devices":[incomplete],"gaps":["missing log"]}),
        &[],
    );
    assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 0);
    assert_eq!(
        lab.query::<i64>("SELECT count(*) FROM snapshots WHERE disk IS NULL"),
        1
    );
    let raised = lab.check(360, vec![drive("a", "A", 5)]);
    assert!(
        raised.contains("首尾差值 +4") && !raised.contains("次/小时"),
        "{raised}"
    );
    assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 1);
}

#[test]
fn watch_for_io_alone_does_not_inherit_healthy_smart_fields() {
    let lab = Lab::new();
    let mut d = drive("a", "A", 0);
    d["raw"]["temperature"] = json!({"current":42});
    lab.check(0, vec![d.clone()]);
    lab.input(json!({"at":60,"devices":[d],"events":[event("one",30,"io","a"),event("two",40,"timeout","a")]}),&[]);
    let view = diskdelta::query::overview(&lab.db()).unwrap();
    let disk = &view.disks[0];
    assert!(disk.watch_io && !disk.watch_smart);
    assert!(disk.watch_fields.is_empty(), "{:?}", disk.watch_fields);
    lab.input(
        json!({"at":120,"devices":[drive("a","A",0)],"gaps":["missing log"]}),
        &[],
    );
    assert_eq!(lab.query::<i64>("SELECT stable FROM disks"), 0);
    for at in [180, 240, 300] {
        lab.check(at, vec![drive("a", "A", 0)]);
    }
    assert_eq!(lab.query::<i64>("SELECT watch FROM disks"), 0);
}

#[test]
fn only_affected_disk_is_rechecked_and_recovers_after_three() {
    let l = Lab::new();
    let both = |n| vec![drive("a", "A", n), drive("b", "B", 0)];
    l.check(0, both(0));
    assert!(l.check(600, both(1)).contains("进入观察期"));
    l.tick(2399, "timer", both(1));
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 4);
    l.tick(2400, "timer", both(1));
    assert_eq!(l.query::<i64>("SELECT stable FROM disks WHERE id=1"), 1);
    let mut timeout = both(1);
    timeout[0]["timeout"] = json!(true);
    l.tick(4200, "timer", timeout);
    assert_eq!(l.query::<i64>("SELECT stable FROM disks WHERE id=1"), 1);
    l.tick(6000, "timer", both(1));
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 6);
    l.tick(7800, "timer", both(1));
    assert_eq!(l.query::<i64>("SELECT stable FROM disks WHERE id=1"), 2);
    assert!(l.tick(9600, "timer", both(1)).contains("恢复每 360 分钟"));
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE disk=2"),
        2
    );
    assert_eq!(l.query::<i64>("SELECT due FROM disks WHERE id=1"), 31200);
    assert_eq!(l.query::<i64>("SELECT sum(watch) FROM disks"), 0);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE reason LIKE '%新增介质%'"),
        1
    );
}

#[test]
fn boot_independent_but_coalesces_with_timer_and_only_one_catchup() {
    let l = Lab::new();
    for (at, source, n) in [
        (0, "timer", 1),
        (90, "boot", 1),
        (300, "boot", 2),
        (301, "timer", 2),
        (200000, "timer", 3),
        (200001, "timer", 3),
        (200010, "boot", 3),
    ] {
        l.tick(at, source, vec![drive("a", "A", 0)]);
        assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), n);
    }
}

#[test]
fn lock_contention_exits_without_duplicate_snapshot() {
    let l = Lab::new();
    l.check(0, vec![drive("a", "A", 0)]);
    let lock = std::fs::File::open(l.0.path().join("replay.lock")).unwrap();
    lock.lock().unwrap();
    l.tick(50000, "timer", vec![drive("a", "A", 1)]);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 1);
}

#[test]
fn repeated_missing_warning_field_is_not_recovery() {
    let l = Lab::new();
    let mut n = drive("a", "A", 0);
    n["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(4);
    l.check(0, vec![n.clone()]);
    n["raw"]["nvme_smart_health_information_log"]["critical_warning"] = Value::Null;
    for i in 1..=5 {
        l.check(i * 1800, vec![n.clone()]);
    }
    assert_eq!(l.query::<i64>("SELECT stable FROM disks"), 0);
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 1);
}

fn event(key: &str, at: i64, kind: &str, hint: &str) -> Value {
    json!({"source":"test","key":key,"at":at,"kind":kind,"hint":hint,"summary":format!("test-{key}")})
}

#[test]
fn repeated_timeout_with_passing_smart_and_unmapped_reset() {
    let l = Lab::new();
    l.check(0, vec![drive("a", "A", 0)]);
    let first = event("one", 50, "timeout", "a");
    let second = event("two", 51, "timeout", "a");
    let reset = event("bus", 52, "reset", "a");
    let f = json!({"at":60,"devices":[drive("a","A",0)],"cursor":"c1",
        "events":[first,first,second,reset],"gaps":["权限不足，数据不完整"]});
    let stderr = String::from_utf8(l.input(f.clone(), &[]).stderr).unwrap();
    assert!(
        stderr.contains("超时 2 次")
            && stderr.contains("进入观察期")
            && stderr.contains("权限不足"),
        "{stderr}"
    );
    assert!(
        l.run(&["history", "--disk", "1"])
            .contains("厂商健康检查通过")
    );
    let disk = l.run(&["events", "--disk", "1"]);
    assert!(disk.contains("test-one") && !disk.contains("test-bus"));
    assert!(l.run(&["events"]).contains("test-bus"));
    l.input(f, &[]);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM events"), 3);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM notifications"), 1);
    assert_eq!(l.query::<String>("SELECT token FROM log_cursor"), "c1");
    assert_eq!(l.query::<i64>("SELECT due FROM disks"), 1860);
}

#[test]
fn event_only_wake_shortens_cadence_but_never_runs_smart_early() {
    let l = Lab::new();
    l.check(0, vec![drive("a", "A", 0)]);
    let mut x = event("one", 42, "io", "a");
    x["serial"] = json!("A");
    let mut y = x.clone();
    y["key"] = json!("two");
    l.input(
        json!({"at":60,"devices":[drive("a","A",0)],"events":[x,y]}),
        &["--trigger", "timer"],
    );
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 1);
    assert_eq!(l.query::<i64>("SELECT due FROM disks"), 1860);
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 1);
}

#[test]
fn late_timer_keeps_the_next_io_recheck_on_the_calendar_tick() {
    let l = Lab::new();
    let d = drive("a", "A", 0);
    l.check(100, vec![d.clone()]);
    let mut first = event("one", 800, "timeout", "a");
    first["serial"] = json!("A");
    let mut second = first.clone();
    second["key"] = json!("two");
    second["at"] = json!(1200);
    l.input(
        json!({"at":1804,"devices":[d],"events":[first,second]}),
        &["--trigger", "timer"],
    );
    assert_eq!(l.query::<i64>("SELECT at FROM notifications"), 1804);
    l.tick(3599, "timer", vec![d.clone()]);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 1);
    l.tick(3600, "timer", vec![d]);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 2);
}

#[test]
fn ambiguous_events_remain_unassigned_after_swap_or_unplug() {
    let l = Lab::new();
    l.check(0, vec![drive("a", "A", 0), drive("b", "B", 0)]);
    l.input(
        json!({"at":90,"devices":[drive("a","B",0),drive("b","A",0)],
        "events":[event("old",50,"io","a"),event("new",55,"timeout","a")]}),
        &[],
    );
    l.input(
        json!({"at":180,"devices":[drive("a","B",0),drive("b","A",0)],
        "events":[event("unplug",100,"disconnect","a"),event("post",105,"io","a")]}),
        &[],
    );
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM events"), 0);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM notifications"), 0);
}

#[test]
fn moved_observation_disk_is_found_even_when_other_slot_is_not_due() {
    let l = Lab::new();
    l.check(0, vec![drive("a", "A", 0), drive("b", "B", 0)]);
    l.check(100, vec![drive("a", "A", 2), drive("b", "B", 0)]);
    l.tick(1900, "timer", vec![drive("a", "B", 0), drive("b", "A", 3)]);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE disk=1"),
        3
    );
    assert_eq!(
        l.query::<String>("SELECT path FROM slots WHERE last_disk=1"),
        "b"
    );
}

#[test]
fn complementary_partial_keys_cannot_claim_the_same_history_twice() {
    let l = Lab::new();
    let mut full = drive("a", "A", 0);
    full["raw"]["wwn"] = json!({"naa":5,"oui":445,"id":88});
    l.check(0, vec![full.clone()]);
    full["raw"]["serial_number"] = Value::Null;
    l.check(60, vec![full, drive("b", "A", 1)]);
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM snapshots"), 1);
}

#[test]
fn exit_three_does_not_hide_denials_or_repeat_notifications_on_retry() {
    for kind in ["nvme", "sntjmicron", "ata", "sat"] {
        for reported in [false, true] {
            let lab = Lab::new();
            let mut bad = json!({"path":"a","kind":kind,"raw":{}});
            if reported {
                bad["raw"]["smartctl"] =
                    json!({"exit_status":3,"messages":[{"string":"Permission denied"}]});
            } else {
                bad["exit"] = json!(3);
                bad["stderr"] = json!("Permission denied");
            }
            let devices = vec![bad, drive("b", "B", 0)];
            let first = lab.tick(0, "timer", devices.clone());
            assert!(
                first.contains("权限不足") && first.contains("Permission denied"),
                "{kind} {reported}: {first}"
            );
            assert_eq!(
                lab.query::<i64>("SELECT retry_at FROM slots WHERE path='a'"),
                3600
            );
            assert_eq!(
                lab.query::<i64>("SELECT count(*) FROM snapshots WHERE path='b' AND valid"),
                1
            );
            lab.tick(3599, "timer", devices.clone());
            assert_eq!(lab.query::<i64>("SELECT count(*) FROM snapshots"), 2);
            assert!(lab.tick(3600, "timer", devices).is_empty());
            let denied = lab.query::<i64>(
                "SELECT count(*) FROM snapshots WHERE path='a' AND NOT valid
                 AND json_extract(reading,'$.state')='Denied'",
            );
            assert_eq!(denied, 2);
            assert_eq!(lab.query::<i64>("SELECT count(*) FROM notifications"), 1);
        }
    }
}

#[test]
fn bare_exit_three_is_standby_only_when_the_query_requested_it() {
    let lab = Lab::new();
    let devices = vec![
        json!({"path":"nv","kind":"nvme","exit":3,"raw":{}}),
        json!({"path":"bridge","kind":"sntasmedia","raw":{"smartctl":{"exit_status":3}}}),
        json!({"path":"ata","kind":"ata","exit":3,"raw":{}}),
        json!({"path":"sat","kind":"sat","raw":{"smartctl":{"exit_status":3}}}),
        json!({"path":"sleep","kind":"sat","exit":3,"raw":{"power_mode":{"string":"STANDBY"}}}),
        json!({"path":"active","kind":"sat","exit":3,"raw":{"power_mode":"ACTIVE OR IDLE"}}),
    ];
    lab.check(0, devices);
    let states = lab.query::<String>(
        "SELECT group_concat(json_extract(reading,'$.state'))
         FROM (SELECT reading FROM snapshots ORDER BY id)",
    );
    assert_eq!(states, "Failed,Failed,Standby,Standby,Standby,Failed");
    assert_eq!(lab.query::<i64>("SELECT count(*) FROM notifications"), 3);
    assert_eq!(
        lab.query::<i64>("SELECT count(*) FROM slots WHERE retry_at=3600"),
        6
    );
}

#[test]
fn custom_cadence_rechecks_only_due_drives_after_sleep_and_usb_standby() {
    let lab = Lab::new();
    let sata = json!({"path":"bridge","kind":"sat","raw":{
        "model_name":"SATA via USB","serial_number":"BRIDGED",
        "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
        "ata_smart_attributes":{"table":[{"id":5,"name":"Reallocated_Sector_Ct","raw":{"value":0}}]}
    }});
    let asleep = json!({"path":"bridge","kind":"sat","exit":3,
                         "raw":{"power_mode":{"string":"STANDBY"}}});
    let pair = |errors, external: &Value| vec![drive("a", "A", errors), external.clone()];
    lab.check(0, pair(0, &sata));
    std::fs::write(
        lab.0.path().join("config.toml"),
        "normal_minutes=45\nwatch_minutes=15\nretry_minutes=10\n",
    )
    .unwrap();
    // Saving alone does not rewrite previously committed deadlines.
    lab.tick(2700, "timer", pair(0, &sata));
    assert_eq!(lab.query::<i64>("SELECT count(*) FROM snapshots"), 2);

    lab.check(3600, pair(1, &sata));
    assert_eq!(
        lab.query::<i64>("SELECT due FROM disks WHERE watch=1"),
        4500
    );
    assert_eq!(
        lab.query::<i64>("SELECT due FROM disks WHERE watch=0"),
        6300
    );
    // A single timer after a long pause reads each overdue path just once.
    lab.tick(18004, "timer", pair(1, &asleep));
    assert_eq!(lab.query::<i64>("SELECT count(*) FROM snapshots"), 6);
    assert_eq!(
        lab.query::<i64>("SELECT due FROM disks WHERE watch=1"),
        18900
    );
    assert_eq!(
        lab.query::<i64>("SELECT retry_at FROM slots WHERE path='bridge'"),
        18600
    );
    assert!(lab.run(&["status"]).contains("休眠跳过"));

    for at in [18005, 18300, 18599] {
        lab.tick(at, "timer", pair(1, &sata));
    }
    assert_eq!(lab.query::<i64>("SELECT count(*) FROM snapshots"), 6);
    lab.tick(18600, "timer", pair(1, &sata));
    lab.tick(18900, "timer", pair(1, &sata));
    assert_eq!(
        lab.query::<String>(
            "SELECT group_concat(path) FROM (SELECT path FROM snapshots WHERE id>6 ORDER BY id)"
        ),
        "bridge,a"
    );
    assert_eq!(lab.query::<i64>("SELECT count(*) FROM disks"), 2);
    assert_eq!(
        lab.query::<i64>("SELECT due FROM disks WHERE watch=0"),
        21300
    );
    assert_eq!(lab.query::<i64>("SELECT count(retry_at) FROM slots"), 0);
}

#[test]
fn standby_and_no_identity_retain_history_without_confirming_recovery() {
    let l = Lab::new();
    l.check(0, vec![drive("a", "A", 0)]);
    l.check(300, vec![drive("a", "A", 1)]);
    let sleep = json!({"path":"a","kind":"nvme","raw":{"power_mode":"STANDBY"},"exit":3});
    l.tick(2100, "timer", vec![sleep]);
    assert!(l.run(&["status"]).contains("休眠跳过"));
    assert_eq!(l.query::<i64>("SELECT stable FROM disks"), 0);
    l.tick(3900, "timer", vec![drive("a", "A", 0)]);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 3);
    assert!(
        l.tick(5700, "timer", vec![drive("a", "A", 2)])
            .contains("1 → 2")
    );
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM snapshots"), 3);
}

#[test]
fn first_nonzero_pending_and_crc_growth_allow_different_advice() {
    let l = Lab::new();
    let ata = |pending: u32, crc: u32| {
        json!({"path":"a","kind":"sat","raw":{"model_name":"HDD","serial_number":"A",
        "user_capacity":{"bytes":1024},"smart_status":{"passed":true},
        "ata_smart_attributes":{"table":[{"id":197,"name":"Current_Pending_Sector","raw":{"value":pending}},
        {"id":199,"name":"UDMA_CRC_Error_Count","raw":{"value":crc}}]}}})
    };
    assert!(l.check(0, vec![ata(1, 1)]).contains("备份"));
    assert!(l.check(3600, vec![ata(1, 1)]).is_empty());
    let out = l.check(7200, vec![ata(0, 2)]);
    assert!(out.contains("检查线缆") && !out.contains("介质错误"));
    assert!(l.run(&["history", "--disk", "1"]).contains("不能认定修复"));
}

#[test]
fn enumerated_but_missing_device_respects_retry_deadline() {
    let l = Lab::new();
    let ghost = json!({"path":"gone","raw":{},"exit":2,"stderr":"No such device"});
    assert!(l.tick(0, "timer", vec![ghost.clone()]).contains("未发现"));
    l.tick(1800, "timer", vec![ghost.clone()]);
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 1);
    assert!(l.tick(3600, "timer", vec![ghost]).is_empty());
    assert_eq!(l.query::<i64>("SELECT count(*) FROM snapshots"), 2);
    l.tick(3700, "timer", vec![]);
    l.tick(3800, "timer", vec![drive("gone", "A", 0)]);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE valid"),
        1
    );
}

#[test]
fn rollback_and_reverse_diff_do_not_invent_growth_or_reset() {
    let l = Lab::new();
    l.check(4000, vec![drive("a", "A", 0)]);
    assert!(l.check(3000, vec![drive("a", "A", 3)]).is_empty());
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 0);
    assert!(l.run(&["history", "--disk", "1"]).contains("时间未前进"));
    l.check(5000, vec![drive("a", "A", 4)]);
    let diff = l.run(&[
        "diff",
        "--disk",
        "1",
        "--from",
        "3",
        "--to",
        "2",
        "--changed-only",
    ]);
    assert!(diff.contains("4\t3\t-1") && !diff.contains("重置"));
    let mut bad = drive("a", "A", 6);
    bad["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(4);
    let out = l.check(4000, vec![bad]);
    assert!(out.contains("可靠性下降") && !out.contains("新增介质"));
}

#[test]
fn incomplete_capture_cannot_supply_deltas_in_an_explicit_diff() {
    let l = Lab::new();
    l.check(100, vec![drive("a", "A", 5)]);
    let mut failed = drive("a", "A", 100);
    failed["timeout"] = json!(true);
    l.check(200, vec![failed]);
    let diff = l.run(&["diff", "--disk", "1", "--from", "1", "--to", "2"]);
    assert!(diff.contains("media_errors\tcount\t5\t未知\t未知") && !diff.contains("+95"));
    assert!(l.run(&["raw", "2"]).contains("100"));
}

#[test]
fn invalid_configuration_cannot_hide_stored_evidence() {
    let l = Lab::new();
    l.check(100, vec![drive("a", "A", 5)]);
    std::fs::write(l.0.path().join("config.toml"), "retry_minutes = 0").unwrap();
    assert!(l.run(&["history", "--disk", "1"]).contains("历史存量"));
    assert!(l.run(&["status"]).contains("最近有效"));
    assert!(
        !l.command()
            .args(["check", "--replay", "bad"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!l.command().arg("doctor").output().unwrap().status.success());
}

#[test]
fn delayed_log_batch_uses_continuous_identity_and_stops_at_replacement() {
    let l = Lab::new();
    l.check(100, vec![drive("a", "A", 0)]);
    l.check(200, vec![drive("a", "A", 0)]);
    l.input(
        json!({"at":300,"devices":[drive("a","A",0)],"events":[
        event("prior1",150,"io","a"),event("prior2",160,"timeout","a")]}),
        &[],
    );
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM events WHERE disk=1"),
        2
    );
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 1);
    l.check(400, vec![drive("a", "B", 0)]);
    l.input(
        json!({"at":500,"devices":[drive("a","B",0)],"events":[
        event("prior3",350,"io","a"),event("after",450,"io","a")]}),
        &[],
    );
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM events WHERE disk=2"),
        1
    );
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM events WHERE disk IS NULL"),
        1
    );
}

#[test]
fn io_watch_requires_available_logs_and_a_clean_streak() {
    let l = Lab::new();
    let d = drive("a", "A", 0);
    l.check(0, vec![d.clone()]);
    l.input(json!({"at":100,"devices":[d],"events":[event("one",50,"timeout","a"),event("two",51,"timeout","a")]}),&[]);
    for at in [200, 300, 400] {
        l.input(
            json!({"at":at,"devices":[d],"gaps":["journal access denied"]}),
            &[],
        );
    }
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 1);
    assert_eq!(l.query::<i64>("SELECT stable FROM disks"), 0);
    l.check(500, vec![d.clone()]);
    l.check(600, vec![d.clone()]);
    // A single fresh error after the old 24h window breaks the stable streak.
    l.input(
        json!({"at":90000,"devices":[d],"events":[event("fresh",89999,"io","a")]}),
        &[],
    );
    assert_eq!(l.query::<i64>("SELECT stable FROM disks"), 0);
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 1);
    for at in [91800, 93600, 95400] {
        l.check(at, vec![d.clone()]);
    }
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 0);
}

#[test]
fn ambiguous_serial_and_disconnect_do_not_reassign_events() {
    let l = Lab::new();
    // Only a separately verified hardware ID can re-establish the original
    // disk once the serial tuple is known to be ambiguous.
    let mut a = drive("a", "A", 0);
    a["raw"]["wwn"] = json!({"naa":5,"oui":123,"id":99});
    l.check(100, vec![a.clone()]);
    let mut e = event("duplicate", 120, "io", "a");
    e["serial"] = json!("A");
    l.input(
        json!({"at":200,"devices":[a.clone(),drive("b","A",0)],"events":[e]}),
        &[],
    );
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM events"), 0);
    l.check(300, vec![a.clone()]);
    l.input(
        json!({"at":400,"devices":[a.clone()],"events":[event("removed",350,"disconnect","a")]}),
        &[],
    );
    l.input(json!({"at":500,"devices":[a.clone()],"events":[event("unclear",360,"io","a"),event("new",450,"io","a")]}),&[]);
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM events"), 1);
    assert_eq!(
        l.query::<String>("SELECT event_key FROM events WHERE disk=1"),
        "new"
    );
}

#[test]
fn clock_correction_does_not_reissue_the_same_warning_or_hide_a_changed_one() {
    let l = Lab::new();
    let mut n = drive("a", "A", 0);
    n["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(4);
    assert!(l.check(200000, vec![n.clone()]).contains("可靠性下降"));
    assert!(l.check(1000, vec![n.clone()]).is_empty());
    assert!(l.check(87400, vec![n.clone()]).contains("可靠性下降"));
    n["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(8);
    assert!(l.check(80000, vec![n]).contains("介质只读"));
    assert_eq!(l.query::<i64>("SELECT count(*) FROM notifications"), 3);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE rule='v6'"),
        4
    );
}

#[test]
fn duplicate_identity_does_not_become_unique_on_a_timer_or_unplug() {
    let l = Lab::new();
    let a = drive("a", "CLONE", 0);
    let mut b = drive("b", "CLONE", 60);
    b["raw"]["temperature"] = json!({"current":65,"op_limit_max":60});
    l.check(0, vec![a.clone()]);
    let devices = vec![a, b.clone()];
    l.check(60, devices.clone());
    let out = l.input(
        json!({"at":1860,"devices":devices}),
        &["--trigger", "timer"],
    );
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE run=3"),
        1
    );
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM snapshots"), 1);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("新增介质错误"));
    l.check(1900, vec![b.clone()]);
    let mut e = event("serial", 1901, "io", "b");
    e["serial"] = json!("CLONE");
    l.input(
        json!({"at":1910,"devices":[b],"events":[e]}),
        &["--trigger", "timer"],
    );
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM events"), 0);
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM snapshots"), 1);
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 0);
}

fn with_wwn(path: &str, id: u64, errors: u64) -> Value {
    let mut d = drive(path, "CLONE", errors);
    d["raw"]["wwn"] = json!({"naa":5,"oui":123,"id":id});
    d
}

#[test]
fn sequential_wwn_conflict_survives_restarts_and_path_changes() {
    let l = Lab::new();
    l.check(0, vec![with_wwn("a", 10, 0)]);
    assert!(l.check(60, vec![with_wwn("a", 11, 27)]).contains("待确认"));
    for (t, path) in [(120, "a"), (180, "b")] {
        let out = l.check(t, vec![drive(path, "CLONE", 27)]);
        assert!(!out.contains("新增介质错误"), "{out}");
    }
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM snapshots"), 1);
    assert_eq!(l.query::<i64>("SELECT watch FROM disks"), 0);
    let mut serial = event("ambiguous", 210, "io", "b");
    serial["serial"] = json!("CLONE");
    l.input(
        json!({"at":240,"devices":[with_wwn("b",11,27)],"events":[serial]}),
        &[],
    );
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM events"), 0);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE disk=2 AND reason LIKE '%建立基线%'"),
        1
    );
    l.check(300, vec![with_wwn("b", 10, 0), with_wwn("c", 11, 27)]);
    assert_eq!(
        l.query::<i64>("SELECT last_disk FROM slots WHERE path='b'"),
        1
    );
    assert_eq!(
        l.query::<i64>("SELECT last_disk FROM slots WHERE path='c'"),
        2
    );
    assert_eq!(l.query::<i64>("SELECT sum(watch) FROM disks"), 0);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM notifications WHERE disk IS NOT NULL"),
        0
    );
}

fn init_v7(db: &Connection) {
    for sql in [
        include_str!("../src/001.sql"),
        include_str!("../src/002.sql"),
        include_str!("../src/003.sql"),
        include_str!("../src/004.sql"),
        include_str!("../src/005.sql"),
        include_str!("../src/006.sql"),
        include_str!("../src/007.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
}

#[test]
fn upgrade_recovers_v7_cross_run_conflicts_without_rewriting_history() {
    let l = Lab::new();
    let db = l.db();
    init_v7(&db);
    for (run, disk, wwn) in [(1, Some(1), 10), (2, None, 11)] {
        let raw = with_wwn("a", wwn, 0)["raw"].to_string();
        let reading = diskdelta::smart::parse(&raw, "", 0);
        if disk.is_some() {
            db.execute(
                "INSERT INTO disks(identity,due) VALUES(?,0)",
                [serde_json::to_string(&reading.identity).unwrap()],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO runs(at,trigger,scan,problem) VALUES(?,'manual','','')",
            [run],
        )
        .unwrap();
        db.execute(
            "INSERT INTO snapshots(run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
            VALUES(?,?,?,'a','nvme',?,'',0,?,1,'v4','original')",
            rusqlite::params![
                run,
                disk,
                run,
                raw,
                serde_json::to_string(&reading).unwrap()
            ],
        )
        .unwrap();
    }
    drop(db);
    l.check(120, vec![drive("x", "CLONE", 27)]);
    assert_eq!(l.query::<i64>("SELECT count(disk) FROM snapshots"), 1);
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM identity_conflicts WHERE serial='CLONE'"),
        1
    );
    assert_eq!(
        l.query::<i64>("SELECT count(*) FROM snapshots WHERE rule='v4' AND reason='original'"),
        2
    );
}

#[test]
fn upgrade_splits_old_cooldowns_without_lending_them_to_a_replacement() {
    let l = Lab::new();
    let db = l.db();
    init_v7(&db);
    let partial = |serial, mask| {
        let mut d = drive("a", serial, 0);
        d["exit"] = json!(4);
        d["raw"]["nvme_smart_health_information_log"]["critical_warning"] = json!(mask);
        d
    };
    let raw = partial("A", 8)["raw"].to_string();
    let mut r = diskdelta::smart::parse(&raw, "", 4);
    r.warning_causes.clear();
    db.execute(
        "INSERT INTO disks(identity,due) VALUES(?,0)",
        [serde_json::to_string(&r.identity).unwrap()],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO runs(at,trigger,scan,problem) VALUES(10,'manual','','');
        UPDATE disks SET watch=1,watch_smart=1;",
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshots(run,disk,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
        VALUES(1,1,10,'a','nvme',?,'',4,?,1,'v4','original')",
        rusqlite::params![raw, serde_json::to_string(&r).unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO issues VALUES('disk:1','health',?,10),('path:a:nvme','access',?,10)",
        rusqlite::params![r.warnings[0], format!("{} {} ", r.state.label(), r.detail)],
    )
    .unwrap();
    db.execute_batch("INSERT INTO notifications(at,disk,snapshot,body) VALUES(10,1,1,'health'),(10,1,1,'partial');").unwrap();
    drop(db);
    assert!(l.check(60, vec![partial("A", 8)]).is_empty());
    let changed = l.check(120, vec![partial("A", 12)]);
    assert!(
        changed.contains("可靠性下降")
            && !changed.contains("介质只读")
            && !changed.contains("部分可读"),
        "{changed}"
    );
    let replacement = l.check(180, vec![partial("B", 8)]);
    assert!(
        replacement.contains("介质只读") && replacement.contains("部分可读"),
        "{replacement}"
    );
    assert_eq!(l.query::<i64>("SELECT count(*) FROM notifications"), 5);
}

#[test]
fn pending_alert_cooldown_is_limited_to_one_occupant() {
    let l = Lab::new();
    let mut d = drive("a", "A", 0);
    d["raw"]["serial_number"] = Value::Null;
    d["raw"]["temperature"] = json!({"current":65,"op_limit_max":60});
    assert!(l.check(0, vec![d.clone()]).contains("温度"));
    assert!(l.check(30, vec![d.clone()]).is_empty());
    l.check(60, vec![]);
    let new = l.check(120, vec![d.clone()]);
    assert!(new.contains("温度") && new.contains("待确认"), "{new}");
    let sleep = json!({"path":"a","kind":"nvme","raw":{"power_mode":"STANDBY"},"exit":3});
    assert!(l.check(150, vec![sleep]).is_empty());
    d["raw"]["model_name"] = json!("replacement");
    let changed = l.check(180, vec![d.clone()]);
    assert!(
        changed.contains("温度") && changed.contains("待确认"),
        "{changed}"
    );
    assert!(l.check(240, vec![d]).is_empty());
}

#[test]
fn selected_counter_delta_across_a_reset_is_not_growth() {
    let l = Lab::new();
    for (t, value) in [(100, 12), (200, 0), (300, 15)] {
        l.check(t, vec![drive("a", "A", value)]);
    }
    for view in [vec![], vec!["--changed-only"], vec!["--abnormal-only"]] {
        let mut args = vec!["diff", "--disk", "1", "--from", "1", "--to", "3"];
        args.extend(view);
        let diff = l.run(&args);
        assert!(
            diff.contains("+3") && diff.contains("重置") && !diff.contains("新增介质错误"),
            "{diff}"
        );
    }
    let adjacent = l.run(&["diff", "--disk", "1"]);
    assert!(adjacent.contains("+15") && adjacent.contains("新增介质错误"));
}

#[test]
fn raw_preserves_json_and_exposes_complete_diagnostics_on_stderr() {
    let l = Lab::new();
    let diagnostic = format!("{} 诊断尾部", "详".repeat(600));
    for (index, raw) in ["", "{}"].iter().enumerate() {
        l.check(
            10 + index as i64,
            vec![json!({"path":"a","raw":raw,"exit":2,"stderr":diagnostic})],
        );
        let out = l
            .command()
            .args(["raw", &(index + 1).to_string()])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(&out.stdout, raw.as_bytes());
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("exit=2") && stderr.contains(&diagnostic));
    }
}
