use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use diskdelta::{alerts, collect, config, db, engine, events, history, notify, schedule};
use std::{fs, path::PathBuf};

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
    /// 输出指定快照的 smartctl 原始内容
    Raw { snapshot: i64 },
    /// 检查采集、调度、日志和通知依赖
    Doctor,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let dir = cli.data_dir.unwrap_or_else(config::default_dir);
    if let Action::Schedule(action) = cli.action {
        ensure!(!cli.offline, "回放模式禁止更改调度");
        return schedule::manage(action, &std::path::absolute(&dir)?);
    }
    if matches!(cli.action, Action::Doctor) {
        ensure!(!cli.offline, "离线模式禁止调用系统采集工具");
        return config::doctor(&config::Config::read(&dir)?, &dir);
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
    fs::create_dir_all(&dir)
        .with_context(|| format!("无法创建 {}，请检查权限或使用 --data-dir", dir.display()))?;
    let file = dir.join(if cli.offline || replay {
        "replay.sqlite"
    } else {
        "diskdelta.sqlite"
    });
    let _guard = if matches!(cli.action, Action::Check { .. } | Action::Flush) {
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(file.with_extension("lock"))
            .with_context(|| format!("无法打开检查锁，请确认 {} 的读写权限", dir.display()))?;
        // A boot arriving during a timer must still get a chance to check the other disks.
        if matches!(&cli.action,Action::Check{trigger,..} if trigger=="boot") {
            lock.lock()?;
        } else {
            match lock.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        Some(lock)
    } else {
        None
    };
    let mut db = db::open(&file)
        .with_context(|| format!("无法打开 {}，请检查权限及数据库版本", file.display()))?;
    match cli.action {
        Action::Check { replay, trigger } => {
            let cfg = config::Config::read(&dir)?;
            let input = replay.as_deref().map(collect::Replay::load).transpose()?;
            let result = engine::check(&mut db, &cfg, &trigger, input.as_ref());
            if input.is_none()
                && let Err(e) = alerts::flush(&db, notify::send)
            {
                eprintln!("通知暂未投递，下次重试。{e:#}");
            }
            result?;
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
            let raw: String = db
                .query_row("SELECT raw FROM snapshots WHERE id=?", [snapshot], |r| {
                    r.get(0)
                })
                .context("未找到快照")?;
            print!("{raw}");
        }
        Action::Doctor => unreachable!(),
    }
    Ok(())
}
