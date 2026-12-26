#![cfg_attr(windows, windows_subsystem = "windows")]
mod desktop;

use clap::Parser;
use diskdelta::app::{Command, Session, Source};
use nsh_core::{element::Root, prelude::*};
use std::{path::PathBuf, process::ExitCode};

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

fn main() -> ExitCode {
    let cli = Cli::parse();
    desktop::run(root(Source::new(cli.data_dir, cli.offline)))
}

#[cfg(all(test, feature = "gui-tests"))]
#[path = "desktop/tests.rs"]
mod tests;

fn root(source: Source) -> Root {
    Root::new::<Desktop>(move || desktop::Launch(source.clone()))
}

struct Desktop;
impl Component for Desktop {
    type Props = desktop::Launch;
    type Event = NoEvent;

    fn view(desktop::Launch(source): Self::Props, _: Scope<NoEvent>) -> impl IntoElement {
        desktop::main_window(move || {
            let mut session = Session::new(source.clone());
            session.dispatch(Command::Preview);
            desktop::mount(session)
        })
    }
}
