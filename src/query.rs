//! Shared, read-only views. Return owned data, never a live cursor to the UI.
//! Times are UTC seconds; callers format them in the local timezone.
pub use crate::history::{Comparison, Difference, compare};
use crate::{
    db::{self, Disk},
    model::{Reading, State},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, Row, params};
use std::{path::Path, time::Duration};

/// Use the requested local database only. In particular, no CREATE, schema
/// migration, config loading, lock-file creation, SMART or system API calls.
pub fn open(dir: &Path, offline: bool) -> Result<Connection> {
    let path = dir.join(if offline {
        "replay.sqlite"
    } else {
        "diskdelta.sqlite"
    });
    match path.metadata() {
        Ok(meta) if !meta.is_file() => bail!("数据库路径不是文件 {}", path.display()),
        Ok(meta) if meta.len() == 0 => bail!("暂无数据，数据库为空 {}", path.display()),
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("暂无数据，未找到 {}", path.display())
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            bail!("数据库权限不足 {}", path.display())
        }
        Err(e) => return Err(e.into()),
    }
    let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(read_error)
        .with_context(|| format!("无法读取 {}", path.display()))?;
    db.busy_timeout(Duration::from_millis(150))?;
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(read_error)?;
    ensure!(
        version == db::VERSION,
        "数据库版本不兼容，当前 {version}，需版本 {}。旧库请先使用配套 CLI 升级",
        db::VERSION
    );
    Ok(db)
}

fn read_error(e: rusqlite::Error) -> anyhow::Error {
    let note = match e.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => "数据库忙，请稍后刷新",
        Some(ErrorCode::PermissionDenied | ErrorCode::ReadOnly | ErrorCode::CannotOpen) => {
            "数据库权限不足或文件不可访问"
        }
        _ => "读取数据库失败",
    };
    anyhow::Error::new(e).context(note)
}

#[derive(Clone, Debug, Default)]
pub struct Overview {
    pub last: Option<Run>,
    pub pending: i64,
    pub disks: Vec<DiskView>,
    pub slots: Vec<Slot>,
}

#[derive(Clone, Debug)]
pub struct DiskView {
    /// For a present disk, due includes the slot's effective retry deadline.
    pub disk: Disk,
    pub present: bool,
    pub latest: Snapshot,
    pub valid: Option<Snapshot>,
    /// Current observation, independent of the latest snapshot and notification.
    pub watch_smart: bool,
    pub watch_io: bool,
    /// Required for clearance, not necessarily the metrics that triggered it.
    pub watch_fields: std::collections::BTreeMap<String, String>,
    /// Most recent saved notification, including its original timestamp and advice.
    pub alert: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Slot {
    pub snapshot: Snapshot,
    pub present: bool,
    pub retry_at: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Run {
    pub id: i64,
    pub at: i64,
    pub trigger: String,
    pub problem: String,
    pub log_gap: String,
}

/// Collection excludes log coverage and notification delivery, which have
/// their own diagnostics. An idle timer must never reuse an older reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Collection {
    Complete,
    Partial,
    Failed,
    Standby,
    SomeStandby,
    LogsOnly,
}

impl Collection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Complete => "采集完成",
            Self::Partial => "采集部分失败",
            Self::Failed => "采集失败",
            Self::Standby => "休眠跳过",
            Self::SomeStandby => "部分盘休眠跳过",
            Self::LogsOnly => "仅处理日志，未读取 SMART",
        }
    }
}

impl Run {
    pub fn collection<'a>(&self, snapshots: impl IntoIterator<Item = &'a Snapshot>) -> Collection {
        let mut readable = false;
        let mut standby = false;
        let mut incomplete = !self.problem.is_empty();
        for s in snapshots.into_iter().filter(|s| s.run == self.id) {
            if s.reading.state == State::Standby {
                standby = true;
            } else {
                readable |= s.valid;
                incomplete |= !s.valid || s.reading.state != State::Read || s.disk.is_none();
            }
        }
        match (readable, standby, incomplete) {
            (false, false, false) if self.trigger != "manual" => Collection::LogsOnly,
            (false, false, _) => Collection::Failed,
            (_, _, true) => Collection::Partial,
            (false, true, _) => Collection::Standby,
            (true, true, _) => Collection::SomeStandby,
            (true, false, _) => Collection::Complete,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub id: i64,
    pub run: i64,
    pub disk: Option<i64>,
    pub at: i64,
    pub path: String,
    pub kind: String,
    pub trigger: String,
    pub reading: Reading,
    pub valid: bool,
    pub rule: String,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct Raw {
    pub stdout: String,
    pub stderr: String,
    pub exit: i32,
}

#[derive(Clone, Debug)]
pub struct Scan {
    pub run: Run,
    pub stdout: String,
    pub stderr: String,
    pub exit: Option<i32>,
    pub timeout: bool,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceContext {
    pub observed: Option<i64>,
    pub note: String,
    pub warning: bool,
}

impl DeviceContext {
    pub fn caption(&self) -> String {
        if let Some(at) = self.observed {
            format!("设备线索 · {}    {}", crate::model::local(at), self.note)
        } else {
            format!("设备线索 · {}", self.note)
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Event {
    pub id: i64,
    pub at: i64,
    pub run: i64,
    pub found_at: Option<i64>,
    pub source: String,
    pub key: String,
    pub kind: String,
    pub summary: String,
    pub hint: Option<String>,
    pub serial: Option<String>,
    pub disk: Option<i64>,
    pub original_disk: Option<i64>,
    pub corrected_run: Option<i64>,
    pub correction: String,
    pub context: Option<DeviceContext>,
}

impl Event {
    pub fn discovery(&self) -> String {
        let when = match self.found_at {
            Some(t) if t >= self.at => crate::model::local(t),
            Some(t) => format!(
                "{}（日志时间晚于采集时间，请核对时钟）",
                crate::model::local(t)
            ),
            None => "旧记录未保存日志读取时间".into(),
        };
        format!("发现于运行 #{}  {when}", self.run)
    }
}

#[derive(Clone, Debug)]
pub struct Point {
    pub id: i64,
    pub at: i64,
    pub state: State,
    pub value: Option<i128>,
    pub unit: String,
    /// Never draw a line from the preceding point when set.
    pub break_reason: Option<&'static str>,
}

/// Seek by insertion ID for snapshots/runs, or by (occurrence, ID) for
/// events. The separate event ceiling also excludes newly ingested old events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageStart {
    id: i64,
    at: i64,
    ceiling: i64,
    offset: usize,
}

impl PageStart {
    pub fn through(id: i64) -> Self {
        Self {
            id,
            at: i64::MAX,
            ceiling: i64::MAX,
            offset: 0,
        }
    }

    /// Limit the automatic comparison to the first page's newest snapshot.
    /// Insertion order remains reliable across system clock corrections.
    pub fn latest_pair(self, db: &Connection, disk: i64) -> Result<[i64; 2]> {
        let mut stmt = db.prepare(
            "SELECT id FROM snapshots WHERE disk=? AND id<=? AND valid=1 ORDER BY id DESC LIMIT 2",
        )?;
        let mut rows = stmt.query([disk, self.id])?;
        let mut next_id = || -> Result<i64> {
            Ok(rows.next()?.context("该盘不足两次有效快照")?.get(0)?)
        };
        let newest = next_id()?;
        Ok([next_id()?, newest])
    }

    pub fn events(db: &Connection) -> Result<Self> {
        let ceiling = db.query_row("SELECT coalesce(max(id),0) FROM events", [], |r| r.get(0))?;
        Ok(Self {
            ceiling,
            ..Self::through(i64::MAX)
        })
    }

    pub fn after_event(self, last: &Event) -> Self {
        Self {
            id: last.id - 1,
            at: last.at,
            offset: 0,
            ..self
        }
    }
}

// Retain direct numeric offsets for callers jumping to a particular row.
impl From<usize> for PageStart {
    fn from(offset: usize) -> Self {
        Self {
            offset,
            ..Self::through(i64::MAX)
        }
    }
}

fn page(offset: usize, limit: usize) -> Result<()> {
    ensure!(
        (1..=500).contains(&limit) && i64::try_from(offset).is_ok(),
        "每页需 1–500 条且偏移不能越界"
    );
    Ok(())
}

const RUN: &str = "SELECT id,at,trigger,problem,log_gap FROM runs";
pub(crate) fn manual_after(db: &Connection, previous: i64) -> Result<Option<Run>> {
    Ok(db
        .query_row(
            &format!("{RUN} WHERE id>? AND trigger='manual' ORDER BY id LIMIT 1"),
            [previous],
            run_row,
        )
        .optional()?)
}

fn run_row(r: &Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: r.get(0)?,
        at: r.get(1)?,
        trigger: r.get(2)?,
        problem: r.get(3)?,
        log_gap: r.get(4)?,
    })
}

const SNAP: &str =
    "SELECT s.id,s.run,s.disk,s.at,s.path,s.kind,r.trigger,s.reading,s.valid,s.rule,s.reason
    FROM snapshots s JOIN runs r ON r.id=s.run";
fn snapshot_row(r: &Row<'_>) -> rusqlite::Result<Snapshot> {
    let reading: Reading = serde_json::from_str(&r.get::<_, String>(7)?).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(err))
    })?;
    Ok(Snapshot {
        id: r.get(0)?,
        run: r.get(1)?,
        disk: r.get(2)?,
        at: r.get(3)?,
        path: r.get(4)?,
        kind: r.get(5)?,
        trigger: r.get(6)?,
        reading,
        valid: r.get(8)?,
        rule: r.get(9)?,
        reason: r.get(10)?,
    })
}

pub fn snapshot(db: &Connection, id: i64) -> Result<Snapshot> {
    db.query_row(&format!("{SNAP} WHERE s.id=?"), [id], snapshot_row)
        .optional()
        .map_err(read_error)?
        .with_context(|| format!("未找到快照 #{id}"))
}

pub fn run_snapshots(db: &Connection, run: i64) -> Result<Vec<Snapshot>> {
    let mut stmt = db.prepare(&format!("{SNAP} WHERE s.run=? ORDER BY s.id"))?;
    stmt.query_map([run], snapshot_row)?
        .collect::<rusqlite::Result<_>>()
        .map_err(read_error)
}

/// None selects *only* unconfirmed records, even after a device reappears.
/// Never use the current occupant of a slot to identify a former occupant.
pub fn history(
    db: &Connection,
    disk: Option<i64>,
    start: impl Into<PageStart>,
    limit: usize,
) -> Result<Vec<Snapshot>> {
    let start = start.into();
    page(start.offset, limit)?;
    let mut stmt = db.prepare(&format!(
        "{SNAP} WHERE s.disk IS ? AND s.id<=? ORDER BY s.id DESC LIMIT ? OFFSET ?"
    ))?;
    stmt.query_map(
        params![disk, start.id, limit as i64, start.offset as i64],
        snapshot_row,
    )?
    .collect::<rusqlite::Result<_>>()
    .map_err(read_error)
}

pub fn raw(db: &Connection, id: i64) -> Result<Raw> {
    db.query_row(
        "SELECT raw,stderr,exit FROM snapshots WHERE id=?",
        [id],
        |r| {
            Ok(Raw {
                stdout: r.get(0)?,
                stderr: r.get(1)?,
                exit: r.get(2)?,
            })
        },
    )
    .optional()
    .map_err(read_error)?
    .with_context(|| format!("未找到快照 #{id}"))
}

pub fn scan(db: &Connection, run: i64) -> Result<Scan> {
    db.query_row("SELECT id,at,trigger,problem,log_gap,scan,scan_stderr,scan_exit,scan_timeout FROM runs WHERE id=?",
        [run],|r|Ok(Scan{run:run_row(r)?,stdout:r.get(5)?,stderr:r.get(6)?,exit:r.get(7)?,timeout:r.get(8)?}))
        .optional().map_err(read_error)?.with_context(||format!("未找到运行 #{run}"))
}

fn runs(db: &Connection, filter: &str, start: PageStart, limit: usize) -> Result<Vec<Run>> {
    page(start.offset, limit)?;
    let mut stmt = db.prepare(&format!(
        "{RUN} WHERE {filter} AND id<=? ORDER BY id DESC LIMIT ? OFFSET ?"
    ))?;
    stmt.query_map(
        params![start.id, limit as i64, start.offset as i64],
        run_row,
    )?
    .collect::<rusqlite::Result<_>>()
    .map_err(read_error)
}

pub fn gaps(db: &Connection, start: impl Into<PageStart>, limit: usize) -> Result<Vec<Run>> {
    runs(db, "log_gap<>''", start.into(), limit)
}

pub fn scans(db: &Connection, start: impl Into<PageStart>, limit: usize) -> Result<Vec<Run>> {
    runs(db, "problem<>''", start.into(), limit)
}

fn events_sql(single_disk: bool) -> String {
    let select="SELECT e.id,e.at,e.run,r.log_at,e.source,e.event_key,e.kind,e.summary,e.hint,
        e.serial,e.disk,e.original_disk,e.corrected_run,e.correction FROM events e JOIN runs r ON r.id=e.run
        WHERE (e.at,e.id)<=(?1,?2) AND e.id<=?3";
    // Two indexed streams let SQLite merge current and corrected ownership in
    // order. The second branch excludes any row already in the first.
    let rows = if single_disk {
        format!(
            "{select} AND e.disk=?4 UNION ALL
                {select} AND e.original_disk=?4 AND e.disk IS NOT ?4"
        )
    } else {
        select.to_owned()
    };
    format!("{rows} ORDER BY 2 DESC,1 DESC LIMIT ?5 OFFSET ?6")
}

pub fn events(
    db: &Connection,
    disk: Option<i64>,
    start: impl Into<PageStart>,
    limit: usize,
) -> Result<Vec<Event>> {
    let start = start.into();
    page(start.offset, limit)?;
    let mut stmt = db.prepare(&events_sql(disk.is_some()))?;
    let mut rows: Vec<Event> = stmt
        .query_map(
            params![
                start.at,
                start.id,
                start.ceiling,
                disk,
                limit as i64,
                start.offset as i64
            ],
            |r| {
                Ok(Event {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    run: r.get(2)?,
                    found_at: r.get(3)?,
                    source: r.get(4)?,
                    key: r.get(5)?,
                    kind: r.get(6)?,
                    summary: r.get(7)?,
                    hint: r.get(8)?,
                    serial: r.get(9)?,
                    disk: r.get(10)?,
                    original_disk: r.get(11)?,
                    corrected_run: r.get(12)?,
                    correction: r.get(13)?,
                    context: None,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()
        .map_err(read_error)?;
    // A version 8 database can predate the optional Windows evidence cache.
    // Keep the indexed seek above unchanged and fetch only visible evidence.
    if !rows.is_empty() && db.table_exists(None, "windows_event_context")? {
        let mut query =
            db.prepare("SELECT observed,note,warning FROM windows_event_context WHERE event=?")?;
        for event in &mut rows {
            event.context = query
                .query_row([event.id], |r| {
                    Ok(DeviceContext {
                        observed: r.get(0)?,
                        note: r.get(1)?,
                        warning: r.get(2)?,
                    })
                })
                .optional()
                .map_err(read_error)?;
        }
    }
    Ok(rows)
}

/// Compose reads on one SQLite snapshot. Nested queries join the caller's
/// transaction. Only owned values leave the worker for display.
pub fn consistent<T>(db: &Connection, query: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    if !db.is_autocommit() {
        return query(db);
    }
    let tx = db.unchecked_transaction().map_err(read_error)?;
    let data = query(&tx)?;
    tx.commit().map_err(read_error)?;
    Ok(data)
}

pub fn overview(db: &Connection) -> Result<Overview> {
    consistent(db, |tx| {
        let last = tx
            .query_row(&format!("{RUN} ORDER BY id DESC LIMIT 1"), [], run_row)
            .optional()
            .map_err(read_error)?;
        let pending = tx.query_row(
            "SELECT count(*) FROM notifications WHERE delivered_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        let mut view = Overview {
            last,
            pending,
            ..Default::default()
        };
        // Show newly missing paths once. Older removals remain in history and
        // the known disk list, without rendering one warning for every old slot.
        let mut active_slots = std::collections::HashMap::new();
        let mut slots = tx.prepare(
            "SELECT present,retry_at,last_snapshot FROM slots WHERE last_snapshot IS NOT NULL
             AND (present OR last_snapshot IN (SELECT id FROM snapshots WHERE run=?))
             ORDER BY path,kind",
        )?;
        let mut rows = slots.query([view.last.as_ref().map(|r| r.id)])?;
        let mut by_id = tx.prepare(&format!("{SNAP} WHERE s.id=?"))?;
        while let Some(r) = rows.next()? {
            let present = r.get(0)?;
            let retry_at = r.get(1)?;
            let snapshot = by_id.query_row([r.get::<_, i64>(2)?], snapshot_row)?;
            if present && snapshot.disk.is_some() {
                active_slots.insert(snapshot.id, retry_at);
            }
            view.slots.push(Slot {
                present,
                retry_at,
                snapshot,
            });
        }
        let mut newest =
            tx.prepare(&format!("{SNAP} WHERE s.disk=? ORDER BY s.id DESC LIMIT 1"))?;
        let mut valid_reading = tx.prepare(&format!(
            "{SNAP} WHERE s.disk=? AND s.valid ORDER BY s.id DESC LIMIT 1"
        ))?;
        let mut message =
            tx.prepare("SELECT body FROM notifications WHERE disk=? ORDER BY id DESC LIMIT 1")?;
        let mut watch =
            tx.prepare("SELECT watch_smart,watch_io,watch_fields FROM disks WHERE id=?")?;
        for mut disk in db::disks(tx)? {
            let Some(latest) = newest.query_row([disk.id], snapshot_row).optional()? else {
                continue;
            };
            // A partial scan may retain the same disk's former slot. Only
            // the slot of the displayed observation can supply its retry.
            let slot = active_slots.get(&latest.id);
            let present = slot.is_some();
            disk.due = crate::cadence::effective_due(disk.due, slot.copied().flatten());
            let valid = if latest.valid {
                Some(latest.clone())
            } else {
                valid_reading
                    .query_row([disk.id], snapshot_row)
                    .optional()?
            };
            let alert = message.query_row([disk.id], |r| r.get(0)).optional()?;
            let (watch_smart, watch_io, watch_fields) = if disk.watch {
                let (smart, io, fields) = watch.query_row([disk.id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
                })?;
                (smart, io, serde_json::from_str(&fields)?)
            } else {
                Default::default()
            };
            view.disks.push(DiskView {
                disk,
                present,
                latest,
                valid,
                watch_smart,
                watch_io,
                watch_fields,
                alert,
            });
        }
        Ok(view)
    })
}

/// Convert one newest-first history page to insertion order. Missing, failed
/// and incompatible samples remain visible as breaks; do not infer a zero.
pub fn trend(history: &[Snapshot], key: &str) -> Vec<Point> {
    let mut points = Vec::with_capacity(history.len());
    let mut prior: Option<&Snapshot> = None;
    for s in history.iter().rev() {
        let metric = s.reading.metrics.get(key);
        let old = prior.and_then(|p| p.reading.metrics.get(key));
        let valid = s.valid && s.reading.valid();
        let value = metric.filter(|_| valid).map(|m| m.value);
        let break_reason = if s.disk.is_none() {
            Some("身份待确认")
        } else if !valid {
            Some("采集无效")
        } else if metric.is_none() {
            Some("字段缺失")
        } else if s.reading.coverage_gap {
            Some("同路径有待确认超时，采集覆盖缺口")
        } else if let Some(p) = prior {
            if s.disk != p.disk {
                Some("不同硬盘")
            } else if !p.valid || !p.reading.valid() || old.is_none() {
                Some("前次缺少有效值")
            } else if s.at <= p.at || s.id <= p.id {
                Some("时间未前进")
            } else if let Some((a, b)) = old.zip(metric) {
                if a.unit != b.unit {
                    Some("单位变化")
                } else if crate::analysis::counter(key) && b.value < a.value {
                    Some("计数器重置")
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        points.push(Point {
            id: s.id,
            at: s.at,
            state: s.reading.state,
            value,
            unit: metric.map_or_else(String::new, |m| m.unit.clone()),
            break_reason,
        });
        prior = Some(s);
    }
    points
}

#[cfg(feature = "app")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    Raw(i64),
    Scan(i64),
}

/// Write both streams directly into the final UTF-8 buffer. SQLite's
/// incremental BLOB API also supports TEXT columns. No large intermediate
/// strings, open handles or additional queries when turning a text page.
#[cfg(feature = "app")]
pub fn evidence_text(db: &Connection, source: Evidence) -> Result<String> {
    consistent(db, |db| {
        let (id, table, err, out, heading) = match source {
            Evidence::Raw(id) => {
                let exit: i32 = db
                    .query_row("SELECT exit FROM snapshots WHERE id=?", [id], |r| r.get(0))
                    .optional()
                    .map_err(read_error)?
                    .with_context(|| format!("未找到快照 #{id}"))?;
                (
                    id,
                    "snapshots",
                    "stderr",
                    "raw",
                    format!("快照 #{id}    退出码 {exit}\nstderr\n"),
                )
            }
            Evidence::Scan(id) => {
                let (exit, timeout, problem): (Option<i32>, bool, String) = db
                    .query_row(
                        "SELECT scan_exit,scan_timeout,problem FROM runs WHERE id=?",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()
                    .map_err(read_error)?
                    .with_context(|| format!("未找到运行 #{id}"))?;
                let exit = exit.map_or_else(|| "未知".into(), |n| n.to_string());
                let timeout = if timeout { "超时" } else { "" };
                (
                    id,
                    "runs",
                    "scan_stderr",
                    "scan",
                    format!("运行 #{id}    退出码 {exit}   {timeout}\n{problem}\nstderr\n"),
                )
            }
        };
        let stderr = db
            .blob_open("main", table, err, id, true)
            .map_err(read_error)?;
        let stdout = db
            .blob_open("main", table, out, id, true)
            .map_err(read_error)?;
        let divider = b"\nstdout\n";
        let mut bytes = heading.into_bytes();
        bytes.try_reserve_exact(stderr.len() + divider.len() + stdout.len())?;
        for (prefix, stream) in [(&[][..], stderr), (&divider[..], stdout)] {
            bytes.extend_from_slice(prefix);
            let start = bytes.len();
            bytes.resize(start + stream.len(), 0);
            if !stream.is_empty() {
                stream
                    .read_at_exact(&mut bytes[start..], 0)
                    .map_err(read_error)?;
            }
        }
        Ok(String::from_utf8(bytes)?)
    })
}

#[test]
fn event_pages_seek_without_full_scans_or_sorting() -> Result<()> {
    use rusqlite::StatementStatus;
    let db = db::open(Path::new(":memory:"))?;
    db.execute_batch(
        "INSERT INTO disks(id,identity,due) VALUES(1,'{}',0);
         INSERT INTO runs(at,trigger,scan,problem) VALUES(0,'manual','','');
         WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<256)
         INSERT INTO events(at,run,source,event_key,kind,summary,disk,original_disk)
         SELECT n/4,1,'test',n,'Io','',iif(n%2,1,NULL),iif(n%2,NULL,1) FROM seq;",
    )?;
    for single in [false, true] {
        let mut stmt = db.prepare(&events_sql(single))?;
        let ids = stmt
            .query_map([8, 32, 256, 1, 25, 0], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(ids, (8..=32).rev().collect::<Vec<_>>());
        assert_eq!(stmt.get_status(StatementStatus::Sort), 0);
        assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
    }
    Ok(())
}
