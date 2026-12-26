use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use diskdelta::control::{self, Outcome, Reply};
use diskdelta::{alerts, collect, config, db, engine, events, history, notify, schedule};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Parser)]
#[command(version, about = "本机硬盘健康变化检查")]
struct Cli {
    /// 数据库与 config.toml 所在目录
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// 使用独立的离线回放库
    #[arg(long, global = true)]
    offline: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    #[command(hide = true)]
    Desktop {
        version: Option<String>,
        op: Option<String>,
        #[cfg(windows)]
        #[arg(long, hide = true)]
        schedule_reply: Option<u128>,
    },
    /// 立即执行一次检查，正常时静默
    Check {
        /// 从 JSON 文件回放，写入独立回放库
        #[arg(long)]
        replay: Option<PathBuf>,
        /// 调度来源
        #[arg(long,default_value="manual",value_parser=["manual","timer","boot"])]
        trigger: String,
    },
    /// 安装、查看或卸载系统级调度任务
    #[command(subcommand)]
    Schedule(schedule::Action),
    /// 尝试补发待投递的系统通知
    Flush,
    /// 显示本机盘 ID 和最近检查
    Status,
    /// 列出历次身份待确认的快照及其编号
    Unconfirmed,
    /// 列出异常扫描，指定运行编号可查看原始输出
    Scan { run: Option<i64> },
    /// 列出系统事件和覆盖缺口，不指定盘则含主机事件
    Events {
        #[arg(long)]
        disk: Option<i64>,
    },
    /// 按盘列出快照与依据
    History {
        #[arg(long)]
        disk: i64,
    },
    /// 比较同盘两次快照，默认最近两次有效记录
    Diff {
        #[arg(long)]
        disk: i64,
        #[arg(long, requires = "to")]
        from: Option<i64>,
        #[arg(long, requires = "from")]
        to: Option<i64>,
        #[arg(long, conflicts_with = "abnormal_only")]
        changed_only: bool,
        #[arg(long)]
        abnormal_only: bool,
    },
    /// 原始 smartctl 输出写入 stdout，诊断与退出码写入 stderr
    Raw { snapshot: i64 },
    /// 检查采集、调度、日志和通知依赖
    Doctor,
    /// 只读查看本机磁盘与可用的 SMART 信息，不写入历史
    Devices,
}

fn data_file(dir: &Path, offline: bool) -> Result<PathBuf> {
    fs::create_dir_all(dir)
        .with_context(|| format!("无法创建 {}，请检查权限或使用 --data-dir", dir.display()))?;
    Ok(dir.join(if offline {
        "replay.sqlite"
    } else {
        "diskdelta.sqlite"
    }))
}

fn open(file: &Path) -> Result<rusqlite::Connection> {
    db::open(file).with_context(|| format!("无法打开 {}，请检查权限及数据库版本", file.display()))
}

// Only an ordinary, empty, singly linked lock file can mark a manual commit.
// A missing or unreliable timestamp always leaves the boot check independent.
fn lock_time(lock: &fs::File, path: &Path) -> Option<SystemTime> {
    let meta = lock.metadata().ok()?;
    let entry = fs::symlink_metadata(path).ok()?;
    if !entry.is_file() || !meta.is_file() || meta.len() != 0 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || (meta.dev(), meta.ino()) != (entry.dev(), entry.ino()) {
            return None;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the guard owns a live handle and info is writable.
        let ok = unsafe { GetFileInformationByHandle(lock.as_raw_handle(), &mut info) };
        if ok == 0
            || info.nNumberOfLinks != 1
            || entry.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return None;
        }
    }
    meta.modified().ok()
}

fn mark_manual(lock: &fs::File, file: &Path) {
    if lock_time(lock, &file.with_extension("lock")).is_some() {
        let _ = lock.set_modified(SystemTime::now());
    }
}

fn lock(file: &Path, boot: bool) -> Result<Option<(fs::File, bool)>> {
    let path = file.with_extension("lock");
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("无法打开检查锁，请确认 {} 的读写权限", path.display()))?;
    let before = boot.then(|| lock_time(&lock, &path)).flatten();
    let began = SystemTime::now();
    let manual_committed = match lock.try_lock() {
        Ok(()) => false,
        Err(std::fs::TryLockError::WouldBlock) if boot => {
            lock.lock()?;
            matches!((before,lock_time(&lock,&path)), (Some(old),Some(new))
                if old != new && (began..=SystemTime::now()).contains(&new))
        }
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    };
    Ok(Some((lock, manual_committed)))
}

fn desktop_dir<'a>(cli: &'a Cli, version: Option<&str>) -> Result<&'a Path> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    ensure!(
        version == Some(VERSION),
        "版本不匹配，桌面版 {}，CLI {VERSION}。请使用同版本的配套程序",
        version.unwrap_or("未知")
    );
    ensure!(!cli.offline, "离线回放禁止执行实机操作");
    cli.data_dir
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty())
        .context("桌面请求必须明确指定 --data-dir")
}

fn desktop(cli: &Cli, version: Option<&str>, op: Option<&str>) -> Result<Reply> {
    let dir = desktop_dir(cli, version)?;
    #[cfg(windows)]
    if let Some(change) = control::windows::ScheduleChange::from_command(op) {
        return windows_schedule_change(dir, change);
    }
    let lines = match op {
        Some("check" | "flush") => {
            let file = data_file(dir, false)?;
            let Some((guard, _)) = lock(&file, false)? else {
                return Ok(Reply::new(
                    Outcome::Skipped,
                    vec!["已有检查或通知补发正在运行，本次已跳过".into()],
                ));
            };
            let mut db = open(&file)?;
            if op == Some("flush") {
                return control::flush(&db, notify::send);
            }
            let cfg = config::Config::read(dir)?;
            return control::check(
                &mut db,
                |db| {
                    engine::check(db, &cfg, "manual", None)?;
                    mark_manual(&guard, &file);
                    Ok(())
                },
                notify::send,
            );
        }
        Some("doctor") => config::diagnostics(&config::Config::read(dir)?, dir)?,
        #[cfg(windows)]
        Some("status") => return windows_schedule_status(dir, None),
        #[cfg(not(windows))]
        Some("status") => schedule::report(schedule::Action::Status, dir)?,
        #[cfg(not(windows))]
        Some("install") => schedule::report(schedule::Action::Install, dir)?,
        Some("preview-uninstall") => schedule::desktop_uninstall(dir, true)?,
        #[cfg(not(windows))]
        Some("uninstall-verified") => schedule::desktop_uninstall(dir, false)?,
        _ => anyhow::bail!("缺少操作名称或操作不受支持"),
    };
    Ok(Reply::new(Outcome::Done, lines))
}

/// Both elevated and already-administrative desktop calls follow the same
/// verification and status path. No unverified CLI removal is accepted here.
#[cfg(windows)]
fn windows_schedule_change(dir: &Path, change: control::windows::ScheduleChange) -> Result<Reply> {
    use control::windows::ScheduleChange;
    ensure!(dir.is_absolute(), "更改计划需要绝对数据目录");
    ensure!(
        schedule::is_windows_admin()?,
        "未获得管理员权限，未更改计划"
    );
    let result = match change {
        ScheduleChange::Install => schedule::report(schedule::Action::Install, dir),
        // A limited user might not see SYSTEM tasks. Check the complete set
        // with the authorized token, then recheck each target before removal.
        ScheduleChange::UninstallVerified => schedule::desktop_uninstall(dir, true)
            .and_then(|_| schedule::desktop_uninstall(dir, false)),
    };
    let status = windows_schedule_status(dir, Some(change));
    Ok(
        Reply::from_result(result.map(|lines| Reply::new(Outcome::Done, lines)))
            .with_status(status),
    )
}

#[cfg(windows)]
fn windows_schedule_status(
    dir: &Path,
    change: Option<control::windows::ScheduleChange>,
) -> Result<Reply> {
    let (lines, complete) = schedule::windows_desktop_status(dir, change)?;
    Ok(Reply::new(
        if complete {
            Outcome::Done
        } else {
            Outcome::Partial
        },
        lines,
    ))
}

// The check lock spans both queries. Read only this run's committed messages,
// then release the SQLite reader before writing to a possibly slow pipe.
fn diagnostics(db: &rusqlite::Connection, previous: (i64, i64)) -> Result<()> {
    let messages = db
        .prepare(
            "SELECT log_gap FROM runs WHERE id>?1 AND log_gap<>''
                  UNION ALL SELECT body FROM notifications WHERE id>?2",
        )?
        .query_map(previous, |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut err = io::stderr().lock();
    for line in messages {
        if writeln!(err, "{line}").is_err() {
            break;
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Action::Desktop {
        version,
        op,
        #[cfg(windows)]
        schedule_reply,
    } = &cli.action
    {
        #[cfg(windows)]
        if let Some(id) = schedule_reply {
            return control::windows::reply_to_change(*id, || {
                let change = control::windows::ScheduleChange::from_command(op.as_deref())
                    .context("授权请求仅支持安装计划或核验后卸载计划")?;
                let dir = desktop_dir(&cli, version.as_deref())?;
                windows_schedule_change(dir, change)
            });
        }
        let reply = Reply::from_result(desktop(&cli, version.as_deref(), op.as_deref()));
        // A window can close while its one-shot request runs. The result has
        // already been committed and there is then no desktop left to notify.
        if let Err(error) = writeln!(io::stdout().lock(), "{}", serde_json::to_string(&reply)?)
            && error.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(error.into());
        }
        return Ok(());
    }
    let dir = cli.data_dir.unwrap_or_else(config::default_dir);
    if let Action::Schedule(action) = cli.action {
        ensure!(!cli.offline, "回放模式禁止更改调度");
        return schedule::manage(action, &std::path::absolute(&dir)?);
    }
    if matches!(cli.action, Action::Doctor | Action::Devices) {
        ensure!(!cli.offline, "离线模式禁止调用系统采集工具");
        let cfg = config::Config::read(&dir)?;
        if matches!(cli.action, Action::Doctor) {
            return config::doctor(&cfg, &dir);
        }
        let view = diskdelta::inventory::probe(&cfg, |_| {});
        for notice in &view.notices {
            eprintln!("{notice}");
        }
        ensure!(!view.drives.is_empty(), "未发现可显示的磁盘");
        let mut stdout = io::stdout().lock();
        for drive in &view.drives {
            writeln!(stdout, "{}    {}", drive.physical.name, drive.description())?;
            writeln!(stdout, "  {}", drive.status())?;
            if let Some(io) = &drive.physical.io {
                writeln!(stdout, "  {}", io.summary())?;
            }
            if let Some(reading) = &drive.reading {
                for warning in &reading.warnings {
                    writeln!(stdout, "  {warning}")?;
                }
            }
        }
        return Ok(());
    }
    let replay = matches!(
        cli.action,
        Action::Check {
            replay: Some(_),
            ..
        }
    );
    ensure!(
        !cli.offline
            || !matches!(
                cli.action,
                Action::Check { replay: None, .. } | Action::Flush
            ),
        "离线检查需指定 --replay"
    );
    let file = data_file(&dir, cli.offline || replay)?;
    let boot = matches!(&cli.action, Action::Check { trigger, .. } if trigger == "boot");
    let requested_at = (boot && !replay).then(|| chrono::Utc::now().timestamp());
    let guard = if matches!(cli.action, Action::Check { .. } | Action::Flush) {
        let Some(lock) = lock(&file, boot)? else {
            return Ok(());
        };
        Some(lock)
    } else {
        None
    };
    let mut db = open(&file)?;
    match cli.action {
        Action::Check { replay, trigger } => {
            let cfg = config::Config::read(&dir)?;
            let input = replay.as_deref().map(collect::Replay::load).transpose()?;
            let previous = db.query_row(
                "SELECT coalesce((SELECT max(id) FROM runs),0),
                        coalesce((SELECT max(id) FROM notifications),0)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let request = diskdelta::cadence::BootRequest {
                requested_at,
                manual_run: guard
                    .as_ref()
                    .and_then(|(_, completed)| completed.then_some(previous.0)),
            };
            let result = engine::check_requested(&mut db, &cfg, &trigger, input.as_ref(), request);
            if trigger == "manual"
                && result.is_ok()
                && let Some((lock, _)) = &guard
            {
                mark_manual(lock, &file);
            }
            let messages = diagnostics(&db, previous);
            if input.is_none()
                && let Err(e) = alerts::flush(&db, notify::send)
            {
                let _ = writeln!(io::stderr().lock(), "通知暂未投递，下次重试。{e:#}");
            }
            result?;
            messages?;
        }
        Action::Flush => alerts::flush(&db, notify::send)?,
        Action::Schedule(_) => unreachable!(),
        Action::Events { disk } => events::list(&db, disk)?,
        Action::History { disk } => history::list(&db, disk)?,
        Action::Diff {
            disk,
            from,
            to,
            changed_only,
            abnormal_only,
        } => history::diff(&db, disk, from, to, changed_only, abnormal_only)?,
        Action::Status => db::status(&db)?,
        Action::Unconfirmed => history::unconfirmed(&db)?,
        Action::Scan { run } => history::scan(&db, run)?,
        Action::Raw { snapshot } => {
            let raw = diskdelta::query::raw(&db, snapshot)?;
            print!("{}", raw.stdout);
            if raw.exit != 0 || !raw.stderr.is_empty() {
                eprintln!(
                    "快照 #{snapshot}   smartctl exit={}\nstderr\n{}",
                    raw.exit, raw.stderr
                );
            }
        }
        Action::Doctor | Action::Devices | Action::Desktop { .. } => unreachable!(),
    }
    Ok(())
}
