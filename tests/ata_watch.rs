//! Isolated, offline CLI checks. No user device, desktop or system schedule.
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::process::Command;

struct Replay(tempfile::TempDir);

impl Replay {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn read(&self, at: i64, device: Value, trigger: &str) -> String {
        let path = self.0.path().join("input.json");
        std::fs::write(&path, json!({"at":at,"devices":[device]}).to_string()).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_diskdelta"))
            .arg("--data-dir")
            .arg(self.0.path())
            .args(["--offline", "check", "--replay"])
            .arg(path)
            .args(["--trigger", trigger])
            .output()
            .unwrap();
        let messages = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success(), "{messages}");
        messages
    }

    fn db(&self) -> Connection {
        Connection::open(self.0.path().join("replay.sqlite")).unwrap()
    }

    fn watch(&self) -> (bool, i64) {
        self.db()
            .query_row("SELECT watch,stable FROM disks WHERE id=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
    }
}

fn ssd() -> Value {
    json!({"path":"/dev/sda","kind":"sat","raw":{
        "model_name":"Drive","serial_number":"S1","user_capacity":{"bytes":1024},
        "smart_status":{"passed":true},"temperature":{"current":35}
    }})
}

fn with_attr(name: &str, status: &str) -> Value {
    let mut d = ssd();
    d["raw"]["ata_smart_attributes"] = json!({"table":[
        {"id":167,"name":name,"when_failed":status,"raw":{"value":123}}
    ]});
    d
}

#[test]
fn ata_requires_the_same_attribute_and_explicit_clearance() {
    let lab = Replay::new();
    assert!(
        lab.read(0, with_attr("Vendor_A", "now"), "manual")
            .contains("ATA #167")
    );
    for t in 1..=4 {
        lab.read(t, ssd(), "manual");
        assert_eq!(lab.watch(), (true, 0));
    }
    lab.read(5, with_attr("Vendor_B", ""), "manual");
    lab.read(6, with_attr("Vendor_A", "unknown"), "manual");
    assert_eq!(lab.watch(), (true, 0));
    for t in 7..=8 {
        lab.read(t, with_attr("Vendor_A", "past"), "manual");
        assert_eq!(lab.watch(), (true, t - 6));
    }
    lab.read(9, with_attr("Vendor_A", ""), "manual");
    assert_eq!(lab.watch(), (false, 0));
}

#[test]
fn exit_only_fault_needs_explicit_prefailure_clearance() {
    for json_exit in [false, true] {
        let lab = Replay::new();
        let mut failure = ssd();
        if json_exit {
            failure["raw"]["smartctl"] = json!({"exit_status":16});
        } else {
            failure["exit"] = json!(16);
        }
        assert!(lab.read(0, failure, "manual").contains("ATA 预故障"));
        let mut unrelated = with_attr("Vendor_B", "");
        unrelated["raw"]["ata_smart_attributes"]["table"][0]["flags"] = json!({"prefailure":false});
        for at in 1..=6 {
            lab.read(
                at,
                if at <= 3 { ssd() } else { unrelated.clone() },
                "manual",
            );
            assert_eq!(lab.watch(), (true, 0));
        }
        let mut complete = with_attr("Vendor_A", "past");
        complete["raw"]["ata_smart_attributes"]["table"][0]["flags"] = json!({"prefailure":true});
        let mut incomplete = complete.clone();
        incomplete["raw"]["ata_smart_attributes"]["table"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":5, "flags":{"prefailure":true}}));
        lab.read(7, complete.clone(), "manual");
        assert_eq!(lab.watch(), (true, 1));
        lab.read(8, incomplete, "manual");
        assert_eq!(lab.watch(), (true, 0));
        for at in 9..=11 {
            lab.read(at, complete.clone(), "manual");
        }
        assert_eq!(lab.watch(), (false, 0));
    }
}

#[test]
fn v6_upgrade_restores_exit_only_watch_before_counting_stable_samples() {
    let lab = Replay::new();
    let db = lab.db();
    for sql in [
        include_str!("../src/001.sql"),
        include_str!("../src/002.sql"),
        include_str!("../src/003.sql"),
        include_str!("../src/004.sql"),
        include_str!("../src/005.sql"),
        include_str!("../src/006.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    let raw = ssd()["raw"].to_string();
    let mut reading = diskdelta::smart::parse(&raw, "", 16);
    reading.metrics.remove("ata_failure_unspecified");
    db.execute(
        "INSERT INTO runs(id,at,trigger,scan,problem) VALUES(1,0,'manual','','')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO disks(id,identity,watch,watch_smart,stable,due) VALUES(1,?,1,1,2,1800)",
        [serde_json::to_string(&reading.identity).unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshots VALUES(1,1,1,0,'/dev/sda','sat',?,'',16,?,1,'v3',?)",
        params![
            raw,
            serde_json::to_string(&reading).unwrap(),
            reading.warnings[0]
        ],
    )
    .unwrap();
    drop(db);
    lab.read(1, ssd(), "manual");
    assert_eq!(lab.watch(), (true, 0));
}

#[test]
fn v5_upgrade_recovers_active_ata_fault_without_rewriting_evidence() {
    let lab = Replay::new();
    let db = lab.db();
    for sql in [
        include_str!("../src/001.sql"),
        include_str!("../src/002.sql"),
        include_str!("../src/003.sql"),
        include_str!("../src/004.sql"),
        include_str!("../src/005.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    let raw = with_attr("Vendor_A", "now")["raw"].to_string();
    let warning = "ATA #167 Vendor_A 已达厂商失败阈值";
    let reading = json!({"identity":{"model":"Drive","serial":"S1","capacity":1024},
        "state":"Read","detail":"","warnings":[warning],
        "metrics":{"health_passed":{"value":1,"unit":"bool"},"ata_raw_167":{"value":123,"unit":"raw/Vendor_A"}}});
    db.execute("INSERT INTO runs VALUES(1,0,'manual','','','')", [])
        .unwrap();
    db.execute(
        "INSERT INTO disks(id,identity,watch,stable,due) VALUES(1,?,1,2,1800)",
        [reading["identity"].to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO snapshots VALUES(1,1,1,0,'/dev/sda','sat',?,'',0,?,1,'v2',?)",
        params![raw, reading.to_string(), warning],
    )
    .unwrap();
    drop(db);
    lab.read(1, ssd(), "manual");
    assert_eq!(lab.watch(), (true, 0));
    let original: (String, String) = lab
        .db()
        .query_row("SELECT rule,raw FROM snapshots WHERE id=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(original, ("v2".into(), raw));
    for at in 2..=4 {
        lab.read(at, with_attr("Vendor_A", ""), "manual");
    }
    assert_eq!(lab.watch(), (false, 0));
}

fn thresholds(used: u8, spare: u8, temp: i16) -> Value {
    let mut d = ssd();
    let raw = &mut d["raw"];
    raw["rotation_rate"] = json!(0);
    raw["temperature"] = json!({"current":temp,"op_limit_min":5,"op_limit_max":60});
    raw["endurance_used"] = json!({"current_percent":used,"threshold_percent":90});
    raw["spare_available"] = json!({"current_percent":spare,"threshold_percent":10});
    d
}

#[cfg(unix)]
#[test]
fn sct_query_is_conditional_standby_safe_and_independent_of_primary_health() {
    use diskdelta::{
        collect,
        config::Config,
        model::{Device, State},
    };
    use std::{fs, os::unix::fs::PermissionsExt};
    let temp = tempfile::tempdir().unwrap();
    let cfg = Config {
        smartctl: temp.path().join("synthetic smartctl"),
        timeout_seconds: 1,
        ..Config::default()
    };
    let device = Device {
        path: "/synthetic".into(),
        kind: "scsi".into(),
    };
    // The callback goes through the production process adapter. Its only
    // inputs are temporary fixtures and a nonexistent device path.
    fs::write(
        &cfg.smartctl,
        r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$*" in
  '-j -i -H -A -c -n standby,3 -- /synthetic') cat primary ;;
  '-j -i -n standby,3,5 -l scttemphist -d sat -- /synthetic')
    case "$(cat mode)" in
      timeout) sleep 3 ;;
      failed) exit 4 ;;
      oversized) head -c 8388609 /dev/zero ;;
      *) cat secondary ;;
    esac ;;
  *) exit 99 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&cfg.smartctl, fs::Permissions::from_mode(0o700)).unwrap();
    let mut primary = ssd()["raw"].clone();
    primary["device"] = json!({"type":"sat","protocol":"ATA"});
    primary["smart_status"]["passed"] = json!(false);
    primary["ata_sct_capabilities"] = json!({"data_table_supported":true});
    let mut secondary = primary.clone();
    secondary["smartctl"] = json!({"exit_status":0});
    secondary["temperature"] = json!({"current":7});
    secondary["ata_sct_temperature_history"] = json!({
        "temperature":{"op_limit_min":5,"limit_min":0,"op_limit_max":60,"limit_max":70}
    });
    let read = |first: &Value, second: &Value, mode: &str| {
        fs::write(temp.path().join("primary"), first.to_string()).unwrap();
        fs::write(temp.path().join("secondary"), second.to_string()).unwrap();
        fs::write(temp.path().join("mode"), mode).unwrap();
        let result = collect::read(&cfg, device.clone(), None);
        assert_eq!(result.output.stdout, first.to_string());
        assert!(!result.reading.warnings.is_empty());
        result
    };
    let result = read(&primary, &secondary, "ok");
    assert!(result.output.stderr.contains("used=true"));
    assert_eq!(result.reading.metrics["temperature"].value, 35);
    assert_eq!(result.reading.metrics["temperature_min"].value, 5);
    assert_eq!(result.reading.metrics["temperature_limit"].value, 60);
    let mut contradictory = primary.clone();
    contradictory["temperature"]["op_limit_max"] = json!(4);
    let result = read(&contradictory, &secondary, "ok");
    assert!(result.output.stderr.contains("used=false"));
    assert!(!result.reading.metrics.contains_key("temperature_min"));
    secondary["serial_number"] = json!("replacement");
    for mode in ["replaced", "failed", "timeout", "oversized"] {
        let result = read(&primary, &secondary, mode);
        assert_eq!(result.reading.state, State::Read);
        assert!(!result.reading.metrics.contains_key("temperature_min"));
        assert!(result.output.stderr.contains("used=false"));
    }
    for (key, value) in [
        ("power_mode", json!("STANDBY")),
        ("ata_sct_capabilities", Value::Null),
        ("serial_number", Value::Null),
        (
            "temperature",
            json!({"current":20,"op_limit_max":60,"op_limit_min":5}),
        ),
    ] {
        let mut skipped = primary.clone();
        skipped[key] = value;
        assert!(read(&skipped, &secondary, "ok").output.stderr.is_empty());
    }
}

#[test]
fn watch_requires_only_the_violated_limit_and_its_measurement() {
    for (fault, group, field, expected) in [
        (
            thresholds(30, 50, 65),
            "temperature",
            "op_limit_max",
            ["temperature", "temperature_limit"],
        ),
        (
            thresholds(30, 50, 3),
            "temperature",
            "op_limit_min",
            ["temperature", "temperature_min"],
        ),
        (
            thresholds(30, 5, 35),
            "spare_available",
            "threshold_percent",
            ["available_spare", "spare_threshold"],
        ),
        (
            thresholds(105, 50, 35),
            "endurance_used",
            "threshold_percent",
            ["percentage_used", "percentage_used_threshold"],
        ),
    ] {
        let lab = Replay::new();
        lab.read(0, fault, "manual");
        let view = diskdelta::query::overview(&lab.db()).unwrap();
        assert_eq!(
            view.disks[0].watch_fields.keys().collect::<Vec<_>>(),
            expected
        );
        let mut incomplete = thresholds(30, 50, 35);
        incomplete["raw"][group][field] = Value::Null;
        for i in 1..=4 {
            lab.read(i, incomplete.clone(), "manual");
            assert_eq!(lab.watch(), (true, 0));
        }
        let mut recovered = thresholds(30, 50, 35);
        if group == "temperature" {
            let other = if field == "op_limit_max" {
                "op_limit_min"
            } else {
                "op_limit_max"
            };
            recovered["raw"][group][other] = Value::Null;
        } else {
            recovered["raw"]["temperature"] = Value::Null;
        }
        for i in 5..=7 {
            lab.read(i, recovered.clone(), "manual");
        }
        assert_eq!(lab.watch(), (false, 0));
    }
}

#[test]
fn sata_thresholds_keep_previous_values_without_repeating_the_first_delta() {
    let lab = Replay::new();
    assert!(lab.read(0, thresholds(85, 14, 26), "manual").is_empty());
    let warning = lab.read(60, thresholds(92, 7, 2), "manual");
    for expected in [
        "Drive / S1",
        "85 → 92 %",
        "90 %",
        "14 → 7 %",
        "10 %",
        "26 → 2 °C",
        "下限 5 °C",
        "备份",
    ] {
        assert!(warning.contains(expected), "{expected}: {warning}");
    }
    assert_eq!(lab.watch(), (true, 0));
    assert!(lab.read(120, thresholds(92, 7, 2), "manual").is_empty());
    let hot = lab.read(180, thresholds(92, 7, 65), "manual");
    assert!(
        hot.contains("2 → 65 °C") && hot.contains("上限 60 °C"),
        "{hot}"
    );
    let mut incomplete = thresholds(80, 25, 25);
    incomplete["raw"]["temperature"]["op_limit_min"] = Value::Null;
    for t in 1..=4 {
        lab.read(180 + t, incomplete.clone(), "manual");
        assert_eq!(lab.watch(), (true, 0));
    }
}

#[test]
fn no_percentage_inference_from_opaque_vendor_values() {
    let lab = Replay::new();
    let mut d = with_attr("SSD_Life_Left", "");
    d["raw"]["rotation_rate"] = json!(0);
    assert!(lab.read(0, d, "manual").is_empty());
    let stored: String = lab
        .db()
        .query_row("SELECT reading FROM snapshots", [], |r| r.get(0))
        .unwrap();
    let saved: Value = serde_json::from_str(&stored).unwrap();
    let metrics = &saved["metrics"];
    assert_eq!(metrics["ata_raw_167"]["value"], 123);
    assert!(metrics.get("percentage_used").is_none());
    assert!(metrics.get("available_spare").is_none());
}

#[test]
fn ata_failed_attribute_includes_normalized_values_and_threshold() {
    let lab = Replay::new();
    let mut first = with_attr("Vendor_X", "");
    first["raw"]["ata_smart_attributes"]["table"][0]["value"] = json!(50);
    first["raw"]["ata_smart_attributes"]["table"][0]["thresh"] = json!(20);
    lab.read(0, first.clone(), "manual");
    let attr = &mut first["raw"]["ata_smart_attributes"]["table"][0];
    attr["value"] = json!(19);
    attr["when_failed"] = json!("now");
    let warning = lab.read(60, first.clone(), "manual");
    for expected in ["ATA #167", "50 → 19", "归一化", "阈值 20", "备份"] {
        assert!(warning.contains(expected), "{expected}: {warning}");
    }
    let mut incomplete = first.clone();
    incomplete["raw"]["ata_smart_attributes"]["table"][0]["value"] = Value::Null;
    assert!(lab.read(120, incomplete, "manual").is_empty());
    assert!(lab.read(180, first.clone(), "manual").is_empty());
    first["raw"]["ata_smart_attributes"]["table"][0]["value"] = json!(15);
    assert!(lab.read(240, first, "manual").contains("19 → 15"));
}

#[test]
fn unidentified_temperature_alert_rechecks_only_when_due_without_lending_history() {
    let lab = Replay::new();
    let mut unknown = thresholds(50, 35, 70);
    unknown["raw"]["serial_number"] = Value::Null;
    let warning = lab.read(0, unknown.clone(), "manual");
    assert!(warning.contains("温度") && warning.contains("待确认"));
    let query = |sql| {
        lab.db()
            .query_row::<i64, _, _>(sql, [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(query("SELECT retry_at FROM slots"), 1800);
    lab.read(1799, unknown.clone(), "timer");
    assert_eq!(query("SELECT count(*) FROM snapshots"), 1);
    // The task actually wakes a few seconds after its calendar minute.
    lab.read(1812, unknown, "timer");
    assert_eq!(query("SELECT retry_at FROM slots"), 3600);
    assert_eq!(
        query("SELECT count(*) FROM snapshots WHERE disk IS NULL"),
        2
    );
    assert_eq!(query("SELECT count(*) FROM disks"), 0);
    lab.read(3600, thresholds(1, 99, 29), "timer");
    assert_eq!(lab.watch(), (false, 0));
    assert_eq!(
        query("SELECT count(*) FROM snapshots WHERE disk=1 AND reason LIKE '%建立基线%'"),
        1
    );
    assert_eq!(query("SELECT due FROM disks"), 25200);
    assert_eq!(
        query("SELECT count(*) FROM snapshots WHERE disk IS NULL"),
        2
    );
}
