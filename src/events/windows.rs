//! Read a bounded page in record order. Record IDs are scoped to the System log
//! and can be reused after clearing it, so retain the cursor's FILETIME as well.
use super::{Batch, Event, Kind};
use crate::process;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, env, path::PathBuf, process::Command};

const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
function Page([string]$filter, [bool]$reverse, [int]$limit, [bool]$details = $false) {
    $q = [System.Diagnostics.Eventing.Reader.EventLogQuery]::new('System', [System.Diagnostics.Eventing.Reader.PathType]::LogName, $filter)
    $q.ReverseDirection = $reverse
    $reader = [System.Diagnostics.Eventing.Reader.EventLogReader]::new($q)
    try {
        for ($i = 0; $i -lt $limit; $i++) {
            $entry = $reader.ReadEvent()
            if ($null -eq $entry) { break }
            try {
                $time = if ($entry.TimeCreated) { $entry.TimeCreated.ToFileTimeUtc() }
                $row = @{record=$entry.RecordId; time=$time}
                if ($details) {
                    $row.id = $entry.Id
                    $row.provider = $entry.ProviderName
                    $xml = [xml]$entry.ToXml()
                    $row.data = @(foreach ($node in $xml.GetElementsByTagName('Data')) {
                        if ($node.InnerText.Length -le 256) {
                            @{name=$node.GetAttribute('Name'); value=$node.InnerText}
                        }
                    })
                }
                $row
            } finally { $entry.Dispose() }
        }
    } finally { $reader.Dispose() }
}
$head = Page '*' $true 1
if (!$head) { throw 'System log has no records' }
$previous = [long]$env:DD_PREVIOUS
$rotated = $false
if ($previous -gt 0) {
    $anchor = Page ('*[System[EventRecordID={0}]]' -f $previous) $false 1
    if (!$anchor -or $anchor.time -ne [long]$env:DD_FILETIME) {
        $rotated = $true
        $previous = 0
    }
}
$range = 'EventRecordID > {0} and EventRecordID <= {1}' -f $previous, $head.record
if (!$previous -and !$rotated) {
    $range += (" and TimeCreated[@SystemTime >= '{0}']" -f $env:DD_START)
}
$ids = "(Provider[@Name='disk' or @Name='Disk' or @Name='DISK'] and (EventID=7 or EventID=9 or EventID=11 or EventID=15 or EventID=51 or EventID=153 or EventID=157)) or EventID=129"
$rows = @(Page ('*[System[{0} and ({1})]]' -f $range, $ids) $false ([int]$env:DD_LIMIT) $true)
@{record=$head.record; time=$head.time; rotated=$rotated; rows=$rows} | ConvertTo-Json -Compress -Depth 6
"#;

const EPOCH: i64 = 116444736000000000;
const LIMIT: usize = 512;

fn anchor(cursor: &str) -> Option<(i64, i64)> {
    let (record, time) = cursor.split_once(':')?;
    let id = record.parse().ok()?;
    let filetime = time.parse().ok()?;
    (id > 0 && filetime >= EPOCH).then_some((id, filetime))
}

pub(super) fn read(cursor: Option<&str>, now: i64) -> Result<Batch> {
    read_with(cursor, now, process::checked)
}

fn read_with(
    cursor: Option<&str>,
    now: i64,
    invoke: impl FnOnce(&mut Command) -> Result<String>,
) -> Result<Batch> {
    let cursor = cursor.filter(|s| !s.is_empty());
    let (previous, filetime) = cursor.and_then(anchor).unwrap_or_default();
    let start = chrono::DateTime::from_timestamp(now.saturating_sub(86400), 0)
        .context("Windows 首次日志查询时间越界")?
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let shell = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let raw = invoke(
        Command::new(shell)
            .args(["-NonInteractive", "-NoProfile", "-Command", SCRIPT])
            .env("DD_PREVIOUS", previous.to_string())
            .env("DD_FILETIME", filetime.to_string())
            .env("DD_LIMIT", (LIMIT + 1).to_string())
            .env("DD_START", start),
    )
    .context("Windows System 日志读取失败，请检查 PowerShell 及日志权限")?;
    let mut batch = parse(&raw, (previous, filetime))?;
    if cursor.is_some() && previous == 0 {
        batch
            .gaps
            .push("System 日志游标无效，仅回查最近 24 小时".into());
    }
    Ok(batch)
}

#[derive(Deserialize)]
struct Page {
    record: i64,
    time: i64,
    rotated: bool,
    rows: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Record {
    id: u32,
    record: u64,
    provider: String,
    time: i64,
    #[serde(default)]
    data: Vec<Field>,
}

#[derive(Deserialize)]
struct Field {
    name: String,
    value: String,
}

// The DR suffix can differ from the physical disk index after a hotplug.
// Never take an index from RaidPort, HarddiskVolume, LBA or unnamed numeric data.
fn physical_number(f: &Field) -> Option<u32> {
    fn index(s: &str) -> Option<u32> {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
    let value = f.value.trim().to_ascii_lowercase();
    if f.name.eq_ignore_ascii_case("DiskNumber") {
        return index(&value);
    }
    for prefix in [
        r"\\.\physicaldrive",
        r"\\?\physicaldrive",
        r"\??\physicaldrive",
    ] {
        if let Some(n) = value.strip_prefix(prefix) {
            return index(n);
        }
    }
    let (n, dr) = value
        .strip_prefix(r"\device\harddisk")?
        .split_once(r"\dr")?;
    index(dr)?;
    index(n)
}

fn classify(provider: &str, id: u32) -> Option<(Kind, &'static str)> {
    let name = provider.to_ascii_lowercase();
    if id == 129
        && matches!(
            name.as_str(),
            "disk"
                | "stornvme"
                | "storahci"
                | "storport"
                | "iastor"
                | "iastora"
                | "iastorac"
                | "iastoravc"
                | "iastorvd"
                | "microsoft-windows-storport"
        )
    {
        return Some((Kind::Reset, "存储请求超时，控制器或端口被重置"));
    }
    if name != "disk" {
        return None;
    }
    match id {
        7 => Some((Kind::Io, "驱动报告坏块")),
        9 => Some((Kind::Timeout, "设备响应超时")),
        11 => Some((Kind::Io, "驱动报告控制器 I/O 错误")),
        15 => Some((Kind::Io, "设备未就绪")),
        51 => Some((Kind::Io, "分页或缓冲 I/O 出错")),
        153 => Some((Kind::Timeout, "I/O 超时后重试")),
        157 => Some((Kind::Disconnect, "设备意外移除，需核实是否为拔盘")),
        _ => None,
    }
}

fn parse(raw: &str, previous: (i64, i64)) -> Result<Batch> {
    let mut page: Page = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .context("Windows System 日志输出格式无效")?;
    ensure!(
        page.record > 0 && page.time >= EPOCH,
        "Windows 日志缺少有效游标"
    );
    let more = page.rows.len() > LIMIT;
    // A malformed timestamp at the page boundary must not poison the cursor
    // and cause the same 512 records to be retried indefinitely.
    let (record, time) = if more {
        page.rows.truncate(LIMIT);
        page.rows
            .iter()
            .rev()
            .find_map(|row| {
                let id = row["record"].as_i64()?;
                let time = row["time"].as_i64()?;
                (id > 0 && id <= page.record && time >= EPOCH).then_some((id, time))
            })
            .context("System 分页中缺少可用游标")?
    } else {
        (page.record, page.time)
    };
    ensure!(
        page.rotated || record > previous.0 || (!more && (record, time) == previous),
        "System 日志游标不连续，保留上次游标"
    );
    let mut batch = Batch {
        cursor: format!("{record}:{time}"),
        ..Default::default()
    };
    if page.rotated {
        batch
            .gaps
            .push("System 日志轮转或清空，已从现存记录重新读取".into())
    }
    if more {
        batch
            .gaps
            .push("System 日志达到单次 512 条上限，下次继续".into())
    }
    let mut missing = 0;
    for row in page.rows {
        let Ok(r) = serde_json::from_value::<Record>(row) else {
            missing += 1;
            continue;
        };
        if r.record == 0 || r.time < EPOCH || r.provider.is_empty() {
            missing += 1;
            continue;
        }
        let Some((kind, description)) = classify(&r.provider, r.id) else {
            continue;
        };
        let mut hint = None;
        let mut serial = None;
        // 11 reports a controller error. A disk path here is context, not
        // sufficient evidence of an error attributable to that disk.
        if kind != Kind::Reset && r.id != 11 {
            let numbers: BTreeSet<_> = r.data.iter().filter_map(physical_number).collect();
            let serials: BTreeSet<_> = r
                .data
                .iter()
                .filter(|f| {
                    matches!(
                        f.name.to_ascii_lowercase().as_str(),
                        "diskserialnumber" | "serialnumber" | "deviceserialnumber"
                    )
                })
                .map(|f| f.value.trim())
                .filter(|s| {
                    !s.is_empty()
                        && !s.chars().all(|c| c == '0')
                        && !s.eq_ignore_ascii_case("unknown")
                })
                .collect();
            if numbers.len() <= 1 && serials.len() <= 1 {
                hint = numbers.first().map(|n| format!("/dev/pd{n}"));
                serial = serials.first().map(|s| s.to_string());
            }
            if hint.is_none() && serial.is_none() {
                missing += 1
            }
        }
        let device = r
            .data
            .iter()
            .map(|f| f.value.as_str())
            .find(|v| v.to_ascii_lowercase().starts_with(r"\device\"))
            .unwrap_or_default();
        batch.events.push(Event {
            key: format!("System:{}:{}", r.record, r.time),
            at: (r.time - EPOCH) / 10_000_000,
            source: format!("System/{} #{}", r.provider, r.id),
            kind,
            hint,
            serial,
            summary: format!("{description} {device}").trim_end().to_string(),
        });
    }
    if missing > 0 {
        batch.gaps.push(format!(
            "System 日志有 {missing} 条记录字段缺失或设备线索冲突"
        ))
    }
    Ok(batch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(rows: serde_json::Value) -> Result<Batch> {
        parse(
            &json!({"record":100,"time":116444736100000000i64,"rotated":false,"rows":rows})
                .to_string(),
            (0, 0),
        )
    }

    #[test]
    fn system_fields_do_not_depend_on_localized_messages() -> Result<()> {
        let b = fixture(json!([
            {"id":153,"provider":"Disk","record":94,"time":116444736020000000i64,"data":[
                {"name":"","value":r"\Device\Harddisk12\DR3"},{"name":"","value":"0x112233"},
                {"name":"DiskSerialNumber","value":" A1 "}]},
            {"id":129,"provider":"stornvme","record":95,"time":116444736050000000i64,"data":[
                {"name":"","value":r"\Device\RaidPort12"},{"name":"DiskNumber","value":"12"}]},
            {"id":157,"provider":"disk","record":96,"time":116444736060000000i64,"data":[{"name":"DiskNumber","value":"1"}]},
            {"id":129,"provider":"other","record":97,"time":116444736080000000i64}
        ]))?;
        assert_eq!(b.cursor, "100:116444736100000000");
        assert_eq!(b.events.len(), 3);
        assert!(b.gaps.is_empty());
        assert!(b.events[0].kind == Kind::Timeout);
        assert_eq!(b.events[0].at, 2);
        assert_eq!(b.events[0].hint.as_deref(), Some("/dev/pd12"));
        assert_eq!(b.events[0].serial.as_deref(), Some("A1"));
        assert!(b.events[1].kind == Kind::Reset && b.events[1].hint.is_none());
        assert!(b.events[1].summary.contains("RaidPort12"));
        assert!(b.events[2].kind == Kind::Disconnect);
        Ok(())
    }

    #[test]
    fn ambiguous_or_malformed_records_are_not_mapped() -> Result<()> {
        let b = fixture(json!([
            {"id":51,"provider":"disk","record":91,"time":116444736020000000i64,"data":[
                {"name":"","value":r"\Device\Harddisk3\DR0"},{"name":"DiskNumber","value":"4"}]},
            {"id":7,"provider":"disk","record":92,"time":116444736030000000i64,"data":[
                {"name":"","value":r"\Device\HarddiskVolume2"},{"name":"","value":"3"}]},
            {"id":9,"provider":"disk","record":93,"time":null}
        ]))?;
        assert_eq!(b.events.len(), 2);
        assert!(b.events.iter().all(|e| e.hint.is_none()));
        assert!(b.gaps[0].contains("3 条"));
        Ok(())
    }

    #[test]
    fn physical_paths_are_strict_and_controller_errors_stay_on_host() -> Result<()> {
        for path in [
            r"\\.\PhysicalDrive12",
            r"\\?\PhysicalDrive12",
            r"\??\PhysicalDrive12",
            r"\Device\Harddisk12\DR0",
        ] {
            assert_eq!(
                physical_number(&Field {
                    name: String::new(),
                    value: path.into()
                }),
                Some(12)
            );
        }
        for path in [
            r"\Device\Harddisk+12\DR0",
            r"\Device\Harddisk12\DR",
            r"\Device\RaidPort12",
            r"\\.\PhysicalDrive12\Part1",
        ] {
            assert_eq!(
                physical_number(&Field {
                    name: String::new(),
                    value: path.into()
                }),
                None
            );
        }
        let b = fixture(json!([
            {"id":11,"provider":"disk","record":1,"time":116444736020000000i64,
             "data":[{"name":"","value":r"\Device\Harddisk3\DR1"},{"name":"SerialNumber","value":"X"}]},
            {"id":153,"provider":"TaskScheduler","record":2,"time":116444736020000000i64}
        ]))?;
        assert_eq!(b.events.len(), 1);
        assert!(b.events[0].hint.is_none() && b.events[0].serial.is_none());
        assert!(b.events[0].summary.contains("Harddisk3"));
        Ok(())
    }

    #[test]
    fn reset_can_reuse_record_numbers_but_never_old_keys() -> Result<()> {
        let b = parse(
            r#"{"record":999,"time":116444736040000000,"rotated":true,"rows":[{"record":999,"time":116444736040000000,"provider":"stornvme","id":129}]}"#,
            (999, 116444736030000000),
        )?;
        assert_eq!(b.gaps.len(), 1);
        assert_eq!(b.cursor, "999:116444736040000000");
        assert_eq!(b.events[0].key, "System:999:116444736040000000");
        assert_eq!(anchor(&b.cursor), Some((999, 116444736040000000)));
        assert_eq!(anchor("-1:0"), None);
        assert_eq!(anchor("broken"), None);
        assert!(parse("{}", (0, 0)).is_err());
        assert!(
            parse(
                r#"{"record":1,"time":116444736040000000,"rotated":false,"rows":[]}"#,
                (2, EPOCH)
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn malformed_boundary_does_not_stall_or_drop_the_lookahead_record() -> Result<()> {
        let mut rows: Vec<_> = (1..=513_i64)
            .map(|id| {
                json!({
                    "record":id, "time":EPOCH+id, "provider":"stornvme", "id":129
                })
            })
            .collect();
        rows[511]["time"] = serde_json::Value::Null;
        let command_env = |cmd: &Command, name: &str| {
            cmd.get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, v)| v)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        };
        let first = read_with(Some("broken"), 90_000, |cmd| {
            assert_eq!(command_env(cmd, "DD_LIMIT"), "513");
            assert_eq!(command_env(cmd, "DD_PREVIOUS"), "0");
            assert_eq!(command_env(cmd, "DD_START"), "1970-01-01T01:00:00Z");
            Ok(json!({"record":600,"time":EPOCH+600,"rotated":false,"rows":rows}).to_string())
        })?;
        assert_eq!(first.events.len(), 511);
        assert_eq!(anchor(&first.cursor), Some((511, EPOCH + 511)));
        assert!(first.gaps.iter().any(|g| g.contains("上限")));
        assert!(first.gaps.iter().any(|g| g.contains("游标无效")));
        let second = read_with(Some(&first.cursor), 91_800, |cmd| {
            assert_eq!(command_env(cmd, "DD_PREVIOUS"), "511");
            assert_eq!(command_env(cmd, "DD_FILETIME"), (EPOCH + 511).to_string());
            Ok(
                json!({"record":600,"time":EPOCH+600,"rotated":false,"rows":&rows[511..]})
                    .to_string(),
            )
        })?;
        assert_eq!(second.events.len(), 1);
        assert_eq!(second.events[0].key, format!("System:513:{}", EPOCH + 513));
        assert_eq!(anchor(&second.cursor), Some((600, EPOCH + 600)));
        Ok(())
    }
}
