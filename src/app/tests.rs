//! Exercise the complete session against temporary stores. Inventory readings
//! are injected and no test starts a real hardware probe or paired CLI.
use super::records::Rows;
use super::*;
use crate::{collect::Replay, control, db, engine, model::local};
use std::{
    fs,
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

fn source(dir: &TempDir) -> Source {
    Source {
        dir: dir.path().to_owned(),
        offline: true,
    }
}

fn fixtures(dir: &TempDir) {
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

fn two_drives(dir: &TempDir) -> anyhow::Result<Replay> {
    let mut sample: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
    let mut second: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
    let mut other = second.devices.remove(0);
    other.device.path = "/dev/second".into();
    other.raw["model_name"] = "Second NVMe".into();
    other.raw["serial_number"] = "DEMO-B".into();
    sample.devices[0].raw["temperature"] = serde_json::json!({"current": 32});
    sample.devices.push(other);
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    engine::check(&mut db, &Default::default(), "manual", Some(&sample))?;
    Ok(sample)
}

impl Session {
    fn settle(&mut self) -> Screen {
        let start = Instant::now();
        while self.pending() {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "worker did not finish"
            );
            if !self.poll() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.screen()
    }

    fn step(&mut self, command: Command) -> Screen {
        self.dispatch(command);
        self.settle()
    }
}

impl Screen {
    fn saved(self) -> overview::Saved {
        let Content::Overview(overview) = self.content else {
            panic!("expected overview");
        };
        overview.saved
    }

    fn rows(self) -> Rows {
        let Content::Records(records) = self.content else {
            panic!("expected records");
        };
        records.rows
    }

    fn settings(self) -> Settings {
        let Content::Settings(settings) = self.content else {
            panic!("expected settings");
        };
        settings
    }
}

#[test]
fn four_screens_read_replay_and_keep_the_new_directory_offline() -> anyhow::Result<()> {
    let dir = tempdir()?;
    fixtures(&dir);
    let file = dir.path().join("replay.sqlite");
    let bytes = fs::read(&file)?;
    let mut app = Session::new(source(&dir));
    let saved = app.settle().saved();
    assert_eq!(saved.disks[0].name, "Example NVMe");
    let reasons = saved.selected.unwrap().reasons.join("");
    for needle in ["增长加快", "0.5 次/小时", "2 次/小时"] {
        assert!(reasons.contains(needle), "{reasons}");
    }
    for tab in [Tab::Overview, Tab::History, Tab::Events, Tab::Settings] {
        let screen = app.step(Command::Navigate(tab));
        assert!(screen.offline && screen.preview.is_none() && !screen.can_check);
        assert!(screen.summary.unwrap().queue.contains("模拟通知"));
        match (tab, screen.content) {
            (Tab::Overview, Content::Overview(o)) => assert!(o.trend.unwrap().plottable),
            (Tab::History, Content::Records(records)) => {
                let Rows::History {
                    comparison: Some(c),
                    snapshots,
                } = records.rows
                else {
                    panic!("expected a comparison")
                };
                assert_eq!(snapshots.len(), 3);
                assert!(c.endpoints[0].starts_with("#2") && c.endpoints[1].starts_with("#3"));
            }
            (Tab::Events, Content::Records(records)) => {
                let Rows::Events { entries, .. } = records.rows else {
                    panic!("expected events")
                };
                for text in ["控制器重置", "请求超时", "主机或控制器"] {
                    assert!(entries.iter().any(|entry| entry.heading.contains(text)));
                }
            }
            (Tab::Settings, Content::Settings(s)) => {
                assert!(s.values.is_ok() && s.queue.is_ok());
                assert!(!s.available && !s.can_flush);
            }
            _ => panic!("unexpected content on {tab:?}"),
        }
    }
    assert_eq!(fs::read(file)?, bytes);
    assert!(!dir.path().join("diskdelta.sqlite").exists());

    let empty = tempdir()?;
    let after = app.step(Command::SwitchDirectory(empty.path().into()));
    assert!(after.offline && after.tab == Tab::Overview);
    for task in [
        Task::Check,
        Task::Doctor,
        Task::Status,
        Task::Install,
        Task::PreviewUninstall,
        Task::Uninstall,
        Task::Flush,
    ] {
        assert!(!app.allowed(task));
        app.dispatch(Command::Run(task));
        assert!(!app.pending() && app.screen().dialog.is_none());
    }
    app.dispatch(Command::Preview);
    assert!(!app.live.busy() && app.live.at.is_none());
    app.step(Command::Navigate(Tab::History));
    let screen = app.step(Command::Refresh);
    assert!(matches!(
        screen.content,
        Content::Empty {
            heading: "暂无检查记录",
            ..
        }
    ));
    assert_eq!(fs::read_dir(empty.path())?.count(), 0);
    Ok(())
}

#[test]
fn frequency_editor_is_scoped_to_live_settings_and_detects_external_edits() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("config.toml");
    let valid = Command::SaveFrequency(["45".into(), "15".into(), "10".into()]);
    let mut app = Session::new(source(&dir));
    app.step(Command::Navigate(Tab::Settings));
    assert!(app.step(Command::EditFrequency).dialog.is_none());
    app.step(valid.clone());
    assert!(!file.exists());
    let mut app = Session::new(Source::new(Some(dir.path().into()), false));
    app.step(Command::Navigate(Tab::Settings));
    app.step(valid.clone());
    assert!(!file.exists());
    app.step(Command::EditFrequency);
    app.step(Command::SwitchDirectory(dir.path().join("other")));
    assert_eq!(app.source().dir, dir.path());
    let bad = app.step(Command::SaveFrequency([
        "0".into(),
        "30".into(),
        "abc".into(),
    ]));
    assert!(matches!(bad.dialog,Some(Dialog::Frequency(form)) if form.error.is_some()));
    let draft = ["105".into(), "15".into(), "5".into()];
    app.dispatch(Command::DraftFrequency(draft.clone()));
    assert!(
        matches!(app.screen().dialog,Some(Dialog::Frequency(form)) if form.error.is_none() && form.values == draft)
    );
    app.step(Command::Cancel);
    assert!(!file.exists());
    app.step(Command::EditFrequency);
    fs::write(&file, "normal_minutes = 120\n# keep")?;
    let stale = app.step(valid.clone());
    assert!(
        matches!(stale.dialog,Some(Dialog::Frequency(form)) if form.error.as_deref().unwrap().contains("修改"))
    );
    assert_eq!(fs::read_to_string(&file)?, "normal_minutes = 120\n# keep");
    app.step(Command::Cancel);
    app.step(Command::Refresh);
    app.step(Command::EditFrequency);
    let success = app.step(valid);
    assert!(success.dialog.is_none());
    let settings = success.settings();
    assert_eq!(settings.wake_minutes, Some(5));
    assert_eq!(settings.saved.unwrap().0, Level::Warning);
    assert!(fs::read_to_string(&file)?.contains("# keep"));
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[test]
fn disk_selection_only_loads_details_in_the_displayed_overview() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let mut sample = two_drives(&dir)?;
    let mut app = Session::new(source(&dir));
    let initial = app.settle();
    let run = initial.summary.unwrap().run;
    let Content::Overview(initial) = initial.content else {
        panic!("expected overview")
    };
    let disks = initial.saved.disks;
    assert_eq!(disks.len(), 2);
    let (first, second) = (disks[0].id, disks[1].id);
    assert!(disks[0].selected);
    app.dispatch(Command::Metric("temperature".into()));
    app.dispatch(Command::ShowDisk(Tab::Overview, Some(first)));
    assert!(!app.pending());

    // A new check arrives in the background. Its run and snapshots must
    // enter together on explicit refresh, never piecemeal when selecting.
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    sample.at += 60;
    engine::check(&mut db, &Default::default(), "manual", Some(&sample))?;
    app.dispatch(Command::ShowDisk(Tab::Overview, Some(second)));
    assert!(app.pending() && app.reader.is_none());
    let loading = app.screen();
    assert_eq!(loading.summary.unwrap().run, run);
    let Content::Overview(loading) = loading.content else {
        panic!("lost overview")
    };
    assert_eq!(loading.trend.as_ref().unwrap().key, "temperature");
    assert_eq!(loading.saved.selected.as_ref().unwrap().id, first);
    // A key event from the covered card must not redirect to the old disk.
    app.dispatch(Command::ShowDisk(Tab::Events, Some(first)));
    app.dispatch(Command::ShowMetrics(true));
    assert_eq!(app.screen().tab, Tab::Overview);
    assert!(
        matches!(loading.saved.detail_notice, Some(overview::DetailNotice::Loading(id)) if id == second)
    );
    assert_eq!(loading.saved.disks.len(), 2);
    assert!(!loading.saved.disks[0].selected && loading.saved.disks[1].selected);
    assert_eq!(loading.saved.disks[1].valid_at, disks[1].valid_at);

    let loaded = app.settle();
    assert_eq!(loaded.summary.unwrap().run, run);
    let Content::Overview(loaded) = loaded.content else {
        panic!("lost overview")
    };
    assert_eq!(loaded.saved.selected.unwrap().id, second);
    let trend = loaded.trend.unwrap();
    assert_eq!(trend.samples.len(), 1);
    assert_eq!(trend.key, "media_errors");
    let back = app.step(Command::ShowDisk(Tab::Overview, Some(first)));
    let Content::Overview(back) = back.content else {
        panic!("lost overview")
    };
    assert_eq!(back.trend.unwrap().key, "temperature");
    app.dispatch(Command::Refresh);
    assert!(app.reading_page());
    assert_eq!(app.screen().summary.unwrap().run, run);
    assert_eq!(app.screen().saved().selected.unwrap().id, first);
    app.dispatch(Command::Refresh);
    assert!(!app.reload_pending);
    // A click during the refresh must keep both the user's final selection
    // and the new check, without blanking the overview.
    app.dispatch(Command::ShowDisk(Tab::Overview, Some(second)));
    assert!(app.reading_page());
    assert_eq!(app.screen().summary.unwrap().run, run);
    let refreshed = app.settle();
    assert_ne!(refreshed.summary.unwrap().run, run);
    let Content::Overview(refreshed) = refreshed.content else {
        panic!("lost overview")
    };
    assert_eq!(refreshed.saved.selected.unwrap().id, second);
    assert_eq!(refreshed.trend.unwrap().samples.len(), 2);
    Ok(())
}

#[test]
fn disk_details_discard_stale_reads_and_recover_without_losing_the_list() -> anyhow::Result<()> {
    let dir = tempdir()?;
    two_drives(&dir)?;
    let mut app = Session::new(source(&dir));
    let saved = app.settle().saved();
    let (first, second) = (saved.disks[0].id, saved.disks[1].id);
    let select = |disk| Command::ShowDisk(Tab::Overview, Some(disk));
    app.dispatch(Command::ShowMetrics(true));
    app.dispatch(select(second));
    app.dispatch(select(first));
    assert!(!app.pending());
    let Content::Overview(result) = app.settle().content else {
        panic!("lost overview")
    };
    assert!(result.metrics && result.trend.is_none());
    assert_eq!(result.saved.selected.unwrap().id, first);
    assert_eq!(app.page().unwrap().history[0].disk, Some(first));

    let path = dir.path().join("replay.sqlite");
    let away = dir.path().join("unavailable.sqlite");
    fs::rename(&path, &away)?;
    let failed = app.step(select(second));
    assert!(failed.summary.is_some());
    let saved = failed.saved();
    assert_eq!(saved.selected.unwrap().id, first);
    assert!(saved.disks[1].selected);
    assert!(
        matches!(saved.detail_notice, Some(overview::DetailNotice::Failed(id, _)) if id == second)
    );
    fs::rename(&away, &path)?;
    let retry = app.step(select(second)).saved();
    assert!(retry.detail_notice.is_none());
    assert_eq!(retry.selected.unwrap().id, second);

    app.dispatch(select(first));
    let other = tempdir()?;
    let switched = app.step(Command::SwitchDirectory(other.path().into()));
    assert!(switched.summary.is_none() && matches!(switched.content, Content::Empty { .. }));
    Ok(())
}

#[test]
fn local_history_and_event_reads_publish_rows_with_their_own_filters() -> anyhow::Result<()> {
    let dir = tempdir()?;
    two_drives(&dir)?;
    let mut app = Session::new(source(&dir));
    let saved = app.settle().saved();
    let (first, second) = (saved.disks[0].id, saved.disks[1].id);
    let show = |disk| Command::ShowDisk(Tab::History, Some(disk));
    app.step(show(first));
    let original = app.page().unwrap().history[0].id;
    app.dispatch(show(second));
    assert_eq!(app.loading(), Some(Loading::History));
    // The original disk is still visible. Its endpoint must never become
    // the new disk's start, even if a key event arrives through the mask.
    app.dispatch(Command::Endpoint(0, original));
    assert_eq!(app.filter.pair, [None; 2]);
    app.dispatch(Command::CompareMode(1));
    let Content::Records(old) = app.screen().content else {
        panic!("lost history")
    };
    assert_eq!(old.selected, Some(first));
    assert!(matches!(old.rows, Rows::History { comparison: Some(c), .. } if c.mode == 0));
    let Content::Records(new) = app.settle().content else {
        panic!("lost history")
    };
    assert_eq!(new.selected, Some(second));
    assert!(matches!(new.rows, Rows::History { comparison: Some(c), .. } if c.mode == 1));
    app.dispatch(Command::CompareMode(2));
    assert_eq!(app.loading(), Some(Loading::Comparison));
    app.dispatch(Command::Navigate(Tab::Events));
    assert_eq!(app.loading(), Some(Loading::Page));
    assert!(matches!(app.screen().content, Content::Loading));
    app.settle();
    app.dispatch(Command::EventView(1));
    app.dispatch(Command::EventView(2));
    assert_eq!(app.loading(), Some(Loading::Events));
    assert!(matches!(app.screen().rows(), Rows::Events { view: 0, .. }));
    assert!(matches!(app.settle().rows(), Rows::Events { view: 2, .. }));
    assert_eq!(app.loading(), None);
    Ok(())
}

#[test]
fn failed_local_read_and_cancelled_raw_preserve_the_displayed_page() -> anyhow::Result<()> {
    let dir = tempdir()?;
    fixtures(&dir);
    let mut app = Session::new(source(&dir));
    app.step(Command::Navigate(Tab::History));
    let db = dir.path().join("replay.sqlite");
    let away = dir.path().join("unavailable.sqlite");
    fs::rename(&db, &away)?;
    app.dispatch(Command::Inspect(Evidence::Raw(1)));
    assert_eq!(app.loading(), Some(Loading::Evidence));
    assert!(matches!(app.screen().dialog, Some(Dialog::Reading)));
    assert!(!app.reading_page());
    app.dispatch(Command::Cancel);
    assert!(!app.pending() && app.screen().dialog.is_none());
    // Closing the modal requires no DB access, even after a read failure.
    let failed = app.step(Command::Inspect(Evidence::Raw(1)));
    assert!(
        matches!(failed.dialog, Some(Dialog::Raw { text, .. }) if text.contains("无法读取原始输出"))
    );
    app.dispatch(Command::Cancel);
    assert!(!app.pending() && app.screen().dialog.is_none());
    let failed = app.step(Command::CompareMode(1));
    assert_eq!(failed.feedback.unwrap().level, Level::Error);
    assert_eq!(app.filter.mode, 0);
    assert!(matches!(
        app.screen().rows(), Rows::History { comparison: Some(c), snapshots } if c.mode == 0 && snapshots.len() == 3
    ));
    app.dispatch(Command::Dismiss);
    assert!(app.screen().feedback.is_none());
    fs::rename(away, db)?;
    assert!(matches!(
        app.step(Command::CompareMode(1)).rows(), Rows::History { comparison: Some(c), .. } if c.mode == 1
    ));
    Ok(())
}

#[test]
fn settings_refresh_keeps_values_visible_without_using_stale_configuration() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("config.toml");
    fs::write(&file, "normal_minutes = 180")?;
    let mut app = Session::new(Source::new(Some(dir.path().into()), false));
    app.step(Command::Navigate(Tab::Settings));
    fs::write(file, "normal_minutes = 90")?;
    app.dispatch(Command::Refresh);
    assert_eq!(app.loading(), Some(Loading::Refresh));
    let old = app.screen().settings();
    assert!(!old.available && !old.can_flush);
    assert_eq!(old.values.unwrap()[0].1, "每 180 分钟");
    app.dispatch(Command::EditFrequency);
    assert!(app.screen().dialog.is_none());
    app.dispatch(Command::Run(Task::Install));
    assert!(app.screen().dialog.is_none());
    let new = app.settle().settings();
    assert!(new.available);
    assert_eq!(new.values.unwrap()[0].1, "每 90 分钟");
    Ok(())
}

#[test]
fn raw_is_loaded_only_on_request_and_comparisons_cannot_cross_disks() -> anyhow::Result<()> {
    let dir = tempdir()?;
    fixtures(&dir);
    let mut app = Session::new(source(&dir));
    app.step(Command::Navigate(Tab::History));
    let page = app.page().unwrap();
    assert!(app.raw.is_none());
    assert_eq!(
        page.comparison.as_ref().unwrap().as_ref().unwrap().from.id,
        2
    );
    app.step(Command::Endpoint(0, 1));
    for invalid in [1, 999] {
        app.dispatch(Command::Endpoint(1, invalid));
        assert_eq!(app.filter.pair, [Some(1), None]);
        assert!(!app.pending());
    }
    app.step(Command::Endpoint(1, 3));
    app.step(Command::CompareMode(1));
    let dialog = app.step(Command::Inspect(Evidence::Raw(1))).dialog;
    let Some(Dialog::Raw { text, .. }) = dialog else {
        panic!("expected raw output")
    };
    assert!(text.contains("DEMO-A") && text.contains("stderr\n\nstdout\n"));
    let comparison = app
        .page()
        .unwrap()
        .comparison
        .as_ref()
        .unwrap()
        .as_ref()
        .unwrap();
    assert_eq!(comparison.rows[0].delta, "+5");
    app.step(Command::Cancel);
    assert!(app.raw.is_none());
    app.step(Command::ShowDisk(Tab::History, Some(4)));
    assert_eq!(app.filter.pair, [None; 2]);
    app.filter.pair = [Some(1), Some(3)];
    app.step(Command::Refresh);
    assert!(app.page().unwrap().comparison.as_ref().unwrap().is_err());
    Ok(())
}

#[test]
fn raw_pages_preserve_long_unicode_lines_empty_streams_and_scan_boundaries() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let db = db::open(&dir.path().join("replay.sqlite"))?;
    db.execute_batch(
        "INSERT INTO runs(at,trigger,scan,problem,scan_timeout)
        VALUES(1,'manual','','未完成',1);
        INSERT INTO snapshots(run,at,path,kind,raw,stderr,exit,reading,valid,rule,reason)
        VALUES(1,1,'a','sat','','',1,'{}',0,'test','');",
    )?;
    let mut app = Session::new(source(&dir));
    app.settle();
    let head = "快照 #1    退出码 1\nstderr\n";
    let divider = "\nstdout\n";
    let dialog = app.step(Command::Inspect(Evidence::Raw(1))).dialog;
    let Some(Dialog::Raw {
        text,
        previous: false,
        next: false,
        ..
    }) = dialog
    else {
        panic!("expected one empty pair of streams")
    };
    assert_eq!(text, format!("{head}{divider}"));
    app.step(Command::Cancel);
    let diag = format!("{}盘告警", "x".repeat(RAW_BYTES - 1 - head.len()));
    let raw = "日志".repeat(8000);
    db.execute("UPDATE snapshots SET stderr=?,raw=?", (&diag, &raw))?;
    db.execute("UPDATE runs SET scan_stderr=?,scan=?", (&diag, &raw))?;
    for (evidence, prefix) in [
        (Evidence::Raw(1), head),
        (
            Evidence::Scan(1),
            "运行 #1    退出码 未知   超时\n未完成\nstderr\n",
        ),
    ] {
        app.step(Command::Inspect(evidence));
        let mut rebuilt = String::new();
        loop {
            let Some(Dialog::Raw {
                text,
                previous,
                next,
                ..
            }) = app.screen().dialog
            else {
                panic!("missing raw output");
            };
            assert_eq!(previous, !rebuilt.is_empty());
            if evidence == Evidence::Raw(1) && !previous {
                assert_eq!(text.len(), RAW_BYTES - 1);
            }
            assert!(!text.is_empty() && text.len() <= RAW_BYTES + 3);
            rebuilt.push_str(&text);
            let offset = app.raw_offset;
            app.dispatch(Command::LaterBytes);
            assert!(!app.pending());
            if !next {
                assert_eq!(app.raw_offset, offset);
                break;
            }
            assert_eq!(app.raw_offset, offset + RAW_BYTES);
        }
        assert_eq!(rebuilt, format!("{prefix}{diag}{divider}{raw}"));
        app.dispatch(Command::EarlierBytes);
        assert!(matches!(
            app.screen().dialog,
            Some(Dialog::Raw { next: true, .. })
        ));
        app.step(Command::Cancel);
        assert_eq!(app.raw_offset, 0);
        assert!(app.raw.is_none());
    }
    let error = app.step(Command::Inspect(Evidence::Raw(999)));
    assert!(
        matches!(error.dialog, Some(Dialog::Raw { text, .. }) if text.contains("未找到快照 #999"))
    );
    assert!(app.step(Command::Cancel).dialog.is_none());
    assert!(app.page().is_some());
    Ok(())
}

#[test]
fn unconfirmed_only_drive_keeps_health_evidence_and_cannot_be_compared() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let mut fixture: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
    fixture.devices[0].raw["serial_number"] = serde_json::Value::Null;
    fixture.devices[0].raw["nvme_smart_health_information_log"]["critical_warning"] = 4.into();
    engine::check(&mut db, &Default::default(), "manual", Some(&fixture))?;
    let mut app = Session::new(source(&dir));
    let saved = app.settle().saved();
    assert!(saved.selected.is_none() && saved.unconfirmed[0].contains("可靠性下降"));
    let rows = app.step(Command::ShowDisk(Tab::History, None)).rows();
    let Rows::History {
        comparison: None,
        snapshots,
    } = rows
    else {
        panic!("unexpected comparison")
    };
    assert!(snapshots[0].endpoints.is_none() && snapshots[0].reason.contains("可靠性下降"));
    app.dispatch(Command::Endpoint(0, snapshots[0].id));
    assert_eq!(app.filter.pair, [None; 2]);
    Ok(())
}

#[test]
fn rapid_navigation_coalesces_pending_reads_and_drops_stale_data() -> anyhow::Result<()> {
    let empty = tempdir()?;
    let dir = tempdir()?;
    fixtures(&dir);
    let mut app = Session::new(source(&empty));
    app.settle();
    let (sender, receiver) = mpsc::channel();
    app.reader = Some(receiver);
    for _ in 0..100 {
        app.dispatch(Command::Refresh);
    }
    app.dispatch(Command::SwitchDirectory(dir.path().into()));
    app.dispatch(Command::Navigate(Tab::Events));
    assert!(app.reload_pending && app.loaded.is_none());
    assert!(
        sender
            .send(ReadResult {
                page: Err("stale".into()),
                config: None,
                protection: None,
            })
            .is_ok()
    );
    assert!(!app.poll());
    assert!(!app.reload_pending && matches!(app.screen().content, Content::Loading));
    let screen = app.settle();
    assert_eq!(screen.tab, Tab::Events);
    assert_eq!(app.page().unwrap().events.len(), 3);
    Ok(())
}

#[test]
fn settings_use_the_worker_result_even_before_the_first_check() -> anyhow::Result<()> {
    let first = tempdir()?;
    let second = tempdir()?;
    let path = first.path().join("config.toml");
    fs::write(&path, "normal_minutes = 123")?;
    let mut app = Session::new(source(&first));
    app.settle();
    assert!(app.loaded.as_ref().unwrap().config.is_none());
    app.dispatch(Command::Navigate(Tab::Settings));
    // Edit after the worker finishes but before building the first screen.
    app.loaded = Some(
        app.reader
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(8))?,
    );
    fs::write(&path, "invalid = true")?;
    assert_eq!(app.screen().settings().values.unwrap()[0].1, "每 123 分钟");
    assert!(
        app.step(Command::Refresh)
            .settings()
            .values
            .unwrap_err()
            .contains("配置错误")
    );
    fs::write(second.path().join("config.toml"), "normal_minutes = 456")?;
    app.dispatch(Command::SwitchDirectory(second.path().into()));
    let settings = app.step(Command::Navigate(Tab::Settings)).settings();
    assert_eq!(settings.values.unwrap()[0].1, "每 456 分钟");
    for dir in [&first, &second] {
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn diagnostics_keep_unknown_queue_distinct_from_empty_without_writing() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("diskdelta.sqlite");
    let mut app = Session::new(Source {
        offline: false,
        ..source(&dir)
    });
    let unknown = |screen: Screen, cause: &str| {
        let settings = screen.settings();
        assert!(settings.available && settings.values.is_ok() && !settings.can_flush);
        let error = settings.queue.unwrap_err();
        assert!(
            error.contains("待发数量未知") && error.contains(cause),
            "{error}"
        );
    };
    unknown(app.step(Command::Navigate(Tab::Settings)), "暂无数据");
    // Elevated CI accounts can bypass file permissions.
    app.loaded.as_mut().unwrap().page = Err("数据库权限不足".into());
    unknown(app.screen(), "权限不足");
    assert!(!file.exists());
    let db = db::open(&file)?;
    db.execute_batch("BEGIN EXCLUSIVE")?;
    unknown(app.step(Command::Refresh), "数据库忙");
    db.execute_batch("COMMIT")?;
    let empty = app.step(Command::Refresh).settings();
    assert_eq!(empty.queue, Ok(0));
    assert!(!empty.can_flush);
    crate::alerts::enqueue(&db, 1, None, None, "fixture")?;
    let pending = app.step(Command::Refresh).settings();
    assert_eq!(pending.queue, Ok(1));
    assert!(pending.can_flush);
    db.pragma_update(None, "user_version", 1)?;
    drop(db);
    let before = fs::read(&file)?;
    unknown(app.step(Command::Refresh), "版本不兼容");
    assert_eq!(fs::read(file)?, before);
    assert!(!app.tasks.busy());
    Ok(())
}

#[test]
fn active_observation_survives_newer_messages_and_log_only_corrections() -> anyhow::Result<()> {
    let dir = tempdir()?;
    fixtures(&dir);
    fs::write(dir.path().join("config.toml"), "stable_checks = 5")?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let cfg = Config::read(dir.path())?;
    let mut next: Replay = serde_json::from_str(include_str!("../../examples/check-3.json"))?;
    next.at += 60;
    next.logs = Default::default();
    engine::check(&mut db, &cfg, "manual", Some(&next))?;
    crate::alerts::enqueue(&db, next.at, Some(1), None, "另一条提醒")?;

    let mut app = Session::new(source(&dir));
    let details = app.settle().saved().selected.unwrap();
    let [cause, conditions] = details.observation.unwrap();
    assert!(cause.contains("当前观察依据") && cause.contains("稳定 1 / 5 次"));
    assert!(cause.contains("SMART 异常") && cause.contains("重复 I/O"));
    assert!(conditions.contains("需复核") && conditions.contains("介质错误"));
    assert!(details.snapshot.contains("快照 #4"));
    next.at += 60;
    next.logs = serde_json::from_value(serde_json::json!({
        "events":[{"source":"fixture","key":"late","kind":"disconnect",
            "at":1767250700,"hint":"/dev/example","summary":"removed"}]
    }))?;
    engine::check(&mut db, &cfg, "timer", Some(&next))?;

    let updated = app.step(Command::Refresh);
    assert!(updated.summary.as_ref().unwrap().run.contains("运行 #5"));
    let details = updated.saved().selected.unwrap();
    assert!(details.snapshot.contains("快照 #4"));
    let cause = &details.observation.unwrap()[0];
    assert!(cause.contains("SMART 异常") && !cause.contains("重复 I/O"));
    db.execute("UPDATE disks SET watch_smart=0,watch_fields='{}'", [])?;
    let legacy = app.step(Command::Refresh).saved().selected.unwrap();
    let cause = &legacy.observation.unwrap()[0];
    assert!(cause.contains("观察依据不完整") && !cause.contains("SMART 异常"));
    Ok(())
}

#[test]
fn overview_shows_the_active_retry_even_after_a_log_only_watch() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let mut sample: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
    sample.devices[0].timeout = true;
    engine::check(&mut db, &Default::default(), "manual", Some(&sample))?;
    // Existing databases may have an earlier policy deadline from I/O logs.
    db.execute(
        "UPDATE disks SET watch=1,watch_io=1,due=?",
        [sample.at + 1800],
    )?;

    let saved = Session::new(source(&dir)).settle().saved();
    assert_eq!(saved.disks[0].due_label, "下次重试");
    assert_eq!(saved.disks[0].due_at, local(sample.at + 3600));
    Ok(())
}

#[test]
fn refreshed_and_reopened_overview_match_receipts_and_ignore_previous_samples() -> anyhow::Result<()>
{
    let dir = tempdir()?;
    let mut db = db::open(&dir.path().join("replay.sqlite"))?;
    let mut app = Session::new(source(&dir));
    assert!(matches!(
        app.settle().content,
        Content::Empty {
            heading: "暂无检查记录",
            ..
        }
    ));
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

        let refreshed = app.step(Command::Refresh);
        app = Session::new(source(&dir));
        for screen in [refreshed, app.settle()] {
            let summary = screen.summary.as_ref().unwrap();
            assert!(summary.run.contains(&format!("运行 #{id}")));
            assert!(summary.outcome.contains(label), "{}", summary.outcome);
            if id == 3 {
                assert_eq!(screen.saved().disks[0].valid_at, local(next.at - 120));
            }
        }
    }
    Ok(())
}

#[test]
fn history_worker_moves_only_the_current_comparison_between_pages() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let other = tempdir()?;
    for tmp in [&dir, &other] {
        let mut db = db::open(&tmp.path().join("replay.sqlite"))?;
        let mut input: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
        for n in 0..54 {
            input.at += 60;
            input.devices[0].raw["nvme_smart_health_information_log"]["media_errors"] = n.into();
            engine::check(&mut db, &Default::default(), "manual", Some(&input))?;
        }
    }
    fn page(app: &mut Session) -> &mut Page {
        app.loaded.as_mut().unwrap().page.as_mut().unwrap()
    }
    fn marked(app: &mut Session) -> bool {
        let comparison = page(app).comparison.as_mut().unwrap().as_mut().unwrap();
        let from = &mut std::sync::Arc::make_mut(comparison).from;
        // Mark just the in-memory result. Re-running compare reloads the original.
        std::mem::replace(&mut from.reason, "test-marker".into()) == "test-marker"
    }

    let mut app = Session::new(source(&dir));
    app.step(Command::ShowDisk(Tab::History, Some(1)));
    app.step(Command::Endpoint(1, 54));
    app.dispatch(Command::Next);
    assert_eq!(app.loading(), Some(Loading::Snapshots));
    app.dispatch(Command::Next);
    let Content::Records(old) = app.screen().content else {
        panic!("lost history")
    };
    assert_eq!(old.pager.label, "第 1 页");
    let Content::Records(new) = app.settle().content else {
        panic!("lost history")
    };
    assert_eq!(new.pager.label, "第 2 页");
    app.step(Command::Next);
    app.step(Command::Endpoint(0, 1));
    assert_eq!(app.filter.pair, [Some(1), Some(54)]);
    assert!(!marked(&mut app));
    app.step(Command::Previous);
    assert_eq!(page(&mut app).history[0].id, 29);
    assert!(marked(&mut app));
    app.step(Command::Inspect(Evidence::Raw(1)));
    assert!(app.raw.is_some() && marked(&mut app));
    app.step(Command::Cancel);
    app.step(Command::Previous);
    assert!(app.raw.is_none() && marked(&mut app));

    // The cached pair must not keep a database transaction alive.
    let db = db::open(&dir.path().join("replay.sqlite"))?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("BEGIN EXCLUSIVE; ROLLBACK")?;
    app.step(Command::CompareMode(2));
    assert!(!marked(&mut app));
    app.step(Command::Endpoint(1, 53));
    assert!(!marked(&mut app));
    app.step(Command::Next);
    app.step(Command::Next);
    app.step(Command::Endpoint(0, 2));
    assert!(!marked(&mut app));

    // Even if a caller preserves all other filters, changing the source,
    // refresh horizon or disk must independently invalidate the cached pair.
    app.source = source(&other);
    app.reload();
    app.settle();
    assert!(!marked(&mut app));
    app.step(Command::Refresh);
    assert!(!marked(&mut app));
    app.filter.disk = Some(2);
    app.reload();
    app.settle();
    assert!(page(&mut app).comparison.as_ref().unwrap().is_err());
    app.filter.disk = Some(1);
    app.reload();
    app.settle();
    assert!(!marked(&mut app));
    Ok(())
}

#[test]
fn live_preview_keeps_a_failed_check_with_its_saved_run_until_retry() -> anyhow::Result<()> {
    use crate::inventory::{Drive, Physical};

    let dir = tempdir()?;
    let file = dir.path().join("diskdelta.sqlite");
    let mut db = db::open(&file)?;
    let sample: Replay = serde_json::from_str(include_str!("../../examples/check-1.json"))?;
    let failed_at = sample.at - 3600;
    let problem = r#"无法启动 "smartctl"，请检查安装和权限: program not found"#;
    db.execute(
        "INSERT INTO runs(at,trigger,scan,problem) VALUES(?,'manual','',?)",
        (failed_at, problem),
    )?;
    fs::copy(&file, dir.path().join("replay.sqlite"))?;

    let mut app = Session::new(source(&dir));
    let replay = app.settle();
    assert!(replay.preview.is_none() && !replay.can_check);
    let notices = replay.saved().notices.join("");
    assert!(notices.contains(problem) && !notices.contains("立即检查"));
    app.source.offline = false;
    app.live.view.drives.push(Drive {
        physical: Physical {
            name: "Example NVMe".into(),
            path: "/dev/example".into(),
            capacity: 512_000_000_000,
            bus: "NVMe".into(),
            smart: None,
            io: None,
        },
        reading: Some(crate::smart::parse(
            &sample.devices[0].raw.to_string(),
            "",
            0,
        )),
    });

    let failed = app.step(Command::Refresh);
    let live = failed.preview.as_ref().unwrap();
    assert!(live.drives[0].status.contains("SMART 已读取") && live.notices.is_empty());
    let summary = failed.summary.as_ref().unwrap();
    assert!(summary.run.contains(&local(failed_at)) && summary.run.contains("运行 #1"));
    assert_eq!(summary.outcome, "采集失败");
    assert_eq!(summary.level, Level::Error);
    let notices = failed.saved().notices.join("");
    assert!(notices.contains(problem) && notices.contains("点击“立即检查”"));
    let expanded = app.step(Command::Expand(0));
    assert!(!expanded.preview.unwrap().drives[0].metrics.is_empty());
    assert_eq!(expanded.summary.unwrap().outcome, "采集失败");

    engine::check(&mut db, &Default::default(), "manual", Some(&sample))?;
    let refreshed = app.step(Command::Refresh);
    let summary = refreshed.summary.as_ref().unwrap();
    assert!(summary.run.contains("运行 #2") && summary.outcome == "采集完成");
    assert_eq!(summary.level, Level::Good);
    assert!(refreshed.saved().notices.is_empty());
    app.dispatch(Command::Navigate(Tab::Events));
    let rows = app.step(Command::EventView(2)).rows();
    let Rows::Events { entries, .. } = rows else {
        panic!("expected scan history")
    };
    assert_eq!(entries[0].summary, problem);
    assert_eq!(entries[0].scan, Some(1));
    Ok(())
}

#[test]
fn preview_survives_missing_history_and_is_disabled_for_replay() -> anyhow::Result<()> {
    use crate::inventory::{Drive, Physical};
    let dir = tempdir()?;
    let mut app = Session::new(source(&dir));
    app.live.view.drives.push(Drive {
        physical: Physical {
            path: "/dev/disk4".into(),
            name: "Test USB Device".into(),
            capacity: 0,
            bus: "USB".into(),
            smart: None,
            io: None,
        },
        reading: None,
    });
    assert!(app.settle().preview.is_none());
    app.source.offline = false;
    let screen = app.step(Command::Refresh);
    assert!(screen.can_check && matches!(screen.content, Content::Empty { .. }));
    assert_eq!(screen.preview.unwrap().drives[0].name, "Test USB Device");
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}
