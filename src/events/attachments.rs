//! Enrich Windows events with contemporaneous observations. This is a
//! display-only cache: none of these fields are used for disk attribution.
use super::Batch;
use crate::{process, query::DeviceContext};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::PathBuf,
    process::Command,
};

const SECOND: i64 = 10_000_000;
const EPOCH: i64 = 116444736000000000;
const WINDOW: i64 = 86400;
const HISTORY: i64 = 7 * 86400;

#[derive(Clone, Debug)]
pub(super) struct Annotation {
    source: String,
    key: String,
    context: DeviceContext,
    retry: bool,
}

#[derive(Deserialize, Default)]
struct Logs {
    partitions: Channel,
    devices: Channel,
    storage: Channel,
    boots: Channel,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Channel {
    error: Option<String>,
    rows: Vec<Row>,
}

#[derive(Deserialize, Default)]
struct Row {
    id: u32,
    record: u64,
    time: i64,
    fields: BTreeMap<String, String>,
}

impl Row {
    fn get(&self, name: &str) -> &str {
        self.fields.get(name).map_or("", |v| v.trim())
    }
    fn number(&self, name: &str) -> Option<u32> {
        self.get(name).parse().ok().filter(|n| *n != u32::MAX)
    }
    fn valid(&self) -> bool {
        self.get("Capacity").parse::<u64>().is_ok_and(|n| n > 0)
            && matches!(self.get("OfflineReason"), "" | "0")
            && self.number("DiskNumber").is_some()
    }
    fn usb(&self) -> bool {
        self.number("BusType") == Some(7)
            || self
                .get("ParentId")
                .to_ascii_lowercase()
                .starts_with("usb\\")
    }
}

#[derive(Clone, Copy)]
enum Link {
    Disk(u32),
    Adapter(u32),
}

struct Target {
    source: String,
    key: String,
    time: i64,
    link: Option<Link>,
}

impl Target {
    fn new(source: &str, key: &str, hint: Option<&str>, summary: &str) -> Option<Self> {
        let time = key
            .strip_prefix("System:")?
            .split_once(':')?
            .1
            .parse::<i64>()
            .ok()?;
        if time < EPOCH {
            return None;
        }
        let link = if source.ends_with(" #129") {
            let device = summary.to_ascii_lowercase();
            device
                .split_whitespace()
                .find_map(|s| s.strip_prefix(r"\device\raidport"))
                .and_then(|port| port.parse().ok())
                .map(Link::Adapter)
        } else if source.to_ascii_lowercase().starts_with("system/disk #") {
            hint.and_then(|s| s.strip_prefix("/dev/pd"))
                .and_then(|v| v.parse().ok())
                .map(Link::Disk)
        } else {
            return None;
        };
        Some(Self {
            source: source.into(),
            key: key.into(),
            time,
            link,
        })
    }
    fn seconds(&self) -> i64 {
        (self.time - EPOCH) / SECOND
    }
}

fn load(start: i64, end: i64) -> Result<Logs> {
    let utc = |at| -> Result<_> {
        Ok(chrono::DateTime::from_timestamp(at, 0)
            .context("无效的日志时间")?
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    };
    let shell = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let raw = process::checked(
        Command::new(shell)
            .args([
                "-NonInteractive",
                "-NoProfile",
                "-Command",
                include_str!("attachments.ps1"),
            ])
            .env("DD_FROM", utc(start - WINDOW)?)
            .env("DD_TO", utc(end + 1)?),
    )?;
    Ok(serde_json::from_str(raw.trim_start_matches('\u{feff}'))?)
}

fn warning(message: &str) -> DeviceContext {
    DeviceContext {
        observed: None,
        warning: true,
        note: message.into(),
    }
}

impl Logs {
    fn describe(&self, t: &Target) -> DeviceContext {
        let Some(link) = t.link else {
            return warning("事件缺少唯一的物理盘号或端口号，无法核对设备。");
        };
        if self.partitions.error.is_some() || self.boots.error.is_some() {
            return warning("分区或启动日志不可用或超过读取上限，无法核对设备。");
        }
        let start = self
            .boots
            .rows
            .iter()
            .filter(|r| r.time <= t.time)
            .map(|r| r.time)
            .max()
            .unwrap_or(0)
            .max(t.time - WINDOW * SECOND);
        let candidates: Vec<_> = self
            .partitions
            .rows
            .iter()
            .filter(|r| {
                (start..=t.time).contains(&r.time)
                    && match link {
                        Link::Disk(n) => r.number("DiskNumber") == Some(n),
                        Link::Adapter(n) => r.number("Adapter") == Some(n),
                    }
            })
            .collect();
        let Some(p) = candidates.iter().copied().max_by_key(|r| r.time) else {
            return warning("事件前 24 小时内未找到同次启动的相应分区记录。");
        };
        let Some(disk) = p.number("DiskNumber").filter(|_| p.valid()) else {
            return warning("最近分区记录显示设备已离线或缺少容量与盘号。");
        };
        let parent = p.get("ParentId");
        let model = p.get("Model");
        // A reused number, multi-LUN adapter, or later zero-capacity record
        // invalidates a unique match. A RaidPort number alone is never proof.
        if candidates.iter().any(|r| {
            r.number("DiskNumber") != Some(disk)
                || !r.get("ParentId").eq_ignore_ascii_case(parent)
                || r.get("Model") != model
                || (r.time == p.time && (!r.valid() || r.get("Capacity") != p.get("Capacity")))
        }) || self
            .partitions
            .rows
            .iter()
            .any(|r| r.number("DiskNumber") == Some(disk) && r.time > p.time && r.time <= t.time)
            || (t.source.eq_ignore_ascii_case("System/UASPStor #129") && !p.usb())
        {
            return warning("物理盘号或适配器对应多个设备，或记录冲突，无法区分设备。");
        }
        let related = |r: &&Row| r.time >= (p.time - 120 * SECOND).max(start) && r.time <= t.time;
        // Corroborate the parent using exact PnP instance IDs in memory.
        // Only record numbers and service labels leave this function.
        let children = self
            .devices
            .rows
            .iter()
            .filter(related)
            .filter(|r| {
                r.id == 400
                    && !parent.is_empty()
                    && r.get("ParentDeviceInstanceId").eq_ignore_ascii_case(parent)
                    && r.get("DriverName").eq_ignore_ascii_case("disk.inf")
                    && !r.get("DeviceInstanceId").is_empty()
                    && matches!(r.get("Status"), "0" | "0x0")
            })
            .map(|r| (r.get("DeviceInstanceId").to_ascii_lowercase(), r))
            .collect::<BTreeMap<_, _>>();
        if children.len() > 1 {
            return warning("同一 PnP 父设备下有多个磁盘实例，无法区分设备。");
        }
        if self.devices.rows.iter().filter(related).any(|r| {
            r.id == 420
                && r.time >= p.time
                && children.contains_key(&r.get("DeviceInstanceId").to_ascii_lowercase())
        }) {
            return warning("PnP 已记录对应磁盘实例被移除，无法确认同一连接。");
        }
        let mut pnp = self
            .devices
            .rows
            .iter()
            .filter(related)
            .filter(|r| {
                !parent.is_empty() && r.get("DeviceInstanceId").eq_ignore_ascii_case(parent)
            })
            .collect::<Vec<_>>();
        pnp.sort_by_key(|r| r.time);
        if pnp
            .iter()
            .any(|r| r.time >= p.time && (r.id == 420 || r.time > p.time + 120 * SECOND))
        {
            return warning("分区记录后出现设备移除或重新配置，无法确认同一连接。");
        }
        let storage = self
            .storage
            .rows
            .iter()
            .filter(|r| {
                r.time >= (p.time - 2 * SECOND).max(start)
                    && r.time <= t.time
                    && r.number("DeviceNumber") == Some(disk)
                    && !r.get("Model").is_empty()
                    && !model.is_empty()
            })
            .collect::<Vec<_>>();
        if storage
            .iter()
            .any(|r| !r.get("Model").eq_ignore_ascii_case(model))
        {
            return warning("Storage-ClassPnP 与分区记录中的设备型号冲突，无法确认同一设备。");
        }
        let mut parts = vec![format!(
            "分区 1006 · 记录 {}，Windows 物理盘 {disk}",
            p.record
        )];
        if p.usb() {
            parts.push("USB".into());
        }
        for name in ["Manufacturer", "Model"] {
            let value = p.get(name);
            if !value.is_empty() && !value.eq_ignore_ascii_case("NULL") {
                parts.push(
                    value
                        .replace(char::is_control, " ")
                        .chars()
                        .take(60)
                        .collect(),
                );
            }
        }
        if let Ok(size) = p.get("Capacity").parse::<u64>() {
            parts.push(if size >= 1_000_000_000_000 {
                format!("{:.2} TB", size as f64 / 1e12)
            } else {
                format!("{:.1} GB", size as f64 / 1e9)
            });
        }
        if let Some(adapter) = p.number("Adapter") {
            parts.push(format!("适配器 {adapter}"));
        }
        let mut uncertain = false;
        if let Some(device) = pnp.iter().rev().find(|r| {
            r.id == 410
                && matches!(r.get("Status"), "0" | "0x0")
                && r.time.abs_diff(p.time) <= 120 * SECOND as u64
        }) {
            let service = if device.get("ServiceName").eq_ignore_ascii_case("UASPStor") {
                " · UASPStor"
            } else {
                ""
            };
            parts.push(format!("Kernel-PnP 410 · 记录 {}{service}", device.record));
            if let Some(child) = children.values().next()
                && child.time.abs_diff(p.time) <= 120 * SECOND as u64
            {
                parts.push(format!("磁盘实例 400 · 记录 {}", child.record));
            }
        } else if p.usb() {
            parts.push("未核实同一 USB 实例的 PnP 启动记录".into());
            uncertain = true;
        }
        if let Some(r) = storage.iter().max_by_key(|r| r.time) {
            parts.push(format!(
                "同号同型号 Storage-ClassPnP {} · 记录 {}",
                r.id, r.record
            ));
        }
        if self.devices.error.is_some() || self.storage.error.is_some() {
            parts.push("部分 PnP 日志不可用或超过上限".into());
            uncertain = true;
        }
        if matches!(link, Link::Adapter(_)) {
            parts.push("仅端口号与时间吻合，不能据此归盘".into());
        } else if p.usb() {
            parts.push("USB 信息可能来自硬盘盒，无法确认盒内盘身份".into());
        }
        DeviceContext {
            observed: Some((p.time - EPOCH) / SECOND),
            note: parts.join(" · "),
            warning: uncertain,
        }
    }
}

pub(super) fn collect(db: &Connection, now: i64, batch: &mut Batch) -> Result<()> {
    collect_with(db, now, batch, load)
}

fn collect_with(
    db: &Connection,
    now: i64,
    batch: &mut Batch,
    load: impl FnOnce(i64, i64) -> Result<Logs>,
) -> Result<()> {
    let mut targets = batch
        .events
        .iter()
        .filter_map(|e| Target::new(&e.source, &e.key, e.hint.as_deref(), &e.summary))
        .collect::<Vec<_>>();
    // Upgrade existing System rows without changing their original payload,
    // discovery time or assignment. Keep work bounded even on busy machines.
    let existing = db.table_exists(None, "windows_event_context")?;
    let join = if existing {
        "LEFT JOIN windows_event_context c ON c.event=e.id"
    } else {
        ""
    };
    let pending = if existing {
        "AND (c.event IS NULL OR c.tries<3)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT e.source,e.event_key,e.hint,e.summary FROM events e {join}
        WHERE e.at>=? AND (e.source LIKE 'System/disk #%' OR e.source LIKE 'System/% #129')
        {pending} ORDER BY e.at DESC,e.id DESC LIMIT 512"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([now.saturating_sub(HISTORY)])?;
    while let Some(r) = rows.next()? {
        if let Some(t) = Target::new(
            &r.get::<_, String>(0)?,
            &r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?.as_deref(),
            &r.get::<_, String>(3)?,
        ) {
            targets.push(t);
        }
    }
    let mut keys = BTreeSet::new();
    targets.retain(|t| {
        t.seconds() >= now.saturating_sub(HISTORY)
            && t.seconds() <= now.saturating_add(60)
            && keys.insert((t.source.clone(), t.key.clone()))
    });
    let Some(first) = targets.iter().map(Target::seconds).min() else {
        return Ok(());
    };
    let last = targets.iter().map(Target::seconds).max().unwrap_or(first);
    let logs = load(first, last);
    let retry = logs.as_ref().map_or(true, |l| {
        [&l.partitions, &l.devices, &l.storage, &l.boots]
            .iter()
            .any(|c| c.error.as_deref() == Some("unavailable"))
    });
    for t in targets {
        let context = if super::paths::in_rollback(db, t.seconds())? {
            warning("系统时间回拨，无法核对当时的设备。")
        } else if let Ok(l) = &logs {
            l.describe(&t)
        } else {
            warning("读取 Windows 设备历史失败，请检查诊断日志和权限。")
        };
        batch.attachments.push(Annotation {
            source: t.source,
            key: t.key,
            context,
            retry,
        });
    }
    Ok(())
}

pub(super) fn store(db: &Connection, annotations: Vec<Annotation>) -> Result<()> {
    if annotations.is_empty() {
        return Ok(());
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS windows_event_context(
        event INTEGER PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
        observed INTEGER, note TEXT NOT NULL, warning INTEGER NOT NULL, tries INTEGER NOT NULL
    )",
    )?;
    let mut insert = db.prepare(
        "INSERT INTO windows_event_context(event,observed,note,warning,tries)
        SELECT id,?3,?4,?5,?6 FROM events WHERE source=?1 AND event_key=?2
        ON CONFLICT(event) DO UPDATE SET observed=excluded.observed,note=excluded.note,
        warning=excluded.warning,tries=CASE WHEN excluded.tries=3 THEN 3 ELSE tries+1 END
        WHERE tries<3",
    )?;
    for a in annotations {
        insert.execute(params![
            a.source,
            a.key,
            a.context.observed,
            a.context.note,
            a.context.warning,
            if a.retry { 1 } else { 3 }
        ])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db, events, query};
    use std::path::Path;

    const AT: i64 = 200000;
    fn row(id: u32, offset: i64, fields: &[(&str, &str)]) -> Row {
        Row {
            id,
            record: 42,
            time: EPOCH + (AT + offset) * SECOND,
            fields: fields.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
        }
    }
    fn logs() -> Logs {
        let mut logs = Logs::default();
        logs.partitions.rows.push(row(
            1006,
            -100,
            &[
                ("DiskNumber", "2"),
                ("ParentId", "USB\\Bridge\\private-instance"),
                ("Adapter", "3"),
                ("Capacity", "2000000000000"),
                ("Manufacturer", "Vendor"),
                ("Model", "Enclosure"),
                ("BusType", "7"),
            ],
        ));
        logs.devices.rows.push(row(
            410,
            -100,
            &[
                ("DeviceInstanceId", "USB\\BRIDGE\\PRIVATE-INSTANCE"),
                ("Status", "0x0"),
                ("ServiceName", "UASPStor"),
            ],
        ));
        logs.devices.rows.push(row(
            400,
            -100,
            &[
                ("ParentDeviceInstanceId", "USB\\BRIDGE\\PRIVATE-INSTANCE"),
                ("DeviceInstanceId", "SCSI\\PRIVATE-DISK"),
                ("DriverName", "disk.inf"),
                ("Status", "0x0"),
            ],
        ));
        logs.storage.rows.push(row(
            506,
            -30,
            &[("DeviceNumber", "2"), ("Model", "Enclosure ")],
        ));
        logs
    }
    fn reset() -> Target {
        Target::new(
            "System/UASPStor #129",
            &format!("System:17:{}", EPOCH + AT * SECOND),
            None,
            r"\Device\RaidPort3",
        )
        .unwrap()
    }
    #[test]
    fn attachment_hints_require_compatible_time_path_and_instance() {
        let t = reset();
        let note = logs().describe(&t);
        assert_eq!(note.observed, Some(AT - 100));
        assert!(!note.warning && !note.note.to_lowercase().contains("private"));
        for expected in [
            "Enclosure",
            "2.00 TB",
            "Kernel-PnP 410",
            "磁盘实例 400",
            "UASPStor",
            "Storage-ClassPnP 506",
            "适配器 3",
            "不能据此归盘",
        ] {
            assert!(note.note.contains(expected), "{}", note.note);
        }
        for case in 0..10 {
            let mut l = logs();
            match case {
                0 => l.boots.rows.push(row(12, -20, &[])),
                1 => l.partitions.rows[0].time = t.time + 1,
                2 => l.partitions.rows[0].time = t.time - (WINDOW + 1) * SECOND,
                3 => l.devices.rows.push(row(
                    420,
                    -3,
                    &[("DeviceInstanceId", "USB\\Bridge\\private-instance")],
                )),
                4 => {
                    l.partitions
                        .rows
                        .push(row(1006, -5, &[("DiskNumber", "2"), ("Adapter", "4")]))
                }
                5 => l.partitions.rows.push(row(
                    1006,
                    -4,
                    &[("DiskNumber", "3"), ("Adapter", "3"), ("Capacity", "10")],
                )),
                6 => {
                    l.storage
                        .rows
                        .push(row(506, -3, &[("DeviceNumber", "2"), ("Model", "Other")]))
                }
                7 => l.partitions.error = Some("limit".into()),
                8 => l.devices.rows.push(row(
                    420,
                    -10,
                    &[("DeviceInstanceId", "scsi\\private-disk")],
                )),
                _ => {
                    l.partitions.rows[0]
                        .fields
                        .insert("Capacity".into(), "0".into());
                }
            }
            let c = l.describe(&t);
            assert!(
                c.warning && c.observed.is_none() && !c.note.contains("Enclosure"),
                "case {case}"
            );
        }
        let mut other = logs();
        other.devices.rows[0]
            .fields
            .insert("DeviceInstanceId".into(), "USB\\Other".into());
        let note = other.describe(&t);
        assert!(note.warning && !note.note.contains("UASPStor"));
    }

    fn existing() -> Result<Connection> {
        let db = db::open(Path::new(":memory:"))?;
        db.execute(
            "INSERT INTO runs(at,trigger,scan,problem) VALUES(?,'manual','','')",
            [AT],
        )?;
        db.execute(
            "INSERT INTO events(source,event_key,at,kind,hint,summary,run) VALUES('System/disk #153',?,?,'Timeout','/dev/pd2','old',1)",
            params![format!("System:13:{}", EPOCH+AT*SECOND),AT])?;
        Ok(db)
    }
    #[test]
    fn backfill_context_preserves_payload_assignments_and_replay_boundaries() -> Result<()> {
        let db = existing()?;
        assert!(query::events(&db, None, 0, 25)?[0].context.is_none());
        assert!(!db.table_exists(None, "windows_event_context")?);
        let t = reset();
        let mut batch = Batch {
            events: vec![events::Event {
                at: AT,
                key: t.key,
                kind: events::Kind::Reset,
                source: t.source,
                summary: r"\Device\RaidPort3".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        collect_with(&db, AT, &mut batch, |_, _| Ok(logs()))?;
        let e = events::ingest(
            &db,
            1,
            AT,
            batch,
            &[],
            &Default::default(),
            &Default::default(),
        )?;
        assert!(!e.gap && e.affected.is_empty());
        let rows = query::events(&db, None, 0, 25)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].summary, "old");
        assert!(rows.iter().all(|e| {
            e.disk.is_none() && e.context.as_ref().unwrap().note.contains("Enclosure")
        }));
        assert!(rows[0].hint.is_none());
        collect_with(&db, AT, &mut Batch::default(), |_, _| {
            panic!("no diagnostic query on idle checks")
        })?;
        let replay: Batch = serde_json::from_str(r#"{"attachments":[{"key":"spoof"}]}"#)?;
        assert!(replay.attachments.is_empty());
        Ok(())
    }

    #[test]
    fn optional_channel_failure_stops_retrying_and_never_loses_system_rows() -> Result<()> {
        let db = existing()?;
        for _ in 0..3 {
            let mut batch = Batch::default();
            collect_with(&db, AT, &mut batch, |_, _| anyhow::bail!("access denied"))?;
            assert_eq!(batch.attachments.len(), 1);
            store(&db, batch.attachments)?;
        }
        collect_with(&db, AT, &mut Batch::default(), |_, _| {
            panic!("bounded retries")
        })?;
        let row = &query::events(&db, None, 0, 25)?[0];
        assert_eq!(row.summary, "old");
        assert!(row.context.as_ref().unwrap().warning);
        Ok(())
    }
}
