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
