use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub smartctl: PathBuf,
    pub timeout_seconds: u64,
    pub normal_minutes: i64,
    pub watch_minutes: i64,
    pub retry_minutes: i64,
    pub stable_checks: u32,
    pub remind_hours: i64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            smartctl: find_smartctl(),
            timeout_seconds: 20,
            normal_minutes: 360,
            watch_minutes: 30,
            retry_minutes: 60,
            stable_checks: 3,
            remind_hours: 24,
        }
    }
}

fn find_smartctl() -> PathBuf {
    let paths = [
        "/opt/homebrew/bin/smartctl",
        "/usr/local/sbin/smartctl",
        "/usr/local/bin/smartctl",
        "/usr/sbin/smartctl",
        "/usr/bin/smartctl",
        r"C:\Program Files\smartmontools\bin\smartctl.exe",
    ];
    paths
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .unwrap_or_else(|| "smartctl".into())
}

pub fn default_dir() -> PathBuf {
    match env::consts::OS {
        "windows" => {
            PathBuf::from(env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into()))
                .join("DiskDelta")
        }
        "macos" => "/Library/Application Support/DiskDelta".into(),
        _ => "/var/lib/diskdelta".into(),
    }
}

impl Config {
    pub fn read(dir: &Path) -> Result<Self> {
        let file = dir.join("config.toml");
        let cfg: Self = match fs::read_to_string(&file) {
            Ok(s) => toml::from_str(&s).with_context(|| format!("配置错误 {}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            (1..=300).contains(&cfg.timeout_seconds)
                && (1..=10080).contains(&cfg.normal_minutes)
                && (1..=cfg.normal_minutes).contains(&cfg.watch_minutes)
                && (1..=10080).contains(&cfg.retry_minutes)
                && (1..=100).contains(&cfg.stable_checks)
                && (1..=8760).contains(&cfg.remind_hours),
            "config.toml 中的时间或次数超出范围"
        );
        Ok(cfg)
    }
}

pub fn doctor(cfg: &Config, dir: &Path) -> Result<()> {
    use std::process::Command;
    let optional: &[&str] = match env::consts::OS {
        "linux" => &[
            "/usr/bin/systemctl",
            "/usr/bin/journalctl",
            "/usr/bin/loginctl",
            "/usr/bin/notify-send",
            "/usr/sbin/runuser",
            "/usr/bin/id",
            "/usr/bin/env",
        ],
        "macos" => &[
            "/bin/launchctl",
            "/usr/bin/log",
            "/usr/sbin/ioreg",
            "/usr/bin/osascript",
            "/usr/bin/sudo",
            "/usr/bin/id",
            "/bin/sleep",
            "/bin/sh",
        ],
        _ => &[],
    };
    println!("SQLite {}  数据目录 {}", rusqlite::version(), dir.display());
    let mut tools: Vec<PathBuf> = optional.iter().map(PathBuf::from).collect();
    if cfg!(windows) {
        tools.push(
            PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        );
    }
    for path in tools {
        println!(
            "{}  {}",
            if path.is_file() {
                "存在"
            } else {
                "缺少，相关功能受限"
            },
            path.display()
        );
    }
    let version = crate::process::checked(Command::new(&cfg.smartctl).arg("-V"))?;
    println!(
        "{}  {}",
        cfg.smartctl.display(),
        version.lines().next().unwrap_or_default()
    );
    let scan = crate::collect::scan(cfg, None)?;
    if let Some(warning) = scan.warning {
        eprintln!("{warning}");
    }
    println!(
        "扫描发现 {} 个设备路径，读取权限和桥接支持需通过 check 验证",
        scan.devices.len()
    );
    Ok(())
}

#[test]
fn example_matches_defaults_and_invalid_intervals_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    fs::write(&file, include_str!("../config.example.toml")).unwrap();
    let cfg = Config::read(dir.path()).unwrap();
    assert_eq!(
        (
            cfg.watch_minutes,
            cfg.normal_minutes,
            cfg.stable_checks,
            cfg.retry_minutes,
            cfg.remind_hours
        ),
        (30, 360, 3, 60, 24)
    );
    for bad in [
        "watch_minutes=0",
        "watch_minutes=361",
        "stable_checks=0",
        "unknown=7",
    ] {
        fs::write(&file, bad).unwrap();
        assert!(Config::read(dir.path()).is_err());
    }
}
