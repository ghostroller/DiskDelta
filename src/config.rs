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
