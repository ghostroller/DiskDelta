//! Each refresh owns a short-lived read-only connection. No database or OS
//! handles survive between updates. Only explicit commands reload the data.
use crate::query::{self, *};
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub dir: PathBuf,
    pub offline: bool,
}

impl Source {
    pub fn new(dir: Option<PathBuf>, offline: bool) -> Self {
        let dir = dir.unwrap_or_else(crate::config::default_dir);
        Self {
            dir: std::path::absolute(&dir).unwrap_or(dir),
            offline,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Overview,
    History,
    Events,
    Settings,
}

pub use crate::query::Evidence;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub tab: Tab,
    pub disk: Option<i64>,
    pub unconfirmed: bool,
    pub pages: Vec<PageStart>,
    pub pair: [Option<i64>; 2],
    pub mode: usize,
    pub event_view: usize,
}

impl Filter {
    pub fn show(&mut self, tab: Tab, disk: Option<i64>) {
        *self = Self {
            tab,
            disk,
            ..Default::default()
        };
    }
}
pub const PAGE: usize = 25;
const TREND_LIMIT: usize = 120;

// The first seek key freezes the automatic pair as new snapshots arrive.
// An explicit refresh clears the keys, even if the newest ID is unchanged.
struct Scope {
    source: Source,
    first: PageStart,
    pair: [Option<i64>; 2],
    mode: usize,
}

// A selection belongs to this exact overview. A refresh, tab change or
// directory change drops its receiver together with the old page.
struct DiskRead {
    disk: i64,
    result: mpsc::Receiver<Result<Vec<Snapshot>>>,
}

impl DiskRead {
    fn start(source: &Source, row: &DiskView) -> Self {
        let source = source.clone();
        let disk = row.disk.id;
        let latest = row.latest.id;
        let (send, result) = mpsc::channel();
        std::thread::spawn(move || {
            // Anchor history to the displayed row. A scheduled check may have
            // appended snapshots since the overview was last refreshed.
            let history = query::open(&source.dir, source.offline).and_then(|db| {
                let history =
                    query::history(&db, Some(disk), PageStart::through(latest), TREND_LIMIT + 1)?;
                anyhow::ensure!(
                    history.first().is_some_and(|s| s.id == latest),
                    "找不到对应的快照，请刷新总览"
                );
                Ok(history)
            });
            let _ = send.send(history);
        });
        Self { disk, result }
    }
}

#[derive(Default)]
pub struct Page {
    pub home: Overview,
    pub selected: Option<i64>,
    pub history: Vec<Snapshot>,
    disk_read: Option<DiskRead>,
    pub detail_error: Option<String>,
    pub comparison: Option<Result<Arc<Comparison>>>,
    scope: Option<Scope>,
    pub events: Vec<Event>,
    pub runs: Vec<Run>,
    pub more: bool,
    pub current: Option<PageStart>,
    pub next: Option<PageStart>,
}

impl Page {
    pub fn reading_disk(&self) -> bool {
        self.disk_read.is_some()
    }

    // Selection is an intent. Only a completed read may replace the
    // snapshot set, its disk label and the truncation flag together.
    pub fn displayed_disk(&self) -> Option<i64> {
        if self.reading_disk() || self.detail_error.is_some() {
            self.history.first().and_then(|s| s.disk)
        } else {
            self.selected
        }
    }

    pub fn select_disk(&mut self, source: &Source, disk: i64) -> bool {
        let Some(row) = self.home.disks.iter().find(|d| d.disk.id == disk) else {
            return false;
        };
        if self.selected == Some(disk) && self.detail_error.is_none() {
            return false;
        }
        let already_displayed = self.displayed_disk() == Some(disk);
        self.selected = Some(disk);
        self.detail_error = None;
        if already_displayed {
            self.disk_read = None;
            return true;
        }
        // Keep at most one detail query running for this page. Further clicks
        // update the selection immediately; only the last one needs a query.
        self.disk_read
            .get_or_insert_with(|| DiskRead::start(source, row));
        true
    }

    pub fn poll_disk(&mut self, source: &Source) -> bool {
        let Some(read) = &self.disk_read else {
            return false;
        };
        let result = match read.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("读取线程中断")),
        };
        if self.selected != Some(read.disk) {
            self.disk_read = self
                .home
                .disks
                .iter()
                .find(|d| Some(d.disk.id) == self.selected)
                .map(|row| DiskRead::start(source, row));
            return false;
        }
        self.disk_read = None;
        match result {
            Ok(mut history) => {
                self.more = history.len() > TREND_LIMIT;
                history.truncate(TREND_LIMIT);
                self.history = history;
            }
            Err(error) => self.detail_error = Some(format!("{error:#}")),
        }
        true
    }

    // The displayed page stays in place while the worker reads the next
    // page. Share just the matching successful comparison, never a DB handle.
    pub fn reuse(&self, source: &Source, f: &Filter) -> Option<Arc<Comparison>> {
        let scope = self.scope.as_ref()?;
        if f.tab == Tab::History
            && !f.unconfirmed
            && self.selected == f.disk
            && scope.source == *source
            && f.pages.first() == Some(&scope.first)
            && f.pair == scope.pair
            && f.mode == scope.mode
        {
            self.comparison.as_ref()?.as_ref().ok().cloned()
        } else {
            None
        }
    }
}

pub fn load(source: &Source, f: &Filter, previous: Option<Arc<Comparison>>) -> Result<Page> {
    let db = query::open(&source.dir, source.offline)?;
    query::consistent(&db, |db| {
        let mut home = query::overview(db)?;
        home.disks
            .sort_by_key(|d| (!d.present, !d.disk.watch, d.disk.id));
        let selected = if f.unconfirmed || f.tab == Tab::Events {
            f.disk
        } else {
            f.disk.or_else(|| home.disks.first().map(|d| d.disk.id))
        };
        let mut data = Page {
            home,
            selected,
            ..Default::default()
        };
        let n = match f.tab {
            Tab::Overview => TREND_LIMIT,
            _ => PAGE,
        };
        let start = match f.pages.last() {
            Some(start) => *start,
            None if f.tab == Tab::Events && f.event_view == 0 => PageStart::events(db)?,
            None => PageStart::through(i64::MAX),
        };
        match f.tab {
            Tab::Overview | Tab::History if selected.is_some() || f.tab == Tab::History => {
                data.history = query::history(db, selected, start, n + 1)?;
                data.more = data.history.len() > n;
                data.history.truncate(n);
                if f.tab == Tab::History
                    && let Some(id) = selected
                    && f.pair[0].is_some() == f.pair[1].is_some()
                {
                    data.comparison = Some(if let Some(c) = previous {
                        Ok(c)
                    } else {
                        let selection = match f.pair {
                            [Some(a), Some(b)] => Ok([a, b]),
                            _ => f.pages.first().unwrap_or(&start).latest_pair(db, id),
                        };
                        selection
                            .and_then(|[a, b]| {
                                query::compare(db, id, Some(a), Some(b), f.mode == 1, f.mode == 2)
                            })
                            .map(Arc::new)
                    });
                }
            }
            Tab::Events => {
                match f.event_view {
                    1 => data.runs = query::gaps(db, start, n + 1)?,
                    2 => data.runs = query::scans(db, start, n + 1)?,
                    _ => data.events = query::events(db, selected, start, n + 1)?,
                };
                data.more = data.runs.len() > n || data.events.len() > n;
                data.runs.truncate(n);
                data.events.truncate(n);
            }
            _ => {}
        }
        if f.tab == Tab::History || f.tab == Tab::Events {
            if f.tab == Tab::Events && f.event_view == 0 {
                data.current = Some(start);
                if data.more {
                    data.next = data.events.last().map(|row| start.after_event(row));
                }
            } else {
                let mut ids = data
                    .history
                    .iter()
                    .map(|s| s.id)
                    .chain(data.runs.iter().map(|r| r.id));
                data.current = ids.next().map(PageStart::through);
                if data.more {
                    data.next = ids.next_back().map(|id| PageStart::through(id - 1));
                }
            }
        }
        if data.comparison.as_ref().is_some_and(Result::is_ok)
            && let Some(first) = f.pages.first().copied().or(data.current)
        {
            data.scope = Some(Scope {
                source: source.clone(),
                first,
                pair: f.pair,
                mode: f.mode,
            });
        }
        Ok(data)
    })
}

pub fn trigger(t: &str) -> &str {
    match t {
        "boot" => "开机",
        "manual" => "手动",
        "timer" => "定时",
        _ => t,
    }
}
pub fn metric(key: &str) -> &str {
    match key {
        "media_errors" => "介质错误",
        "critical_warning" => "严重警告位",
        "health_passed" => "厂商健康检查",
        "reallocated" => "重映射扇区",
        "pending" => "待处理扇区",
        "offline_uncorrectable" => "离线不可纠正扇区",
        "crc_errors" => "CRC 错误",
        "command_timeout" => "命令超时",
        "temperature" => "温度",
        "temperature_limit" => "温度上限",
        "temperature_min" => "温度下限",
        "spare_threshold" => "备用空间阈值",
        "percentage_used" => "寿命消耗",
        "percentage_used_threshold" => "寿命消耗阈值",
        "available_spare" => "可用备用空间",
        "data_units_written" => "写入数据单元",
        "data_units_read" => "读取数据单元",
        "power_on_hours" => "通电时长",
        "unsafe_shutdowns" => "非正常关机",
        "lbas_read" => "读取 LBA",
        "lbas_written" => "写入 LBA",
        _ => key,
    }
}

pub fn unit_name(unit: &str) -> &str {
    match unit {
        "count" => "次",
        "sectors" => "扇区",
        "h" => "小时",
        "bool" => "布尔值",
        "bits" => "位掩码",
        _ => unit,
    }
}

pub fn reason_line(line: &str) -> String {
    if let Some((k, rest)) = line.split_once(' ')
        && metric(k) != k
    {
        let text = rest
            .replace(" count ", " 次 ")
            .replace(" sectors ", " 扇区 ");
        if k == "health_passed" {
            text.split_once(" bool ")
                .map(|(_, desc)| desc.to_owned())
                .unwrap_or(text)
        } else {
            format!("{}    {}", metric(k), text.replace(" bits ", "  "))
        }
    } else {
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{collect::Replay, db, engine};

    #[test]
    fn cross_page_comparison_is_stable_until_refresh() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let s = Source {
            dir: tmp.path().into(),
            offline: true,
        };
        let mut conn = db::open(&s.dir.join("replay.sqlite"))?;
        let mut input: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
        let config = Default::default();
        let mut check = || {
            input.at += 60;
            engine::check(&mut conn, &config, "manual", Some(&input))
        };
        for _ in 0..50 {
            check()?;
        }
        let mut f = Filter {
            tab: Tab::History,
            disk: Some(1),
            ..Default::default()
        };
        let page = load(&s, &f, None)?;
        f.pages.push(page.current.unwrap());

        f.pages.push(page.next.unwrap());
        check()?;
        let newest = page.history[0].id;
        let cached = page.reuse(&s, &f).expect("same automatic selection");
        // Reuse and a cold read of the same range must also agree after
        // another process appends a newer sample.
        let old = load(&s, &f, Some(cached))?.comparison.unwrap()?;
        assert_eq!((old.from.id, old.to.id), (49, 50));
        let second = load(&s, &f, None)?;
        assert_eq!(
            second.history.iter().map(|s| s.id).collect::<Vec<_>>(),
            (1..=25).rev().collect::<Vec<_>>()
        );
        assert!(!second.more);
        let automatic = second.comparison.unwrap()?;
        assert_eq!((automatic.from.id, automatic.to.id), (49, 50));
        f.pair = [Some(second.history[24].id), Some(newest)];
        f.pages.pop();
        let back = load(&s, &f, None)?;
        assert_eq!(back.history[0].id, 50);
        let comparison = back.comparison.unwrap()?;
        assert_eq!((comparison.from.id, comparison.to.id), (1, 50));
        f.pages.clear();
        f.pair = [None; 2];
        let refreshed = load(&s, &f, None)?;
        assert_eq!(refreshed.history[0].id, 51);
        assert_eq!(refreshed.comparison.unwrap()?.to.id, 51);
        Ok(())
    }
}
