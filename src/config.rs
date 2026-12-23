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

fn bundled_tool(exe: &Path) -> Option<PathBuf> {
    // macOS may report the invoking symlink (e.g. ~/.local/bin/diskdelta).
    // Resolve the target before looking for code beside the executable.
    let resolved;
    let exe = if exe.is_symlink() {
        resolved = exe.canonicalize().ok()?;
        &resolved
    } else {
        exe
    };
    let tool = exe.parent()?.join(if cfg!(windows) {
        "smartctl.exe"
    } else {
        "smartctl"
    });
    (tool.is_absolute() && tool.is_file()).then_some(tool)
}

fn find_smartctl() -> PathBuf {
    if cfg!(any(windows, target_os = "macos"))
        && let Ok(exe) = env::current_exe()
        && let Some(tool) = bundled_tool(&exe)
    {
        return tool;
    }
    // Don't launch an executable from the working directory on Windows.
    #[cfg(windows)]
    let paths = [
        r"C:\Program Files\smartmontools\bin\smartctl.exe",
        r"C:\Program Files (x86)\smartmontools\bin\smartctl.exe",
    ];
    #[cfg(not(windows))]
    let paths = [
        "/opt/homebrew/bin/smartctl",
        "/usr/local/sbin/smartctl",
        "/usr/local/bin/smartctl",
        "/usr/sbin/smartctl",
        "/usr/bin/smartctl",
    ];
    paths
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                paths[0].into()
            } else {
                "smartctl".into()
            }
        })
}

pub(crate) fn tool_hint() -> &'static str {
    if cfg!(any(windows, target_os = "macos")) {
        "请完整解压或重装 DiskDelta，确认随附的 smartctl 与程序在同一目录，或检查 config.toml 的 smartctl 路径"
    } else {
        "请安装 smartmontools 或检查 config.toml 的 smartctl 路径"
    }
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
    inspect(cfg, dir, |line, warning| {
        if warning {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    })
}

/// Explicit, live dependency check for the desktop. Include completed checks
/// in the error too, so a missing smartctl does not hide other missing tools.
pub fn diagnostics(cfg: &Config, dir: &Path) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    inspect(cfg, dir, |line, _| lines.push(line))
        .map_err(|error| anyhow::anyhow!("{}\n{error:#}", lines.join("\n")))?;
    Ok(lines)
}

fn inspect(cfg: &Config, dir: &Path, mut emit: impl FnMut(String, bool)) -> Result<()> {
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
    emit(
        format!("SQLite {}  数据目录 {}", rusqlite::version(), dir.display()),
        false,
    );
    let mut tools: Vec<PathBuf> = optional.iter().map(PathBuf::from).collect();
    if cfg!(windows) {
        tools.push(
            PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        );
    }
    for path in tools {
        emit(
            format!(
                "{}  {}",
                if path.is_file() {
                    "存在"
                } else {
                    "缺少，相关功能受限"
                },
                path.display()
            ),
            false,
        );
    }
    let version =
        crate::process::checked(Command::new(&cfg.smartctl).arg("-V")).with_context(tool_hint)?;
    emit(
        format!(
            "{}  {}",
            cfg.smartctl.display(),
            version.lines().next().unwrap_or_default()
        ),
        false,
    );
    let scan = crate::collect::scan(cfg, None)?;
    if let Some(warning) = scan.warning {
        emit(warning, true);
    }
    emit(
        format!(
            "smartctl 扫描发现 {} 个设备路径，可用 devices 查看系统识别的磁盘和 SMART 读取结果",
            scan.devices.len()
        ),
        false,
    );
    Ok(())
}

#[test]
#[cfg(unix)]
fn symlinked_cli_uses_the_bundle_not_the_link_directory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let bundle = dir.path().join("DiskDelta.app/Contents/MacOS");
    fs::create_dir_all(&bundle)?;
    let cli = bundle.join("diskdelta");
    fs::write(&cli, "")?;
    fs::write(dir.path().join("smartctl"), "")?;
    let link = dir.path().join("diskdelta");
    std::os::unix::fs::symlink(cli, &link)?;
    assert!(bundled_tool(&link).is_none());
    let tool = bundle.join("smartctl");
    fs::write(&tool, "")?;
    assert_eq!(bundled_tool(&link), Some(tool.canonicalize()?));
    Ok(())
}

#[test]
fn bundled_tool_uses_executable_directory_and_explicit_config_wins() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let exe = dir.path().join("DiskDelta GUI");
    let tool = dir
        .path()
        .join(format!("smartctl{}", env::consts::EXE_SUFFIX));
    assert_eq!(bundled_tool(&exe), None);
    fs::write(&tool, "")?;
    assert_eq!(bundled_tool(&exe), Some(tool));
    assert!(bundled_tool(Path::new("./diskdelta")).is_none());
    fs::write(
        dir.path().join("config.toml"),
        "smartctl = 'custom smartctl'",
    )?;
    assert_eq!(
        Config::read(dir.path())?.smartctl,
        Path::new("custom smartctl")
    );
    Ok(())
}

#[test]
fn diagnostic_error_keeps_completed_checks() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        smartctl: dir.path().join("missing-smartctl"),
        ..Config::default()
    };
    let error = diagnostics(&cfg, dir.path()).unwrap_err().to_string();
    assert!(
        error.contains("SQLite")
            && error.contains("missing-smartctl")
            && error.contains("无法启动")
    );
}

#[cfg(unix)]
#[test]
fn desktop_and_cli_share_diagnostics_including_scan_warnings() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let cfg = Config {
        smartctl: dir.path().join("模拟 smartctl"),
        ..Config::default()
    };
    fs::write(
        &cfg.smartctl,
        r#"#!/bin/sh
case "$*" in
  -V) echo 'smartctl simulated' ;;
  '--scan -j') echo '{"devices":[{"name":"test"}]}'; echo 'partial scan' >&2; exit 2 ;;
  *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&cfg.smartctl, fs::Permissions::from_mode(0o700))?;
    let desktop = diagnostics(&cfg, dir.path())?;
    let mut cli = Vec::new();
    inspect(&cfg, dir.path(), |line, warning| {
        assert_eq!(warning, line.contains("partial scan"));
        cli.push(line);
    })?;
    assert_eq!(desktop, cli);
    assert!(desktop.iter().any(|line| line.contains("partial scan")));
    assert!(desktop.last().unwrap().contains("扫描发现 1 个设备路径"));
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
