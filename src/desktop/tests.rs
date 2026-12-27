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

fn manual_replay(dir: &tempfile::TempDir) -> Headless {
    let mut config = EngineConfig::new(root(Source::new(Some(dir.path().into()), true)));
    config.viewport = size(px(840.), px(760.));
    config.clock = nsh_engine::Clock::manual(std::time::SystemTime::UNIX_EPOCH);
    let mut app = Headless::start(config).unwrap();
    app.first_render().unwrap();
    app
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
        app.wait_for("id:raw-3").unwrap();
        app.press("仅变化").unwrap();
        app.wait_until("changed fields only", Duration::from_secs(5), |s| {
            s.selected("id:compare-mode-1") == Ok(true)
        })
        .unwrap();
        wait(&mut app, "差值");
        app.press("id:raw-3").unwrap();
        app.wait_for("id:raw-result").unwrap();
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
        assert!(
            texts.contains("离线回放")
                && !texts.contains("安装计划")
                && !texts.contains("修改频率")
        );
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(before, fs::read(path).unwrap());
}

#[test]
fn refresh_is_an_icon_on_every_page_and_blocks_duplicate_reads() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = manual_replay(&dir);
    for tab in ["Overview", "History", "Events", "Settings"] {
        if tab != "Overview" {
            app.press(&format!("id:nav-{tab}")).unwrap();
        }
        let ready = |s: &nsh_testing::Screen| s.enabled("id:refresh") == Ok(true);
        app.wait_until("ready", Duration::from_secs(4), ready)
            .unwrap();
        assert!(!app.screen().texts().contains(&"刷新"));
        app.pause_clock().unwrap();
        app.press("id:refresh").unwrap();
        app.fast_forward(Duration::from_millis(90)).unwrap();
        assert!(!ready(app.screen()));
        assert!(!app.screen().texts().contains(&"正在读取本机记录…"));
        app.resume_clock().unwrap();
        app.wait_until("refreshed", Duration::from_secs(4), ready)
            .unwrap();
    }
}

fn press_without_worker_poll(app: &mut Headless, selector: &str) {
    app.pause_clock().unwrap();
    app.press(selector).unwrap();
    app.fast_forward(Duration::ZERO).unwrap();
}

fn assert_mask(s: &nsh_testing::Screen, region: &str) {
    let area = s.layout(&format!("id:{region}")).unwrap().unwrap().bounds;
    let mask = format!("id:{region}-loading");
    assert_eq!(s.layout(&mask).unwrap().unwrap().bounds, area);
    assert_eq!(s.view_style(&mask).unwrap().unwrap().opacity, 0.);
}

#[test]
fn compare_page_and_read_raw_without_replacing_unrelated_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut input: Replay =
        serde_json::from_str(include_str!("../../examples/check-1.json")).unwrap();
    let mut db = db::open(&dir.path().join("replay.sqlite")).unwrap();
    for n in 0..26 {
        input.at += 60;
        input.devices[0].raw["nvme_smart_health_information_log"]["media_errors"] = n.into();
        engine::check(&mut db, &Default::default(), "manual", Some(&input)).unwrap();
    }
    drop(db);
    let mut app = manual_replay(&dir);
    wait(&mut app, "运行 #26");
    press_without_worker_poll(&mut app, "id:nav-History");
    let toolbar = app.screen().id("id:records-toolbar").unwrap();
    assert_mask(app.screen(), "comparison-results");
    app.resume_clock().unwrap();
    app.wait_for("id:raw-26").unwrap();
    let row = app.screen().id("id:snapshot-row-26").unwrap();
    let list = app.screen().id("id:snapshot-list").unwrap();
    assert_eq!(toolbar, app.screen().id("id:records-toolbar").unwrap());

    press_without_worker_poll(&mut app, "id:compare-mode-1");
    assert_mask(app.screen(), "comparison-results");
    assert!(app.screen().id("id:snapshot-list-loading").is_err());
    app.resume_clock().unwrap();
    app.wait_until("comparison changed", Duration::from_secs(5), |s| {
        s.selected("id:compare-mode-1") == Ok(true)
    })
    .unwrap();
    assert_eq!(row, app.screen().id("id:snapshot-row-26").unwrap());
    let comparison = app.screen().id("id:comparison-results").unwrap();
    press_without_worker_poll(&mut app, "id:raw-26");
    app.wait_for("id:raw-loading").unwrap();
    let host = app.screen().id("id:dialog-host").unwrap();
    assert!(app.screen().id("id:comparison-results-loading").is_err());
    assert!(app.screen().id("id:snapshot-list-loading").is_err());
    app.resume_clock().unwrap();
    app.wait_for("id:raw-result").unwrap();
    assert_eq!(host, app.screen().id("id:dialog-host").unwrap());
    wait(&mut app, "stderr\n\nstdout");
    app.press("关闭").unwrap();
    app.wait_until("dialog gone", Duration::from_secs(5), |s| {
        s.id("id:dialog-host").is_err()
    })
    .unwrap();
    assert_eq!(row, app.screen().id("id:snapshot-row-26").unwrap());
    press_without_worker_poll(&mut app, "id:records-next");
    assert_mask(app.screen(), "snapshot-list");
    assert!(app.screen().id("id:comparison-results-loading").is_err());
    assert_eq!(row, app.screen().id("id:snapshot-row-26").unwrap());
    app.resume_clock().unwrap();
    wait(&mut app, "第 2 页");
    assert_eq!(
        comparison,
        app.screen().id("id:comparison-results").unwrap()
    );
    assert_eq!(toolbar, app.screen().id("id:records-toolbar").unwrap());
    assert_eq!(list, app.screen().id("id:snapshot-list").unwrap());
    assert!(app.screen().id("id:raw-1").is_ok());
}

#[test]
fn event_filters_and_settings_refresh_only_mask_data() {
    let dir = tempfile::tempdir().unwrap();
    let input: Replay = serde_json::from_str(include_str!("../../examples/check-3.json")).unwrap();
    let mut db = db::open(&dir.path().join("replay.sqlite")).unwrap();
    engine::check(&mut db, &Default::default(), "manual", Some(&input)).unwrap();
    drop(db);
    let mut app = manual_replay(&dir);
    wait(&mut app, "运行 #1");
    app.press("id:nav-Events").unwrap();
    wait(&mut app, "控制器重置");
    let tabs = app.screen().id("id:records-toolbar").unwrap();
    let pager = app.screen().id("id:records-pager").unwrap();
    let events = app.screen().id("id:event-list").unwrap();
    press_without_worker_poll(&mut app, "id:event-view-2");
    assert_mask(app.screen(), "event-list");
    assert!(app.screen().texts().join("").contains("控制器重置"));
    app.resume_clock().unwrap();
    wait(&mut app, "没有匹配的记录");
    assert_eq!(tabs, app.screen().id("id:records-toolbar").unwrap());
    assert_eq!(pager, app.screen().id("id:records-pager").unwrap());
    assert_eq!(events, app.screen().id("id:event-list").unwrap());

    press_without_worker_poll(&mut app, "id:nav-Settings");
    let plan = app.screen().id("id:schedule-card").unwrap();
    let config = app.screen().id("id:config-card").unwrap();
    assert_mask(app.screen(), "config-values");
    app.resume_clock().unwrap();
    wait(&mut app, "每 360 分钟");
    fs::write(dir.path().join("config.toml"), "normal_minutes = 90").unwrap();
    press_without_worker_poll(&mut app, "id:refresh");
    assert_mask(app.screen(), "config-values");
    assert_mask(app.screen(), "schedule-status");
    assert!(app.screen().texts().join("").contains("每 360 分钟"));
    app.resume_clock().unwrap();
    wait(&mut app, "每 90 分钟");
    assert_eq!(plan, app.screen().id("id:schedule-card").unwrap());
    assert_eq!(config, app.screen().id("id:config-card").unwrap());
}

#[test]
fn empty_replay_handles_refresh_and_keyboard_navigation() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = start(&dir, 840.);
    wait(&mut app, "暂无检查记录");
    app.press("id:refresh").unwrap();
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

fn start_settings(dir: &tempfile::TempDir) -> Headless {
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
    let source = Source::new(Some(dir.path().into()), false);
    let mut app = start_window(
        Root::new::<Settings>(move || desktop::Launch(source.clone())),
        840.,
    );
    wait(&mut app, "修改频率");
    app
}

#[test]
fn change_minutes_in_settings_and_confirm_the_interval_without_installing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = start_settings(&dir);
    app.press("修改频率").unwrap();
    wait(&mut app, "修改检查频率");
    app.clear("id:normal-minutes").unwrap();
    app.type_text("id:normal-minutes", "20").unwrap();
    wait(&mut app, "不能超过常规");
    assert!(!dir.path().join("config.toml").exists());
    app.clear("id:watch-minutes").unwrap();
    app.type_text("id:watch-minutes", "5").unwrap();
    app.clear("id:retry-minutes").unwrap();
    app.type_text("id:retry-minutes", "15").unwrap();
    wait(&mut app, "需要每 5 分钟");
    app.press("保存频率").unwrap();
    wait(&mut app, "频率已保存");
    wait(&mut app, "每 20 分钟");
    wait(&mut app, "15 分钟后");
    let cfg = diskdelta::config::Config::read(dir.path()).unwrap();
    assert_eq!(
        (cfg.normal_minutes, cfg.watch_minutes, cfg.retry_minutes),
        (20, 5, 15)
    );
    app.press("安装计划").unwrap();
    wait(&mut app, "每 5 分钟唤起一次 CLI");
    app.press("取消").unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn frequency_draft_survives_viewport_and_pixel_ratio_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = start_settings(&dir);
    app.press("修改频率").unwrap();
    wait(&mut app, "修改检查频率");
    app.clear("id:normal-minutes").unwrap();
    app.type_text("id:normal-minutes", "75").unwrap();
    for (width, height, ratio) in [
        (1140., 800., 1.5),
        (840., 570., 2.),
        (1440., 900., 1.25),
        (989., 720., 1.),
    ] {
        app.set_viewport(size(px(width), px(height))).unwrap();
        app.set_environment("change display scale", |env| env.pixel_ratio = ratio)
            .unwrap();
        wait(&mut app, "修改检查频率");
        assert_eq!(
            app.screen().input_field_text("id:normal-minutes").unwrap(),
            Some("75")
        );
        assert!(!dir.path().join("config.toml").exists());
    }
    app.press("取消").unwrap();
    app.press("修改频率").unwrap();
    wait(&mut app, "修改检查频率");
    assert_eq!(
        app.screen().input_field_text("id:normal-minutes").unwrap(),
        Some("360")
    );
}

#[test]
fn select_drive_without_removing_the_saved_list() {
    let dir = tempfile::tempdir().unwrap();
    let input = include_str!("../../examples/check-1.json");
    let mut sample: Replay = serde_json::from_str(input).unwrap();
    let mut second: Replay = serde_json::from_str(input).unwrap();
    let mut other = second.devices.remove(0);
    other.device.path = "/dev/other".into();
    other.raw["model_name"] = "Other NVMe".into();
    other.raw["serial_number"] = "DEMO-B".into();
    other.raw["nvme_smart_health_information_log"]["media_errors"] = 123.into();
    sample.devices.push(other);
    let mut store = db::open(&dir.path().join("replay.sqlite")).unwrap();
    engine::check(&mut store, &Default::default(), "manual", Some(&sample)).unwrap();
    // Two points ensure we exercise the actual canvas rather than the
    // single-reading placeholder.
    sample.at += 60;
    engine::check(&mut store, &Default::default(), "manual", Some(&sample)).unwrap();
    drop(store);
    let mut app = manual_replay(&dir);
    wait(&mut app, "Other NVMe");
    let list = app.screen().id("id:saved-disks").unwrap();
    let card = app.screen().id("id:disk-details").unwrap();
    let plot = app.screen().id("id:trend-plot").unwrap();
    let bounds =
        |s: &nsh_testing::Screen, selector: &str| s.layout(selector).unwrap().unwrap().bounds;
    let plot_bounds = bounds(app.screen(), "id:trend-plot");
    assert!(plot_bounds.size.width.0 > 0.);
    app.pause_clock().unwrap();
    app.press("id:saved-disk-2").unwrap();
    app.fast_forward(Duration::ZERO).unwrap();
    assert_eq!(
        bounds(app.screen(), "id:detail-loading"),
        bounds(app.screen(), "id:disk-details")
    );
    let mask = app
        .screen()
        .view_style("id:detail-loading")
        .unwrap()
        .unwrap();
    assert_eq!(mask.opacity, 0.);
    assert!(app.screen().selected("id:saved-disk-2").unwrap());
    assert_eq!(app.screen().id("id:trend-plot").unwrap(), plot);
    assert_eq!(bounds(app.screen(), "id:trend-plot"), plot_bounds);
    app.resume_clock().unwrap();
    let visible = |s: &nsh_testing::Screen| {
        let text = s.texts().join(" ");
        text.contains("Example NVMe")
            && text.contains("Other NVMe")
            && text.contains("运行 #2")
            && !text.contains("正在读取本机记录")
    };
    assert!(visible(app.screen()));
    app.wait_until("new details", Duration::from_secs(5), |s| {
        assert!(visible(s));
        assert_eq!(s.id("id:saved-disks").unwrap(), list);
        assert_eq!(s.id("id:disk-details").unwrap(), card);
        s.texts().contains(&"盘 2") && s.texts().iter().any(|s| s.contains("123"))
    })
    .unwrap();
    let plot = app.screen().id("id:trend-plot").unwrap();
    let db = dir.path().join("replay.sqlite");
    let moved = dir.path().join("away.sqlite");
    fs::rename(&db, &moved).unwrap();
    app.press("id:saved-disk-1").unwrap();
    wait(&mut app, "无法读取盘 1");
    assert_eq!(app.screen().id("id:trend-plot").unwrap(), plot);
    assert!(app.screen().texts().iter().any(|s| s.contains("123")));
    app.press("返回").unwrap();
    app.wait_until("back to 2", Duration::from_secs(3), |s| {
        s.selected("id:saved-disk-2") == Ok(true) && s.id("id:detail-error").is_err()
    })
    .unwrap();
    assert_eq!(app.screen().id("id:trend-plot").unwrap(), plot);
    fs::rename(moved, db).unwrap();
    assert_eq!(app.screen().id("id:saved-disks").unwrap(), list);
}

#[test]
fn cancel_schedule_confirmations_without_running_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = start_settings(&dir);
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
