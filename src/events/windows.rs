//! Read a bounded page in record order. Record IDs are scoped to the System log
//! and can be reused after clearing it, so retain the cursor's FILETIME as well.
use super::{Batch, Event, Kind};
use crate::process;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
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
$previous = [long]$env:DD_PREVIOUS
$end = [long]$env:DD_UASP_END
if ($end -gt 0) {
    $anchor = Page ('*[System[EventRecordID={0}]]' -f $end) $false 1
    $rotated = !$anchor -or $anchor.time -ne [long]$env:DD_FILETIME
    $rows = @()
    if (!$rotated) {
        $range = "EventRecordID > {0} and EventRecordID <= {1} and TimeCreated[@SystemTime >= '{2}']" -f $previous, $end, $env:DD_START
        $ids = "EventID=129 and Provider[@Name='UASPStor' or @Name='UASPSTOR' or @Name='uaspstor']"
        $rows = @(Page ('*[System[{0} and {1}]]' -f $range, $ids) $false ([int]$env:DD_LIMIT) $true)
    }
    @{record=$end; time=[long]$env:DD_FILETIME; rotated=$rotated; rows=$rows} | ConvertTo-Json -Compress -Depth 6
    return
}
$head = Page '*' $true 1
if (!$head) { throw 'System log has no records' }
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
pub(super) const UASP_CURSOR: &str = "windows-uaspstor-129";
const DONE: &str = "done";

fn anchor(cursor: &str) -> Option<(i64, i64)> {
    let (record, time) = cursor.split_once(':')?;
    let id = record.parse().ok()?;
    let filetime = time.parse().ok()?;
    (id > 0 && filetime >= EPOCH).then_some((id, filetime))
}

fn command(previous: i64, filetime: i64, start: i64, end: i64) -> Result<Command> {
    let start = chrono::DateTime::from_timestamp(start, 0)
        .context("Windows 日志查询时间越界")?
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let shell = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = Command::new(shell);
    cmd.args(["-NonInteractive", "-NoProfile", "-Command", SCRIPT])
        .env("DD_PREVIOUS", previous.to_string())
        .env("DD_FILETIME", filetime.to_string())
        .env("DD_UASP_END", end.to_string())
        .env("DD_LIMIT", (LIMIT + 1).to_string())
        .env("DD_START", start);
    Ok(cmd)
}

pub(super) fn read(db: &Connection, cursor: Option<&str>, now: i64) -> Result<Batch> {
    read_both(db, cursor, now, process::checked)
}

fn read_with(
    cursor: Option<&str>,
    now: i64,
    invoke: impl FnOnce(&mut Command) -> Result<String>,
) -> Result<Batch> {
    let cursor = cursor.filter(|s| !s.is_empty());
    let (previous, filetime) = cursor.and_then(anchor).unwrap_or_default();
    let raw = invoke(&mut command(
        previous,
        filetime,
        now.saturating_sub(86400),
        0,
    )?)
    .context("Windows System 日志读取失败，请检查 PowerShell 及日志权限")?;
    let mut batch = parse(&raw, (previous, filetime))?;
    if cursor.is_some() && previous == 0 {
        batch
            .gaps
            .push("System 日志游标无效，仅回查最近 24 小时".into());
    }
    Ok(batch)
}

// v0.2.4 passed UASPStor #129 records while advancing the normal cursor. Freeze
// the old high-water mark so a busy System log can never extend this repair.
#[derive(Deserialize, Serialize)]
struct Backfill {
    start: i64,
    end: i64,
    filetime: i64,
    after: i64,
    failures: u8,
}

impl Backfill {
    fn page(&self, invoke: impl FnOnce(&mut Command) -> Result<String>) -> Result<Option<Batch>> {
        let raw = invoke(&mut command(
            self.after,
            self.filetime,
            self.start,
            self.end,
        )?)?;
        let page: Page = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        if page.rotated {
            return Ok(None);
        }
        ensure!(
            (page.record, page.time) == (self.end, self.filetime),
            "补读日志的终点已变化"
        );
        Ok(Some(parse_page(page, (self.after, 0))?))
    }
}

fn read_both(
    db: &Connection,
    cursor: Option<&str>,
    now: i64,
    mut invoke: impl FnMut(&mut Command) -> Result<String>,
) -> Result<Batch> {
    // A second process gives the incremental read its full output and time
    // budgets. A failed historical query never discards a good current page.
    let mut batch = read_with(cursor, now, &mut invoke)?;
    let saved: Option<String> = db
        .query_row(
            "SELECT token FROM log_cursor WHERE source=?",
            [UASP_CURSOR],
            |r| r.get(0),
        )
        .optional()?;
    if saved.as_deref() == Some(DONE) {
        return Ok(batch);
    }
    batch.windows_uasp = Some(DONE.into());
    let mut progress = if let Some(token) = saved {
        let Ok(p) = serde_json::from_str::<Backfill>(&token) else {
            batch.gaps.push("UASPStor 补读游标无效，已停止回查".into());
            return Ok(batch);
        };
        p
    } else {
        let Some((end, filetime)) = cursor.and_then(anchor) else {
            // Fresh installs already included UASPStor in the first 24 hours.
            return Ok(batch);
        };
        let first: i64 = db
            .query_row("SELECT at FROM runs ORDER BY id LIMIT 1", [], |r| r.get(0))
            .optional()?
            .unwrap_or(now);
        Backfill {
            start: first
                .min(now)
                .saturating_sub(86400)
                .max(now.saturating_sub(7 * 86400)),
            end,
            filetime,
            after: 0,
            failures: 0,
        }
    };
    if progress.after < 0 || progress.after >= progress.end || progress.filetime < EPOCH {
        batch.gaps.push("UASPStor 补读范围无效，已停止回查".into());
        return Ok(batch);
    }
    match progress.page(invoke) {
        Ok(Some(history)) => {
            batch.events.extend(history.events);
            batch.gaps.extend(
                history
                    .gaps
                    .into_iter()
                    .map(|s| format!("UASPStor 补读　{s}")),
            );
            let (last, _) = anchor(&history.cursor).expect("validated page cursor");
            if last == progress.end {
                return Ok(batch);
            }
            progress.after = last;
            progress.failures = 0;
        }
        Ok(None) => {
            batch
                .gaps
                .push("System 日志轮转或清空，UASPStor 旧记录已无法完整核实".into());
            return Ok(batch);
        }
        Err(e) => {
            if progress.failures >= 2 {
                batch.gaps.push(format!(
                    "UASPStor 补读连续失败三次，已停止回查，请检查日志权限。{e:#}"
                ));
                return Ok(batch);
            }
            progress.failures += 1;
            batch.gaps.push(format!(
                "UASPStor 补读失败，下次重试，请检查日志权限。{e:#}"
            ));
        }
    }
    batch.windows_uasp = Some(serde_json::to_string(&progress)?);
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
    if id == 129 && name == "uaspstor" {
        return Some((Kind::Reset, "USB 存储请求超时，控制器或端口被重置"));
    }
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
    let page: Page = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .context("Windows System 日志输出格式无效")?;
    parse_page(page, previous)
}

fn parse_page(mut page: Page, previous: (i64, i64)) -> Result<Batch> {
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

    fn command_env(cmd: &Command, name: &str) -> String {
        cmd.get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, v)| v)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    }

    const NOW: i64 = 10 * 86400;

    fn time(id: i64) -> i64 {
        EPOCH + (NOW - 2000 + id) * 10_000_000
    }

    fn usb(id: i64) -> serde_json::Value {
        json!({"id":129, "provider":"UASPStor", "record":id, "time":time(id), "data":[
            {"name":"", "value":r"\Device\RaidPort3"},
            {"name":"DiskNumber", "value":"3"},
            {"name":"SerialNumber", "value":"A"}
        ]})
    }

    fn page(end: i64, rows: serde_json::Value) -> String {
        json!({"record":end,"time":time(end),"rotated":false,"rows":rows}).to_string()
    }

    fn commit(db: &Connection, batch: Batch) -> Result<()> {
        db.execute(
            "INSERT INTO runs(at,trigger,scan,problem) VALUES(?,'manual','','')",
            [NOW],
        )?;
        let evidence = crate::events::ingest(
            db,
            db.last_insert_rowid(),
            NOW,
            batch,
            &[],
            &Default::default(),
            &Default::default(),
        )?;
        assert!(evidence.affected.is_empty() && evidence.repeated.is_empty());
        Ok(())
    }

    #[test]
    fn new_install_reads_uaspstor_as_host_resets_without_extra_queries() -> Result<()> {
        let db = crate::db::open(":memory:".as_ref())?;
        let batch = read_both(&db, None, NOW, |cmd| {
            assert_eq!(command_env(cmd, "DD_UASP_END"), "0");
            assert_eq!(command_env(cmd, "DD_START"), "1970-01-10T00:00:00Z");
            Ok(page(7, json!([usb(7)])))
        })?;
        let e = &batch.events[0];
        assert_eq!(e.source, "System/UASPStor #129");
        assert_eq!(e.kind, Kind::Reset);
        assert!(e.summary.contains("USB") && e.summary.contains("RaidPort3"));
        assert!(e.hint.is_none() && e.serial.is_none());
        assert!(classify("uaspstor", 129).is_some());
        assert!(classify("UASPStor", 153).is_none());
        let cursor = batch.cursor.clone();
        commit(&db, batch)?;
        let next = read_both(&db, Some(&cursor), NOW, |cmd| {
            assert_eq!(command_env(cmd, "DD_UASP_END"), "0");
            Ok(page(7, json!([])))
        })?;
        assert!(next.events.is_empty() && next.gaps.is_empty() && next.windows_uasp.is_none());
        Ok(())
    }

    #[test]
    fn upgrade_pages_the_frozen_history_alongside_normal_reads_and_deduplicates() -> Result<()> {
        let mut db = crate::db::open(":memory:".as_ref())?;
        db.execute_batch("INSERT INTO runs(at,trigger,scan,problem) VALUES(1,'manual','','')")?;
        let old = format!("600:{}", time(600));
        let first = read_both(&db, Some(&old), NOW, |cmd| {
            if command_env(cmd, "DD_UASP_END") == "0" {
                assert_eq!(command_env(cmd, "DD_PREVIOUS"), "600");
                return Ok(page(601, json!([usb(601)])));
            }
            assert_eq!(command_env(cmd, "DD_UASP_END"), "600");
            assert_eq!(command_env(cmd, "DD_FILETIME"), time(600).to_string());
            assert_eq!(command_env(cmd, "DD_PREVIOUS"), "0");
            assert_eq!(command_env(cmd, "DD_START"), "1970-01-04T00:00:00Z");
            assert_eq!(command_env(cmd, "DD_LIMIT"), "513");
            Ok(page(600, (1..=513).map(usb).collect()))
        })?;
        assert_eq!(first.events.len(), 513);
        assert_eq!(anchor(&first.cursor), Some((601, time(601))));
        assert!(
            first
                .gaps
                .iter()
                .any(|s| s.contains("UASPStor") && s.contains("上限"))
        );
        let tx = db.transaction()?;
        commit(&tx, first.clone())?;
        tx.rollback()?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM log_cursor", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        commit(&db, first.clone())?;
        let second = read_both(&db, Some(&first.cursor), NOW + 3600, |cmd| {
            if command_env(cmd, "DD_UASP_END") == "0" {
                assert_eq!(command_env(cmd, "DD_PREVIOUS"), "601");
                return Ok(page(602, json!([usb(602)])));
            }
            assert_eq!(command_env(cmd, "DD_UASP_END"), "600");
            assert_eq!(command_env(cmd, "DD_PREVIOUS"), "512");
            assert_eq!(command_env(cmd, "DD_START"), "1970-01-04T00:00:00Z");
            Ok(page(600, json!([usb(513)])))
        })?;
        assert_eq!(second.events.len(), 2);
        assert_eq!(second.windows_uasp.as_deref(), Some(DONE));
        assert!(second.gaps.is_empty());
        commit(&db, second.clone())?;
        commit(&db, second)?;
        assert_eq!(
            db.query_row(
                "SELECT count(*),count(disk),count(hint),count(serial) FROM events",
                [],
                |r| Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?
                ))
            )?,
            (515, 0, 0, 0)
        );
        assert_eq!(
            db.query_row(
                "SELECT token FROM log_cursor WHERE source=?",
                [std::env::consts::OS],
                |r| r.get::<_, String>(0)
            )?,
            format!("602:{}", time(602))
        );
        Ok(())
    }

    #[test]
    fn empty_history_and_rotation_finish_and_permission_errors_have_bounded_retries() -> Result<()>
    {
        for mode in ["empty", "cleared", "denied", "retry"] {
            let db = crate::db::open(":memory:".as_ref())?;
            db.execute(
                "INSERT INTO runs(at,trigger,scan,problem) VALUES(?,'manual','','')",
                [NOW - 86400],
            )?;
            let mut cursor = format!("7:{}", time(7));
            let mut attempts = 0;
            for id in 8..=11 {
                let batch = read_both(&db, Some(&cursor), NOW, |cmd| {
                    if command_env(cmd, "DD_UASP_END") == "0" {
                        return Ok(page(id, json!([usb(id)])));
                    }
                    assert_eq!(command_env(cmd, "DD_UASP_END"), "7");
                    assert_eq!(command_env(cmd, "DD_START"), "1970-01-09T00:00:00Z");
                    attempts += 1;
                    match mode {
                        "cleared" => {
                            Ok(json!({"record":7,"time":time(7),"rotated":true,"rows":[]})
                                .to_string())
                        }
                        "retry" if attempts == 2 => Ok(page(7, json!([usb(5)]))),
                        "retry" | "denied" => anyhow::bail!("Access denied"),
                        _ => Ok(page(7, json!([]))),
                    }
                })?;
                assert_eq!(anchor(&batch.cursor), Some((id, time(id))));
                assert_eq!(
                    batch.events.len(),
                    if mode == "retry" && id == 9 { 2 } else { 1 }
                );
                if id == 8 {
                    assert_eq!(batch.gaps.is_empty(), mode == "empty");
                }
                cursor = batch.cursor.clone();
                commit(&db, batch)?;
            }
            assert_eq!(
                attempts,
                match mode {
                    "denied" => 3,
                    "retry" => 2,
                    _ => 1,
                }
            );
        }
        Ok(())
    }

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
