use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Device {
    pub path: String,
    #[serde(default)]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Identity {
    pub hardware: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub capacity: Option<u64>,
}

impl Identity {
    pub fn label(&self) -> String {
        format!(
            "{} / {}",
            self.model.as_deref().unwrap_or("?"),
            self.serial
                .as_deref()
                .or(self.hardware.as_deref())
                .unwrap_or("?")
        )
    }

    pub(crate) fn tuple(&self) -> Option<(&str, &str, u64)> {
        Some((
            self.model.as_deref()?,
            self.serial.as_deref()?,
            self.capacity?,
        ))
    }

    pub fn reliable(&self) -> bool {
        self.hardware.is_some() || self.tuple().is_some()
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        (self.hardware.is_some() && self.hardware == other.hardware)
            || (self.tuple().is_some() && self.tuple() == other.tuple())
    }

    pub fn merge(&self, other: &Self) -> Option<Self> {
        fn agree<T: Clone + Eq>(a: &Option<T>, b: &Option<T>) -> Option<Option<T>> {
            if a.is_some() && b.is_some() && a != b {
                None
            } else {
                Some(a.clone().or(b.clone()))
            }
        }
        Some(Self {
            hardware: agree(&self.hardware, &other.hardware)?,
            model: agree(&self.model, &other.model)?,
            serial: agree(&self.serial, &other.serial)?,
            capacity: agree(&self.capacity, &other.capacity)?,
        })
    }
}

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub enum State {
    Read,
    Partial,
    Standby,
    Denied,
    Unsupported,
    Timeout,
    Missing,
    #[default]
    Failed,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Read => "已读取",
            Self::Partial => "部分可读",
            Self::Standby => "休眠跳过",
            Self::Denied => "权限不足",
            Self::Unsupported => "设备不支持",
            Self::Timeout => "超时",
            Self::Missing => "未发现",
            Self::Failed => "读取失败",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Metric {
    pub value: i128,
    pub unit: String,
}

pub type Metrics = BTreeMap<String, Metric>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WarningCause {
    VendorHealth,
    Ata(String),
    AtaPrefailure,
    Nvme(u8),
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Reading {
    pub identity: Identity,
    pub state: State,
    pub detail: String,
    pub metrics: Metrics,
    pub warnings: Vec<String>,
    /// Both verified endpoints used the same slot. An intervening timeout
    /// there lacked identity and remains unassigned.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coverage_gap: bool,
    /// Older snapshots contain the SMART messages without their cause keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warning_causes: Vec<WarningCause>,
}

impl Reading {
    pub fn valid(&self) -> bool {
        matches!(self.state, State::Read | State::Partial) && !self.metrics.is_empty()
    }
}

pub fn local(at: i64) -> String {
    DateTime::from_timestamp(at, 0)
        .map(|t| {
            t.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string()
        })
        .unwrap_or_else(|| "时间未知".into())
}
