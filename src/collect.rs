use crate::{
    config::Config,
    model::{Device, Reading, State},
    process::{self, Output},
    smart,
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{path::Path, process::Command};

#[derive(Debug, Deserialize)]
pub struct Replay {
    pub at: i64,
    pub devices: Vec<Fixture>,
    #[serde(flatten)]
    pub logs: crate::events::Batch,
}

#[derive(Debug, Deserialize)]
pub struct Fixture {
    #[serde(flatten)]
    pub device: Device,
    pub raw: serde_json::Value,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub exit: i32,
    #[serde(default)]
    pub timeout: bool,
}

impl Replay {
    pub fn load(path: &Path) -> Result<Self> {
        let fixture: Self = serde_json::from_reader(std::fs::File::open(path)?)?;
        ensure!((0..=253402300799).contains(&fixture.at), "回放时间超出范围");
        Ok(fixture)
    }
}

pub struct Capture {
    pub device: Device,
    pub at: i64,
    pub reading: Reading,
    pub output: Output,
    pub event_path: Option<String>,
}

pub fn scan(cfg: &Config, replay: Option<&Replay>) -> Result<(Vec<Device>, String)> {
    if let Some(replay) = replay {
        let devices: Vec<_> = replay.devices.iter().map(|f| f.device.clone()).collect();
        return Ok((devices.clone(), serde_json::to_string(&devices)?));
    }
    let out = process::run(
        Command::new(&cfg.smartctl).args(["--scan", "-j"]),
        cfg.timeout_seconds,
    )?;
    ensure!(!out.timeout, "smartctl 扫描超时");
    ensure!(
        out.exit == 0,
        "smartctl 扫描失败 {} {} {}",
        out.exit,
        out.stderr,
        out.stdout
    );
    Ok((smart::scan(&out.stdout)?, out.stdout))
}

pub fn read(cfg: &Config, device: Device, replay: Option<&Replay>) -> Capture {
    let result = if let Some(replay) = replay {
        let f = replay
            .devices
            .iter()
            .find(|f| f.device.path == device.path && f.device.kind == device.kind)
            .unwrap();
        Ok(Output {
            stdout: f
                .raw
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| f.raw.to_string()),
            stderr: f.stderr.clone(),
            exit: f.exit,
            timeout: f.timeout,
        })
    } else {
        process::run(
            Command::new(&cfg.smartctl).args(smart::args(&device)),
            cfg.timeout_seconds,
        )
    };
    let output = result.unwrap_or_else(|e| Output {
        stderr: format!("{e:#}"),
        exit: -1,
        ..Output::default()
    });
    let mut reading = smart::parse(&output.stdout, &output.stderr, output.exit);
    let mut event_path = None;
    if cfg!(target_os = "macos")
        && replay.is_none()
        && device.kind.starts_with("nvme")
        && let (Some(model), Some(serial)) = (&reading.identity.model, &reading.identity.serial)
        && let Ok(registry) = process::checked(Command::new("/usr/sbin/ioreg").args([
            "-r",
            "-c",
            "IONVMeBlockStorageDevice",
            "-d",
            "3",
            "-l",
            "-w0",
        ]))
        && let Some((size, path)) = mac_media(&registry, model, serial)
    {
        reading.identity.capacity.get_or_insert(size);
        event_path = path;
    }
    if output.timeout {
        reading.state = State::Timeout;
        reading.detail = "smartctl 查询超时".into();
    }
    Capture {
        event_path,
        device,
        at: replay.map_or_else(|| chrono::Utc::now().timestamp(), |r| r.at),
        reading,
        output,
    }
}

// Apple NVMe smartctl may omit namespace size. Only use a unique, whole IOMedia
// child of a block device whose serial and product BOTH match the SMART record.
pub fn mac_media(registry: &str, model: &str, serial: &str) -> Option<(u64, Option<String>)> {
    let mut matches = registry.split("\n+-o ").filter_map(|node| {
        let info = node
            .lines()
            .find(|line| line.contains("\"Device Characteristics\" = "))?;
        let field = |name: &str| {
            info.split_once(&format!("\"{name}\"=\""))?
                .1
                .split_once('"')
                .map(|p| p.0.trim())
        };
        if field("Serial Number")? != serial || field("Product Name")? != model {
            return None;
        }
        let mut media = node.split("<class IOMedia,").skip(1);
        let disk = media.next()?;
        if media.next().is_some() || !disk.contains("\"Whole\" = Yes") {
            return None;
        }
        let path = disk
            .split_once("\"BSD Name\" = \"")
            .and_then(|(_, tail)| tail.split_once('"'))
            .map(|(name, _)| format!("/dev/{name}"));
        let size = disk
            .split_once("\"Size\" = ")?
            .1
            .lines()
            .next()?
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)?;
        Some((size, path))
    });
    let size = matches.next()?;
    matches.next().is_none().then_some(size)
}

#[test]
fn mac_missing_capacity_requires_unique_match() {
    let node = "\n+-o NS\n \"Device Characteristics\" = {\"Serial Number\"=\"s\",\"Product Name\"=\"m\"}\n <class IOMedia,\n \"Whole\" = Yes\n \"Size\" = 512";
    assert_eq!(mac_media(node, "m", "s"), Some((512, None)));
    assert_eq!(mac_media(node, "m", "other"), None);
    assert_eq!(mac_media(&node.repeat(2), "m", "s"), None);
}
