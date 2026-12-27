use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use diskdelta::control::{self, Outcome, Reply};
use diskdelta::{collect, config, db, engine, events, history, notify, schedule};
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
        #[cfg(windows)]
        #[arg(long, hide = true, conflicts_with = "schedule_reply")]
        data_reply: Option<u128>,
        #[cfg(windows)]
        #[arg(long, hide = true, num_args = 6, requires = "data_reply")]
        minutes: Vec<i64>,
    },
    /// 只读核对系统计划使用的目录、文件和采集器权限
    #[cfg(windows)]
    Security {
        /// 仅在系统默认目录不存在时，以受保护权限创建它
        #[arg(long)]
        initialize: bool,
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
    #[cfg(windows)]
    if diskdelta::protection::is_machine_dir(dir) {
        ensure!(!offline, "离线回放请用 --data-dir 指定独立可写目录");
        ensure!(
            schedule::is_windows_admin()?,
            "写入系统数据目录需要管理员权限"
        );
        diskdelta::protection::prepare(dir)?;
        return Ok(dir.join("diskdelta.sqlite"));
    }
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

enum LockMode {
    SkipIfBusy,
    Boot,
    #[cfg(windows)]
    Delivery,
}

fn lock(file: &Path, mode: LockMode) -> Result<Option<(fs::File, bool)>> {
    let path = file.with_extension("lock");
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("无法打开检查锁，请确认 {} 的读写权限", path.display()))?;
    let before = matches!(mode, LockMode::Boot)
        .then(|| lock_time(&lock, &path))
        .flatten();
    let began = SystemTime::now();
    let manual_committed = match lock.try_lock() {
        Ok(()) => false,
        // A login/unlock is a one-off opportunity. Wait for an overlapping
        // check, then reread the queue under the same exclusive writer lock.
        Err(std::fs::TryLockError::WouldBlock) if !matches!(mode, LockMode::SkipIfBusy) => {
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
            #[cfg(windows)]
            guard_custom_write(dir)?;
            let file = data_file(dir, false)?;
            let Some((guard, _)) = lock(&file, LockMode::SkipIfBusy)? else {
                return Ok(Reply::new(
                    Outcome::Skipped,
                    vec!["已有检查或通知补发正在运行，本次已跳过".into()],
                ));
            };
            let mut db = open(&file)?;
            if op == Some("flush") {
                return control::flush_with_delivery(&db, |db| notify::flush(db, dir));
            }
            let cfg = collection_config(dir)?;
            return control::check_with_delivery(
                &mut db,
                |db| {
                    engine::check(db, &cfg, "manual", None)?;
                    mark_manual(&guard, &file);
                    Ok(())
                },
                |db| notify::flush(db, dir),
            );
        }
        Some("doctor") => {
            let report = config::diagnostics(&collection_config(dir)?, dir)?;
            return Ok(Reply::new(
                if report.warnings {
                    Outcome::Partial
                } else {
                    Outcome::Done
                },
                report.lines,
            ));
        }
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

#[cfg(windows)]
fn guard_custom_write(dir: &Path) -> Result<()> {
    use diskdelta::protection;
    if schedule::is_windows_admin()? && !protection::is_machine_dir(dir) {
        protection::prepare(dir)?;
    }
    Ok(())
}

fn collection_config(dir: &Path) -> Result<config::Config> {
    #[cfg(windows)]
    if schedule::is_windows_admin()? || diskdelta::protection::is_machine_dir(dir) {
        return diskdelta::protection::protected_config(dir);
    }
    config::Config::read(dir)
}

#[cfg(windows)]
fn write_machine_data(mut cli: Cli) -> Result<Reply> {
    use control::windows::DataWrite;
    use diskdelta::protection;
    let Action::Desktop {
        version,
        op,
        minutes,
        ..
    } = &cli.action
    else {
        unreachable!()
    };
    ensure!(
        version.as_deref() == Some(env!("CARGO_PKG_VERSION")),
        "桌面与 CLI 版本不匹配"
    );
    ensure!(
        !cli.offline && cli.data_dir.is_none(),
        "授权写入只支持默认系统目录，不接受离线或自选路径"
    );
    let write = DataWrite::decode(op.as_deref(), minutes)?;
    ensure!(schedule::is_windows_admin()?, "未获得系统目录写入授权");
    let dir = protection::machine_dir()?;
    if let DataWrite::Frequency { previous, new } = write {
        protection::prepare(&dir)?;
        new.save(&dir, previous)?;
        protection::storage(&dir)?;
        return Ok(Reply::new(Outcome::Done, vec!["检查频率已保存".into()]));
    }
    cli.data_dir = Some(dir);
    desktop(&cli, version.as_deref(), op.as_deref())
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
        #[cfg(windows)]
        data_reply,
        ..
    } = &cli.action
    {
        #[cfg(windows)]
        if let Some(id) = data_reply {
            return control::windows::reply_to_change(*id, || write_machine_data(cli));
        }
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
    #[cfg(windows)]
    if let Action::Security { initialize } = cli.action {
        use diskdelta::protection;
        ensure!(!cli.offline, "离线回放不检查本机权限");
        let dir = if initialize {
            ensure!(cli.data_dir.is_none(), "只允许初始化默认系统目录");
            protection::program(&std::env::current_exe()?)?;
            protection::initialize()?
        } else {
            cli.data_dir.unwrap_or(protection::machine_dir()?)
        };
        protection::storage(&dir)?;
        println!("数据目录和现有数据文件权限已核实    {}", dir.display());
        protection::program(&std::env::current_exe()?)?;
        protection::protected_config(&dir)?;
        println!("CLI 和 smartctl 的路径及权限已核实");
        return Ok(());
    }
    let dir = cli.data_dir.unwrap_or_else(config::default_dir);
    if let Action::Schedule(action) = cli.action {
        ensure!(!cli.offline, "回放模式禁止更改调度");
        return schedule::manage(action, &std::path::absolute(&dir)?);
    }
    if matches!(cli.action, Action::Doctor | Action::Devices) {
        ensure!(!cli.offline, "离线模式禁止调用系统采集工具");
        if matches!(cli.action, Action::Doctor) {
            return config::doctor(&collection_config(&dir)?, &dir);
        }
        let view = match collection_config(&dir) {
            Ok(cfg) => diskdelta::inventory::probe(&cfg, |_| {}),
            Err(error) => diskdelta::inventory::physical_only(format!(
                "无法使用采集器，仅显示物理盘。{error:#}"
            )),
        };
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
    #[cfg(windows)]
    if !replay && matches!(cli.action, Action::Check { .. } | Action::Flush) {
        guard_custom_write(&dir)?;
    }
    #[cfg(windows)]
    let readonly = !cli.offline
        && !replay
        && !matches!(cli.action, Action::Check { .. } | Action::Flush)
        && diskdelta::protection::is_machine_dir(&dir)
        && !schedule::is_windows_admin()?;
    #[cfg(not(windows))]
    let readonly = false;
    let file = if readonly {
        dir.join("diskdelta.sqlite")
    } else {
        data_file(&dir, cli.offline || replay)?
    };
    let boot = matches!(&cli.action, Action::Check { trigger, .. } if trigger == "boot");
    let requested_at = (boot && !replay).then(|| chrono::Utc::now().timestamp());
    let guard = if matches!(cli.action, Action::Check { .. } | Action::Flush) {
        let mode = match cli.action {
            #[cfg(windows)]
            Action::Flush => LockMode::Delivery,
            _ if boot => LockMode::Boot,
            _ => LockMode::SkipIfBusy,
        };
        let Some(lock) = lock(&file, mode)? else {
            return Ok(());
        };
        Some(lock)
    } else {
        None
    };
    let mut db = if readonly {
        diskdelta::query::open(&dir, false)?
    } else {
        open(&file)?
    };
    match cli.action {
        Action::Check { replay, trigger } => {
            let cfg = if replay.is_some() {
                config::Config::read(&dir)?
            } else {
                collection_config(&dir)?
            };
            let input = replay.as_deref().map(collect::Replay::load).transpose()?;
            if trigger == "timer"
                && input.is_none()
                && !diskdelta::cadence::timer_needs_work(&db, chrono::Local::now())?
            {
                return Ok(());
            }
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
                && let Err(e) = notify::flush(&db, &dir)
            {
                let _ = writeln!(io::stderr().lock(), "通知暂未投递，下次重试。{e:#}");
            }
            result?;
            messages?;
        }
        Action::Flush => notify::flush(&db, &dir)?,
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
        #[cfg(windows)]
        Action::Security { .. } => unreachable!(),
    }
    Ok(())
}
