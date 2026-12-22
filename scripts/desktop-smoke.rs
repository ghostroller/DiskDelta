//! A real window backed only by an isolated replay. Run with a desktop session
//! or scripts/smoke-linux.sh. No testing controls are built into the GUI.
#[path = "../src/desktop/mod.rs"]
mod desktop;

use desktop::{Desktop, Source};
use diskdelta::{collect::Replay, db, engine};
use eframe::egui::{Context, Event, FontFamily, FontId, ViewportCommand};
use std::{cell::Cell, fs, rc::Rc, time::Duration};

struct Smoke {
    window: Desktop,
    requested: bool,
    rendered: Rc<Cell<bool>>,
}

impl eframe::App for Smoke {
    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.window.update(ctx, frame);
        assert!(ctx.input(|i| i.time) < 30., "window did not finish loading");
        ctx.request_repaint_after(Duration::from_secs(1));
        let Some(loaded) = &self.window.loaded else {
            return;
        };
        if !self.requested {
            let page = loaded.page.as_ref().expect("read-only replay");
            assert_eq!(page.history.len(), 3);
            assert!(page.history[0].reason.contains("增长加快"));
            ctx.fonts_mut(|fonts| {
                let heading = FontId::new(16., FontFamily::Name("heading".into()));
                assert!(fonts.has_glyph(&FontId::proportional(14.), '盘'));
                assert!(fonts.has_glyph(&heading, '盘'));
            });
            self.requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
            return;
        }
        ctx.input(|i| {
            for event in &i.events {
                if let Event::Screenshot { image, .. } = event {
                    assert!(image.width() > 0 && image.height() > 0);
                    assert!(image.pixels.iter().any(|p| *p != image.pixels[0]));
                    println!(
                        "Loaded 3 snapshots and Chinese glyphs, rendered {:?}",
                        image.size
                    );
                    self.rendered.set(true);
                }
            }
        });
        if self.rendered.get() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

fn main() -> eframe::Result {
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
    let rendered = Rc::new(Cell::new(false));
    let result = rendered.clone();
    let source = Source {
        dir: dir.clone(),
        offline: true,
    };
    eframe::run_native(
        "DiskDelta",
        desktop::options(),
        Box::new(move |cc| {
            Ok(Box::new(Smoke {
                window: Desktop::new(&cc.egui_ctx, source),
                requested: false,
                rendered,
            }))
        }),
    )?;
    assert!(result.get(), "window closed before rendering the replay");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert!(before == fs::read(path).unwrap(), "GUI changed replay data");
    println!("Window exited normally, replay unchanged");
    Ok(())
}
