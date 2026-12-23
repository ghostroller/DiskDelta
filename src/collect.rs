use crate::{
    config::Config,
    model::{Device, Reading, State},
    process::{self, Output},
    smart,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{path::Path, process::Command};

#[derive(Debug, Deserialize)]
pub struct Replay {
    pub at: i64,
    pub devices: Vec<Fixture>,
    pub scan: Option<Output>,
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
    pub enumerated: bool,
    pub device: Device,
    pub at: i64,
    pub reading: Reading,
    pub output: Output,
    pub event_path: Option<String>,
}

pub struct Scan {
    pub devices: Vec<Device>,
    pub output: Output,
    pub warning: Option<String>,
}

#[derive(Debug)]
struct FailedScan(Output);

impl std::fmt::Display for FailedScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("smartctl 扫描失败")
    }
}

/// A malformed reply still belongs to this run, even when no devices were found.
pub fn scan_output(scanned: &Result<Scan>) -> Option<&Output> {
    match scanned {
        Ok(scan) => Some(&scan.output),
        Err(e) => e.downcast_ref::<FailedScan>().map(|e| &e.0),
    }
}

pub fn scan(cfg: &Config, replay: Option<&Replay>) -> Result<Scan> {
    if let Some(replay) = replay {
        if let Some(output) = &replay.scan {
            let scan = parse_scan(output.clone().bounded())?;
            for d in &scan.devices {
                if !replay
                    .devices
                    .iter()
                    .any(|f| f.device.path == d.path && f.device.kind == d.kind)
                {
                    return Err(
                        anyhow::anyhow!("缺少对应的设备回放数据 {} [{}]", d.path, d.kind)
                            .context(FailedScan(scan.output)),
                    );
                }
            }
            return Ok(scan);
        }
        let devices: Vec<_> = replay.devices.iter().map(|f| f.device.clone()).collect();
        return Ok(Scan {
            output: Output {
                stdout: serde_json::to_string(&devices)?,
                ..Default::default()
            },
            devices,
            warning: None,
        });
    }
    parse_scan(
        process::capture(
            Command::new(&cfg.smartctl).args(["--scan", "-j"]),
            cfg.timeout_seconds,
        )
        .with_context(crate::config::tool_hint)?,
    )
}

fn parse_scan(output: Output) -> Result<Scan> {
    match parse_devices(&output) {
        Ok((devices, warning)) => Ok(Scan {
            devices,
            warning,
            output,
        }),
        Err(e) => Err(e.context(FailedScan(output))),
    }
}

// Keep full streams in the evidence columns. A verbose diagnostic must not
// be copied into every history page, issue signature and desktop notification.
fn shorten(text: &mut String) {
    if let Some((end, _)) = text.char_indices().nth(512) {
        text.truncate(end);
        text.push_str("…（详见原始输出）");
    }
}

fn parse_devices(out: &Output) -> Result<(Vec<Device>, Option<String>)> {
    let mut notes = Vec::new();
    if out.timeout {
        notes.push("smartctl 扫描超时".to_string());
    }
    if out.exit != 0 {
        notes.push(format!("smartctl exit={}", out.exit));
    }
    if !out.stderr.trim().is_empty() {
        notes.push(out.stderr.trim().chars().take(512).collect());
    }
    ensure!(!out.truncated, "{}", notes.join(" / "));
    let (devices, warning) =
        smart::scan(&out.stdout).with_context(|| format!("解析采集结果 {}", notes.join(" / ")))?;
    if let Some(mut text) = warning
        && !notes.contains(&text)
    {
        shorten(&mut text);
        notes.push(text);
    }
    ensure!(
        !devices.is_empty() || notes.is_empty(),
        "{}",
        notes.join(" / ")
    );
    let warning = (!notes.is_empty()).then(|| format!("扫描可能不完整 {}", notes.join(" / ")));
    Ok((devices, warning))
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
            truncated: false,
        }
        .bounded())
    } else {
        process::capture(
            Command::new(&cfg.smartctl).args(smart::args(&device)),
            cfg.timeout_seconds,
        )
    };
    let mut output = result.unwrap_or_else(|e| Output {
        stderr: format!("{e:#}"),
        exit: -1,
        ..Output::default()
    });
    let at = replay.map_or_else(|| chrono::Utc::now().timestamp(), |r| r.at);
    let (mut reading, sct) =
        smart::parse_with_sct(&output.stdout, &output.stderr, output.exit, Some(&device));
    if replay.is_none()
        && !output.timeout
        && !output.truncated
        && let Some(kind) = sct
    {
        // Preserve explicit bridge/port parameters. For auto-detected SATA
        // use the resolved type, so autodetection cannot wake a sleeping disk.
        let kind = match device.kind.as_str() {
            "" | "scsi" => &kind,
            auto if auto.split(',').any(|part| part == "auto") => &kind,
            explicit => explicit,
        };
        supplement_sct(cfg, &device.path, kind, &mut reading, &mut output.stderr);
    }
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
    if cfg!(target_os = "linux") && replay.is_none() {
        event_path = crate::events::linux_nvme_path(&device.path, &reading.identity);
    }
    if output.truncated {
        reading.state = State::Failed;
    } else {
        // Bound appended diagnostics only after classifying the primary stream.
        output = output.bounded();
    }
    if output.timeout {
        reading.state = State::Timeout;
        reading.detail = format!("smartctl 查询超时 {}", reading.detail);
    }
    shorten(&mut reading.detail);
    Capture {
        enumerated: true,
        event_path,
        device,
        at,
        reading,
        output,
    }
}

// Keep this optional log separate: bridge errors set the same exit bit as a
// failed SMART read and a hung SCT query must not lose the completed snapshot.
fn supplement_sct(
    cfg: &Config,
    path: &str,
    kind: &str,
    reading: &mut Reading,
    diagnostic: &mut String,
) {
    use std::fmt::Write;
    // The second no-check status also stops on unknown/unsupported power mode.
    let args = [
        "-j",
        "-i",
        "-n",
        "standby,3,5",
        "-l",
        "scttemphist",
        "-d",
        kind,
        "--",
        path,
    ];
    let result = process::capture(
        Command::new(&cfg.smartctl).args(args),
        cfg.timeout_seconds.min(5),
    );
    let _ = writeln!(diagnostic, "\n[smartctl -l scttemphist]");
    match result {
        Ok(out) => {
            let used = out.exit == 0
                && !out.timeout
                && !out.truncated
                && smart::apply_sct(reading, &out.stdout);
            let _ = writeln!(
                diagnostic,
                "exit={} timeout={} used={}\nstderr\n{}\nstdout\n{}",
                out.exit, out.timeout, used, out.stderr, out.stdout
            );
        }
        Err(e) => {
            let _ = writeln!(diagnostic, "{e:#}");
        }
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

#[test]
fn partial_enumeration_preserves_accessible_devices() {
    let scan = parse_scan(Output {
        stdout: r#"{"devices":[{"name":"/dev/sda"}]}"#.into(),
        exit: 2,
        stderr: "permission denied".into(),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(scan.devices[0].path, "/dev/sda");
    assert!(scan.warning.unwrap().contains("permission denied"));
    assert!(
        parse_scan(Output {
            stdout: r#"{"devices":[]}"#.into(),
            timeout: true,
            ..Default::default()
        })
        .is_err()
    );
}
