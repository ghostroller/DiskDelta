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
