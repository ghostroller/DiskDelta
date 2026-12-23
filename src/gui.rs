#![cfg_attr(windows, windows_subsystem = "windows")]
mod desktop;

use clap::Parser;
use desktop::{Desktop, Source};
use diskdelta::config;
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "DiskDelta 桌面版")]
struct Cli {
    /// 本机数据目录
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// 只读打开回放库并禁用所有实机操作
    #[arg(long)]
    offline: bool,
}

fn main() -> eframe::Result {
    let cli = Cli::parse();
    let dir = cli.data_dir.unwrap_or_else(config::default_dir);
    let source = Source {
        dir: std::path::absolute(&dir).unwrap_or(dir),
        offline: cli.offline,
    };
    eframe::run_native(
        "DiskDelta",
        desktop::options(),
        Box::new(move |cc| {
            let mut app = Desktop::new(&cc.egui_ctx, source.clone());
            app.live.start(&cc.egui_ctx, &source);
            Ok(Box::new(app))
        }),
    )
}
