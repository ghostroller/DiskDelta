mod alerts;
mod analysis;
mod collect;
mod config;
mod db;
mod engine;
mod history;
mod model;
mod process;
mod smart;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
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
    },
    /// 显示本机盘 ID 和最近检查
    Status,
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
    /// 检查 smartctl 依赖
    Doctor,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let dir = cli.data_dir.unwrap_or_else(config::default_dir);
    let cfg = config::Config::read(&dir)?;
    if matches!(cli.action, Action::Doctor) {
        let version = process::checked(std::process::Command::new(&cfg.smartctl).arg("-V"))?;
        println!(
            "{}\nSQLite {}\n数据目录 {}",
            version.lines().next().unwrap_or_default(),
            rusqlite::version(),
            dir.display()
        );
        return Ok(());
    }
    let replay = matches!(cli.action, Action::Check { replay: Some(_) });
    ensure!(
        !cli.offline || !matches!(cli.action, Action::Check { replay: None }),
        "离线检查需指定 --replay"
    );
    fs::create_dir_all(&dir)
        .with_context(|| format!("无法创建 {}，请检查权限或使用 --data-dir", dir.display()))?;
    let file = dir.join(if cli.offline || replay {
        "replay.sqlite"
    } else {
        "diskdelta.sqlite"
    });
    let mut db = db::open(&file)
        .with_context(|| format!("无法打开 {}，请检查权限及数据库版本", file.display()))?;
    match cli.action {
        Action::Check { replay } => {
            let input = replay.as_deref().map(collect::Replay::load).transpose()?;
            engine::check(
                &mut db,
                &cfg,
                if input.is_some() { "replay" } else { "manual" },
                input.as_ref(),
            )?;
        }
        Action::History { disk } => history::list(&db, disk)?,
        Action::Diff {
            disk,
            from,
            to,
            changed_only,
            abnormal_only,
        } => history::diff(&db, disk, from, to, changed_only, abnormal_only)?,
        Action::Status => db::status(&db)?,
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
