//! Run the native window with a private replay. The parent checks for a real
//! layout and a clean exit even on platforms whose NSH runner exits the process.
#[path = "../src/desktop/mod.rs"]
mod desktop;

use diskdelta::{
    app::{Content, Session, Source},
    collect::Replay,
    db, engine,
};
use nsh_core::{element::Root, prelude::*};
use std::{
    fs,
    path::PathBuf,
    process::{Command, ExitCode},
    time::{Duration, Instant},
};

struct Smoke;
impl Component for Smoke {
    type Props = desktop::Launch;
    type Event = NoEvent;

    fn view(desktop::Launch(source): Self::Props, _: Scope<NoEvent>) -> impl IntoElement {
        let dir = source.dir;
        desktop::main_window(move || {
            let mut session = Session::new(Source {
                dir: dir.clone(),
                offline: true,
            });
            let start = Instant::now();
            while session.pending() {
                assert!(start.elapsed() < Duration::from_secs(8));
                session.poll();
                std::thread::sleep(Duration::from_millis(2));
            }
            let Content::Overview(data) = session.screen().content else {
                panic!("missing overview")
            };
            assert_eq!(data.trend.unwrap().samples.len(), 3);
            assert!(
                data.saved
                    .selected
                    .unwrap()
                    .reasons
                    .iter()
                    .any(|r| r.contains("增长加快"))
            );
            let measured = signal(false);
            view()
                .flex_1()
                .on_layout(move |b: &Bounds<Points>| {
                    if b.size.width.0 > 0. && b.size.height.0 > 0. && !measured.get_untracked() {
                        measured.set(true);
                        spawn(async move {
                            next_frame().await;
                            next_frame().await;
                            assert!(measure_text("16px sans-serif", "磁盘").0 > 0.);
                            println!("DiskDelta layout ready");
                            nsh_core::element::desktop::quit();
                        });
                    }
                })
                .child(desktop::mount(session))
        })
    }
}

fn main() -> ExitCode {
    if let Some(path) = std::env::args_os().nth(1) {
        let dir = PathBuf::from(path);
        return desktop::run(Root::new::<Smoke>(move || {
            desktop::Launch(Source {
                dir: dir.clone(),
                offline: true,
            })
        }));
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("离线 回放");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("replay.sqlite");
    let mut writer = db::open(&path).unwrap();
    for data in [
        include_str!("../examples/check-1.json"),
        include_str!("../examples/check-2.json"),
        include_str!("../examples/check-3.json"),
    ] {
        let replay: Replay = serde_json::from_str(data).unwrap();
        engine::check(&mut writer, &Default::default(), "manual", Some(&replay)).unwrap();
    }
    drop(writer);
    let before = fs::read(&path).unwrap();
    let output = tmp.path().join("window.log");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg(&dir)
        .stdout(fs::File::create(&output).unwrap())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "window exited with {status}");
            break;
        }
        if start.elapsed() > Duration::from_secs(35) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("native window timed out");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        fs::read_to_string(output)
            .unwrap()
            .contains("DiskDelta layout ready"),
        "window never laid out"
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert!(before == fs::read(path).unwrap(), "GUI changed replay data");
    println!("Rendered 3 snapshots with NSH, window exited normally, replay unchanged");
    ExitCode::SUCCESS
}
