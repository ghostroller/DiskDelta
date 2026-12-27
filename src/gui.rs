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
    /// Only notification row IDs cross the process boundary.
    #[arg(long, hide = true, requires = "data_dir", conflicts_with = "offline")]
    alert_ids: Option<String>,
    #[cfg(windows)]
    #[arg(long, hide = true, requires = "alert_ids")]
    alert_ready: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Some(ids) = cli.alert_ids {
        #[cfg(windows)]
        if diskdelta::schedule::is_windows_admin().unwrap_or(true) {
            return ExitCode::FAILURE;
        }
        let Some(dir) = cli.data_dir else {
            return ExitCode::FAILURE;
        };
        let Ok(entries) = diskdelta::app::reminders::read(&dir, &ids) else {
            return ExitCode::FAILURE;
        };
        #[cfg(windows)]
        let ready = cli.alert_ready;
        #[cfg(not(windows))]
        let ready = None;
        return desktop::run(desktop::reminders::root(dir, entries, ready));
    }
    desktop::run(root(Source::new(cli.data_dir, cli.offline)))
}

#[cfg(all(test, feature = "gui-tests"))]
#[path = "desktop/tests.rs"]
mod tests;

#[test]
fn alert_launch_requires_a_live_data_directory() {
    let args = ["diskdelta-gui", "--alert-ids", "1,2"];
    assert!(Cli::try_parse_from(args).is_err());
    let args = [args.as_slice(), &["--data-dir", "data"]].concat();
    assert!(Cli::try_parse_from(&args).is_ok());
    assert!(Cli::try_parse_from(args.into_iter().chain(["--offline"])).is_err());
    assert!(Cli::try_parse_from(["diskdelta-gui", "--offline"]).is_ok());
    #[cfg(windows)]
    assert!(Cli::try_parse_from(["diskdelta-gui", "--alert-ready", "invalid"]).is_err());
}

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
