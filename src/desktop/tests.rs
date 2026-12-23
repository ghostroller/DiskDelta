//! Drive the actual egui widgets with a virtual display, without starting
//! native services or requiring a window server in CI.
use super::*;
use diskdelta::{collect::Replay, db, engine};
use std::{fs, time::Duration};

fn source(dir: &tempfile::TempDir) -> Source {
    Source {
        dir: dir.path().to_owned(),
        offline: true,
    }
}
fn fixtures(dir: &tempfile::TempDir) {
    let mut db = db::open(&dir.path().join("replay.sqlite")).unwrap();
    for json in [
        include_str!("../../examples/check-1.json"),
        include_str!("../../examples/check-2.json"),
        include_str!("../../examples/check-3.json"),
    ] {
        let fixture: Replay = serde_json::from_str(json).unwrap();
        engine::check(&mut db, &Default::default(), "manual", Some(&fixture)).unwrap();
    }
}

fn frame(app: &mut Desktop, ctx: &Context, w: f32, events: Vec<Event>) -> String {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w, 760.))),
        events,
        ..Default::default()
    };
    let out = ctx.run(input, |ctx| app.draw(ctx));
    out.shapes
        .iter()
        .filter_map(|s| match &s.shape {
            Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn wait(app: &mut Desktop, ctx: &Context) {
    if let Some(rx) = app.reader.take() {
        app.loaded = Some(rx.recv_timeout(Duration::from_secs(8)).unwrap());
    }
    frame(app, ctx, 1120., vec![]);
}

#[test]
fn four_screens_read_real_replay_without_touching_the_live_store() {
    let dir = tempfile::tempdir().unwrap();
    fixtures(&dir);
    let file = dir.path().join("replay.sqlite");
    let bytes = fs::read(&file).unwrap();
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    wait(&mut app, &ctx);
    for (tab, expected) in [
        (
            Tab::Overview,
            vec!["增长加快", "Example NVMe", "0.5 次/小时", "2 次/小时"],
        ),
        (Tab::History, vec!["起点", "终点", "仅异常", "采集历史"]),
        (Tab::Events, vec!["控制器重置", "请求超时", "主机或控制器"]),
        (Tab::Settings, vec!["离线回放", "配置", "通知"]),
    ] {
        app.filter.show(tab, None);
        app.reload(&ctx);
        wait(&mut app, &ctx);
        for w in [840., 1120.] {
            let text = frame(&mut app, &ctx, w, vec![]);
            for needle in &expected {
                assert!(text.contains(needle), "{needle} missing on {tab:?}: {text}");
            }
            assert!(!text.contains("立即检查"));
            assert!(!app.tasks.busy());
            assert!(app.reader.is_none());
        }
    }
    assert_eq!(bytes, fs::read(file).unwrap());
    assert!(!dir.path().join("diskdelta.sqlite").exists());
}

#[test]
fn keyboard_navigation_and_refresh_leave_empty_directory_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    wait(&mut app, &ctx);
    for key in [Key::Tab, Key::Tab, Key::Enter] {
        frame(
            &mut app,
            &ctx,
            1120.,
            vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
    }
    assert_eq!(app.filter.tab, Tab::History);
    wait(&mut app, &ctx);
    assert!(frame(&mut app, &ctx, 840., vec![]).contains("暂无检查记录"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn raw_is_loaded_only_on_request_and_comparisons_cannot_cross_disks() {
    let dir = tempfile::tempdir().unwrap();
    fixtures(&dir);
    let s = source(&dir);
    let mut f = Filter {
        tab: Tab::History,
        ..Default::default()
    };
    let p = load(&s, &f, None).unwrap();
    assert!(p.evidence.is_none());
    assert_eq!(p.comparison.unwrap().unwrap().from.id, 2);
    f.pair = [Some(1), Some(3)];
    f.mode = 1;
    f.evidence = Some(Evidence::Raw(1));
    let p = load(&s, &f, None).unwrap();
    let evidence = p.evidence.unwrap();
    assert!(evidence.contains("DEMO-A") && evidence.contains("stderr\n\nstdout\n"));
    assert_eq!(p.comparison.unwrap().unwrap().rows[0].delta, "+5");
    f.show(Tab::History, Some(4));
    assert_eq!(f.pair, [None, None]);
    assert!(f.evidence.is_none());
    f.pair = [Some(1), Some(3)];
    assert!(load(&s, &f, None).unwrap().comparison.unwrap().is_err());
}

#[test]
fn unconfirmed_only_drive_keeps_health_evidence_on_both_views() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = db::open(&dir.path().join("replay.sqlite")).unwrap();
    let mut fixture: Replay =
        serde_json::from_str(include_str!("../../examples/check-1.json")).unwrap();
    fixture.devices[0].raw["serial_number"] = serde_json::Value::Null;
    fixture.devices[0].raw["nvme_smart_health_information_log"]["critical_warning"] = 4.into();
    engine::check(&mut db, &Default::default(), "manual", Some(&fixture)).unwrap();
    drop(db);
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    wait(&mut app, &ctx);
    for tab in [Tab::Overview, Tab::History] {
        app.filter.show(tab, None);
        app.reload(&ctx);
        wait(&mut app, &ctx);
        let text = frame(&mut app, &ctx, 1120., vec![]);
        assert!(text.contains("可靠性下降"), "{tab:?}: {text}");
        assert!(!text.contains("设为起点"));
    }
}

#[test]
fn navigation_icons_and_visible_text_share_a_center_on_scaled_displays() {
    let ctx = Context::default();
    setup(&ctx);
    for scale in [1., 1.25, 1.5, 2.] {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(158., 400.))),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let out = ctx.run(input, |ctx| {
            CentralPanel::default().show(ctx, |ui| {
                for (_, label, icon) in MENU {
                    nav(ui, label, icon, false);
                }
            });
        });
        let mut icons = Rect::NOTHING;
        let mut count = 0;
        for shape in out.shapes {
            match shape.shape {
                Shape::Text(t) => {
                    let center = t.pos.y + t.galley.mesh_bounds.center().y;
                    assert!(icons.is_positive());
                    assert!(
                        (center - icons.center().y).abs() * scale <= 1.,
                        "{} at {scale}",
                        t.galley.text()
                    );
                    icons = Rect::NOTHING;
                    count += 1;
                }
                Shape::Rect(r) if r.rect.width() > 30. => {}
                s => icons |= s.visual_bounding_rect(),
            }
        }
        assert_eq!(count, MENU.len());
    }
}

#[test]
fn rapid_navigation_coalesces_pending_reads_and_drops_stale_data() {
    let dir = tempfile::tempdir().unwrap();
    fixtures(&dir);
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    wait(&mut app, &ctx);
    let (sender, receiver) = mpsc::channel();
    app.reader = Some(receiver);
    for _ in 0..100 {
        app.reload(&ctx);
    }
    app.filter.show(Tab::Events, None);
    app.reload(&ctx);
    assert!(app.reload_pending && app.loaded.is_none());
    assert!(
        sender
            .send(ReadResult {
                page: Err("stale".into()),
                config: None
            })
            .is_ok()
    );
    frame(&mut app, &ctx, 1120., vec![]);
    assert!(!app.reload_pending && app.loaded.is_none());
    wait(&mut app, &ctx);
    assert_eq!(app.loaded.unwrap().page.unwrap().events.len(), 3);
}

#[test]
fn settings_read_config_off_the_ui_thread_even_before_the_first_check() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let path = first.path().join("config.toml");
    fs::write(&path, "normal_minutes = 123").unwrap();
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&first));
    wait(&mut app, &ctx);
    assert!(app.loaded.as_ref().unwrap().config.is_none());
    app.filter.show(Tab::Settings, None);
    app.reload(&ctx);
    // Change the file after worker completion but before the first draw.
    // Rendering must only consume the result delivered by the worker.
    app.loaded = Some(
        app.reader
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(8))
            .unwrap(),
    );
    fs::write(&path, "invalid = true").unwrap();
    assert!(frame(&mut app, &ctx, 1120., vec![]).contains("每 123 分钟"));
    app.reload(&ctx);
    wait(&mut app, &ctx);
    assert!(frame(&mut app, &ctx, 1120., vec![]).contains("配置错误"));
    fs::write(second.path().join("config.toml"), "normal_minutes = 456").unwrap();
    app.source = source(&second);
    app.reload(&ctx);
    wait(&mut app, &ctx);
    let text = frame(&mut app, &ctx, 1120., vec![]);
    assert!(text.contains("每 456 分钟") && !text.contains("配置错误"));
    for dir in [&first, &second] {
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn diagnostics_keep_unknown_queue_distinct_from_empty_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("diskdelta.sqlite");
    let ctx = Context::default();
    let mut app = Desktop::new(
        &ctx,
        Source {
            dir: dir.path().into(),
            offline: false,
        },
    );
    wait(&mut app, &ctx);
    app.filter.show(Tab::Settings, None);
    let refresh = |app: &mut Desktop| {
        app.reload(&ctx);
        wait(app, &ctx);
        frame(app, &ctx, 1120., vec![])
    };
    let unknown = |text: String, cause: &str| {
        for needle in [cause, "待发数量未知", "查询计划", "检查设置"] {
            assert!(text.contains(needle), "{needle} missing: {text}");
        }
        assert!(!text.contains("通知 0 条"));
    };
    unknown(refresh(&mut app), "暂无数据");
    // Inject a denied read because elevated CI users can bypass file modes.
    app.loaded.as_mut().unwrap().page = Err("数据库权限不足".into());
    unknown(frame(&mut app, &ctx, 1120., vec![]), "权限不足");
    assert!(!file.exists());
    let db = db::open(&file).unwrap();
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    unknown(refresh(&mut app), "数据库忙");
    db.execute_batch("COMMIT").unwrap();
    let text = refresh(&mut app);
    assert!(
        text.contains("通知 0 条") && !text.contains("数量未知"),
        "{text}"
    );
    db.pragma_update(None, "user_version", 1).unwrap();
    drop(db);
    let before = fs::read(&file).unwrap();
    unknown(refresh(&mut app), "版本不兼容");
    assert_eq!(fs::read(file).unwrap(), before);
    assert!(!app.tasks.busy());
}

#[test]
fn active_observation_survives_newer_messages_and_log_only_corrections() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    fixtures(&dir);
    fs::write(dir.path().join("config.toml"), "stable_checks = 5")?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let cfg = Config::read(dir.path())?;
    let mut next: Replay = serde_json::from_str(include_str!("../../examples/check-3.json"))?;
    next.at += 60;
    next.logs = Default::default();
    engine::check(&mut db, &cfg, "manual", Some(&next))?;
    diskdelta::alerts::enqueue(&db, next.at, Some(1), None, "另一条提醒")?;
    let ctx = Context::default();
    let open = || {
        let mut app = Desktop::new(&ctx, source(&dir));
        wait(&mut app, &ctx);
        frame(&mut app, &ctx, 1120., vec![])
    };
    let both = open();
    for needle in [
        "当前观察依据",
        "SMART 异常",
        "重复 I/O",
        "稳定 1 / 5 次",
        "需复核",
        "介质错误",
        "快照 #4",
    ] {
        assert!(both.contains(needle), "{needle} missing: {both}");
    }
    next.at += 60;
    next.logs = serde_json::from_value(serde_json::json!({
        "events":[{"source":"fixture","key":"late","kind":"disconnect",
            "at":1767250700,"hint":"/dev/example","summary":"removed"}]
    }))?;
    engine::check(&mut db, &cfg, "timer", Some(&next))?;
    let smart = open();
    assert!(
        smart.contains("SMART 异常") && !smart.contains("重复 I/O"),
        "{smart}"
    );
    assert!(
        smart.contains("快照 #4") && smart.contains("运行 #5"),
        "{smart}"
    );
    db.execute("UPDATE disks SET watch_smart=0,watch_fields='{}'", [])?;
    let legacy = open();
    assert!(
        legacy.contains("观察依据不完整") && !legacy.contains("SMART 异常"),
        "{legacy}"
    );
    Ok(())
}

#[test]
fn overview_shows_the_active_retry_even_after_a_log_only_watch() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let mut sample: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
    sample.devices[0].timeout = true;
    engine::check(&mut db, &Default::default(), "manual", Some(&sample))?;
    // Existing databases may have an earlier policy deadline from I/O logs.
    db.execute(
        "UPDATE disks SET watch=1,watch_io=1,due=?",
        [sample.at + 1800],
    )?;
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    wait(&mut app, &ctx);
    let text = frame(&mut app, &ctx, 1120., vec![]);
    assert!(
        text.contains("下次重试") && text.contains(&local(sample.at + 3600)[..16]),
        "{text}"
    );
    assert!(!text.contains(&local(sample.at + 1800)[..16]), "{text}");
    Ok(())
}

#[test]
fn refreshed_and_reopened_overview_match_receipts_and_ignore_previous_samples() -> anyhow::Result<()>
{
    use diskdelta::control;
    let dir = tempfile::tempdir()?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    wait(&mut app, &ctx);
    assert!(frame(&mut app, &ctx, 1120., vec![]).contains("暂无检查记录"));
    let mut next: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
    for (id, label) in [
        (1, "采集完成"),
        (2, "仅处理日志"),
        (3, "采集失败"),
        (4, "休眠跳过"),
        (5, "采集部分失败"),
        (6, "采集失败"),
    ] {
        next.at += 60;
        next.devices[0].timeout = id == 3;
        next.devices[0].exit = if matches!(id, 4 | 6) { 3 } else { 0 };
        if id == 4 {
            next.devices[0].raw["power_mode"] = "STANDBY".into();
        } else {
            next.devices[0]
                .raw
                .as_object_mut()
                .unwrap()
                .remove("power_mode");
        }
        if id == 6 {
            next.devices.truncate(1);
            next.devices[0].stderr = "Permission denied".into();
        }
        if id == 5 {
            let mut second: Replay =
                serde_json::from_str(include_str!("../../examples/check-1.json"))?;
            let b = &mut second.devices[0];
            b.device.path = "B".into();
            b.raw["serial_number"] = "B".into();
            b.timeout = true;
            next.devices.extend(second.devices);
        }
        if id == 2 {
            engine::check(&mut db, &Default::default(), "timer", Some(&next))?;
        } else {
            let reply = control::check(
                &mut db,
                |db| engine::check(db, &Default::default(), "manual", Some(&next)),
                |_| Ok(()),
            )?;
            assert!(reply.lines[0].contains(label), "{reply:?}");
        }
        app.reload(&ctx);
        wait(&mut app, &ctx);
        let text = frame(&mut app, &ctx, 1120., vec![]);
        assert!(
            text.contains(&format!("运行 #{id}")) && text.contains(label),
            "{text}"
        );
        if id == 3 {
            assert!(text.contains(&local(next.at - 120)), "{text}");
        }
        app = Desktop::new(&ctx, source(&dir));
        wait(&mut app, &ctx);
        let reopened = frame(&mut app, &ctx, 1120., vec![]);
        assert!(
            reopened.contains(&format!("运行 #{id}")) && reopened.contains(label),
            "{reopened}"
        );
    }
    Ok(())
}

#[test]
fn history_worker_moves_only_the_current_comparison_between_pages() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    for tmp in [&dir, &other] {
        let mut db = db::open(&tmp.path().join("replay.sqlite"))?;
        let mut input: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
        for n in 0..54 {
            input.at += 60;
            input.devices[0].raw["nvme_smart_health_information_log"]["media_errors"] = n.into();
            engine::check(&mut db, &Default::default(), "manual", Some(&input))?;
        }
    }
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    wait(&mut app, &ctx);
    app.filter.show(Tab::History, Some(1));
    app.filter.pair = [Some(1), Some(54)];
    let read = |app: &mut Desktop| {
        app.reload(&ctx);
        wait(app, &ctx);
    };
    fn page(app: &mut Desktop) -> &mut Page {
        app.loaded.as_mut().unwrap().page.as_mut().unwrap()
    }
    fn marked(app: &mut Desktop) -> bool {
        let from = &mut page(app)
            .comparison
            .as_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .from;
        // Mark just the in-memory result. Re-running compare reloads the original.
        std::mem::replace(&mut from.reason, "test-marker".into()) == "test-marker"
    }
    read(&mut app);
    assert!(!marked(&mut app));
    let next = page(&mut app).next.unwrap();
    app.filter.pages.push(next);
    read(&mut app);
    assert_eq!(page(&mut app).history[0].id, 29);
    assert!(marked(&mut app));
    app.filter.evidence = Some(Evidence::Raw(1));
    read(&mut app);
    assert!(page(&mut app).evidence.is_some() && marked(&mut app));
    app.filter.evidence = None;
    app.filter.pages.pop();
    read(&mut app);
    assert!(page(&mut app).evidence.is_none() && marked(&mut app));
    let db = db::open(&dir.path().join("replay.sqlite"))?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("BEGIN EXCLUSIVE; ROLLBACK")?;
    app.filter.mode = 2;
    read(&mut app);
    assert!(!marked(&mut app));
    app.filter.pair[0] = Some(2);
    read(&mut app);
    assert!(!marked(&mut app));
    app.filter.pair[1] = Some(53);
    read(&mut app);
    assert!(!marked(&mut app));
    app.source = source(&other);
    read(&mut app);
    assert!(!marked(&mut app));
    app.filter.pages.clear();
    read(&mut app);
    assert!(!marked(&mut app));
    app.filter.disk = Some(2);
    read(&mut app);
    assert!(page(&mut app).comparison.as_ref().unwrap().is_err());
    app.filter.disk = Some(1);
    read(&mut app);
    assert!(!marked(&mut app));
    Ok(())
}

#[test]
fn preview_survives_missing_history_and_is_disabled_for_replay() {
    use diskdelta::inventory::{Drive, DriverIo, Physical};

    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::default();
    let mut app = Desktop::new(&ctx, source(&dir));
    app.live.start(&ctx, &app.source);
    assert!(!app.live.busy());
    app.live.view.drives.push(Drive {
        physical: Physical {
            path: "/dev/disk4".into(),
            name: "Test USB Device".into(),
            capacity: 2_000_398_934_016,
            bus: "USB".into(),
            smart: Some("当前 macOS 接口未读到 USB 硬盘的 SMART 数据".into()),
            io: Some(DriverIo {
                read: 1000,
                written: 0,
                read_errors: 2,
                write_errors: 0,
            }),
        },
        reading: None,
    });
    wait(&mut app, &ctx);
    assert!(!frame(&mut app, &ctx, 840., vec![]).contains("Test USB Device"));
    app.source.offline = false;
    app.reload(&ctx);
    wait(&mut app, &ctx);
    for width in [840., 1120.] {
        let text = frame(&mut app, &ctx, width, vec![]);
        for needle in [
            "Test USB Device",
            "2.00 TB",
            "未读到 USB",
            "读错误 2 次",
            "重新检测",
            "立即检查",
        ] {
            assert!(text.contains(needle), "{needle}: {text}");
        }
        assert!(!text.contains("自评通过"));
    }
    assert!(!app.live.busy());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
