//! Exercise NSH's actual controls and async renderer without a display server.
use super::*;
use diskdelta::{collect::Replay, db, engine};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use std::{fs, time::Duration};

fn start(dir: &tempfile::TempDir, width: f32) -> Headless {
    start_window(
        root(Source {
            dir: dir.path().into(),
            offline: true,
        }),
        width,
    )
}

fn start_window(root: Root, width: f32) -> Headless {
    let mut config = EngineConfig::new(root);
    config.viewport = size(px(width), px(760.));
    // Simulate desktop focus traversal even on hosts with no display.
    config.environment.os = nsh_core::platform::Os::Linux;
    config.environment.idiom = nsh_core::platform::Idiom::Desktop;
    Headless::start(config).unwrap()
}

fn wait(app: &mut Headless, needle: &str) {
    app.wait_until(needle, Duration::from_secs(6), |screen| {
        screen.texts().iter().any(|s| s.contains(needle))
    })
    .unwrap();
}

#[test]
fn nsh_replay_navigates_all_pages_and_reads_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replay.sqlite");
    let mut store = db::open(&path).unwrap();
    for json in [
        include_str!("../../examples/check-1.json"),
        include_str!("../../examples/check-2.json"),
        include_str!("../../examples/check-3.json"),
    ] {
        let input: Replay = serde_json::from_str(json).unwrap();
        engine::check(&mut store, &Default::default(), "manual", Some(&input)).unwrap();
    }
    drop(store);
    let before = fs::read(&path).unwrap();
    for width in [840., 1140.] {
        let mut app = start(&dir, width);
        wait(&mut app, "增长加快");
        let texts = app.screen().texts().join("\n");
        assert!(texts.contains("Example NVMe") && !texts.contains("立即检查"));
        assert!(texts.contains("0.5 次/小时") && texts.contains("2 次/小时"));
        app.press("id:trend-previous").unwrap();
        wait(&mut app, "#2   ");
        // Pointer presses in the headless driver don't give a canvas keyboard
        // focus. Traverse back through reminder, next and previous to the plot.
        app.press_keys(&["shift+tab"; 4]).unwrap();
        app.press_key("left").unwrap();
        wait(&mut app, "#1   ");
        app.press_key("right").unwrap();
        wait(&mut app, "#2   ");
        app.press("当前指标").unwrap();
        wait(&mut app, "最近有效快照");
        app.press("id:nav-History").unwrap();
        wait(&mut app, "采集历史");
        app.press("仅变化").unwrap();
        wait(&mut app, "差值");
        app.press("id:raw-3").unwrap();
        wait(&mut app, "DEMO-A");
        app.press("关闭").unwrap();
        wait(&mut app, "采集历史");
        app.press("id:nav-Events").unwrap();
        wait(&mut app, "控制器重置");
        wait(&mut app, "请求超时");
        app.press("扫描异常").unwrap();
        wait(&mut app, "没有匹配的记录");
        app.press("id:nav-Settings").unwrap();
        wait(&mut app, "检查设置");
        let texts = app.screen().texts().join("\n");
        assert!(texts.contains("离线回放") && !texts.contains("安装计划"));
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(before, fs::read(path).unwrap());
}

#[test]
fn empty_replay_handles_refresh_and_keyboard_navigation() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = start(&dir, 840.);
    wait(&mut app, "暂无检查记录");
    app.press("刷新").unwrap();
    wait(&mut app, "暂无检查记录");
    app.press_keys(&["tab", "tab", "enter"]).unwrap();
    app.wait_until("history tab", Duration::from_secs(3), |s| {
        s.texts().iter().filter(|t| **t == "快照对比").count() == 2
    })
    .unwrap();
    let other = tempfile::tempdir().unwrap();
    app.on_open_dialog(vec![other.path().to_owned()]).unwrap();
    app.press("切换目录").unwrap();
    wait(&mut app, &other.path().to_string_lossy());
    wait(&mut app, "暂无检查记录");
    assert!(!app.screen().texts().contains(&"立即检查"));
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn cancel_schedule_confirmations_without_running_a_command() {
    // Mount settings directly, omitting the production startup hardware probe.
    struct Settings;
    impl Component for Settings {
        type Props = desktop::Launch;
        type Event = NoEvent;

        fn view(desktop::Launch(source): Self::Props, _: Scope<NoEvent>) -> impl IntoElement {
            desktop::main_window(move || {
                let mut session = Session::new(source.clone());
                session.dispatch(Command::Navigate(diskdelta::app::Tab::Settings));
                desktop::mount(session)
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let source = Source::new(Some(dir.path().into()), false);
    let mut app = start_window(
        Root::new::<Settings>(move || desktop::Launch(source.clone())),
        840.,
    );
    wait(&mut app, "检查设置");
    app.press("安装计划").unwrap();
    wait(&mut app, "确认执行");
    #[cfg(windows)]
    {
        wait(&mut app, "Windows UAC");
        wait(&mut app, "diskdelta.exe");
        wait(&mut app, "SYSTEM");
    }
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|s| s.contains("将安装或更新"))
    );
    app.press_key("escape").unwrap();
    app.wait_until("cancel", Duration::from_secs(3), |s| {
        s.texts().contains(&"检查设置") && !s.texts().contains(&"确认执行")
    })
    .unwrap();
    #[cfg(windows)]
    {
        app.press("卸载计划").unwrap();
        wait(&mut app, "确认卸载");
        wait(&mut app, "Windows UAC");
        wait(&mut app, "diskdelta.exe");
        wait(&mut app, "核对");
        app.press("取消").unwrap();
        app.wait_until("cancel removal", Duration::from_secs(3), |s| {
            s.texts().contains(&"检查设置") && !s.texts().contains(&"确认卸载")
        })
        .unwrap();
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn invalid_config_is_visibly_highlighted_in_replay() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("config.toml"), "normal_minutes = 0").unwrap();
    let mut app = start(&dir, 840.);
    wait(&mut app, "暂无检查记录");
    app.press("id:nav-Settings").unwrap();
    wait(&mut app, "检查配置无法载入");
    let style = app.screen().view_style("id:config-error").unwrap().unwrap();
    assert_eq!(style.background_color, Some(0xffedefff));
}
