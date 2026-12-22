//! Each refresh owns a short-lived read-only connection. No database or OS
//! handles survive between updates, and there is no timer in the desktop app.
use anyhow::Result;
use diskdelta::query::{self, *};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub dir: PathBuf,
    pub offline: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Overview,
    History,
    Events,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    Raw(i64),
    Scan(i64),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub tab: Tab,
    pub disk: Option<i64>,
    pub unconfirmed: bool,
    pub offset: usize,
    pub pair: [Option<i64>; 2],
    pub mode: usize,
    pub event_view: usize,
    pub evidence: Option<Evidence>,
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
#[derive(Default)]
pub struct Page {
    pub home: Overview,
    pub selected: Option<i64>,
    pub history: Vec<Snapshot>,
    pub comparison: Option<Result<Comparison>>,
    pub events: Vec<Event>,
    pub runs: Vec<Run>,
    pub evidence: Option<String>,
    pub more: bool,
}

pub fn load(source: &Source, f: &Filter) -> Result<Page> {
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
            Tab::Overview => 120,
            _ => PAGE,
        };
        match f.tab {
            Tab::Overview | Tab::History if selected.is_some() || f.tab == Tab::History => {
                data.history = query::history(db, selected, f.offset, n + 1)?;
                data.more = data.history.len() > n;
                data.history.truncate(n);
                if f.tab == Tab::History
                    && let Some(id) = selected
                    && f.pair[0].is_some() == f.pair[1].is_some()
                {
                    data.comparison = Some(query::compare(
                        db,
                        id,
                        f.pair[0],
                        f.pair[1],
                        f.mode == 1,
                        f.mode == 2,
                    ));
                }
            }
            Tab::Events => {
                match f.event_view {
                    1 => data.runs = query::gaps(db, f.offset, n + 1)?,
                    2 => data.runs = query::scans(db, f.offset, n + 1)?,
                    _ => data.events = query::events(db, selected, f.offset, n + 1)?,
                };
                data.more = data.runs.len() > n || data.events.len() > n;
                data.runs.truncate(n);
                data.events.truncate(n);
            }
            _ => {}
        }
        data.evidence = match f.evidence {
            None => None,
            Some(Evidence::Raw(id)) => {
                let r = query::raw(db, id)?;
                Some(format!(
                    "快照 #{id}    退出码 {}\nstderr\n{}\nstdout\n{}",
                    r.exit, r.stderr, r.stdout
                ))
            }
            Some(Evidence::Scan(id)) => {
                let r = query::scan(db, id)?;
                Some(format!(
                    "运行 #{id}    退出码 {}   {}\n{}\nstderr\n{}\nstdout\n{}",
                    r.exit.map_or_else(|| "未知".into(), |e| e.to_string()),
                    if r.timeout { "超时" } else { "" },
                    r.run.problem,
                    r.stderr,
                    r.stdout
                ))
            }
        };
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
