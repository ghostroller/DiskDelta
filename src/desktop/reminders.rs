//! An on-demand NSH window, independent of the dashboard and its hardware preview.
use super::style::*;
use diskdelta::app::{Level, reminders::Reminder};
use nsh_core::{
    desktop::{WindowAttributes, WindowLevel},
    element::{AnyValue, PropError, PropSpec, Root, TsTypes, desktop},
    prelude::*,
};
use std::{path::PathBuf, process::Command};

#[derive(Clone, Default, PartialEq)]
struct Batch {
    dir: PathBuf,
    entries: Vec<Reminder>,
    ready: Option<String>,
}

// Native paths and pre-validated data, never script props.
impl Props for Batch {
    fn spec(_: &mut TsTypes) -> Vec<PropSpec> {
        vec![]
    }
    fn initial() -> Self {
        Self::default()
    }
    fn set(&mut self, _: &str, _: Option<AnyValue>) -> Result<bool, PropError> {
        Ok(false)
    }
    fn set_slot(&mut self, _: &str, _: Option<Slot>) -> bool {
        false
    }
    fn set_children(&mut self, _: Children) -> bool {
        false
    }
}

// The desktop-smoke example also compiles the shared desktop module, but
// it intentionally launches only the offline overview.
#[allow(dead_code)]
pub(crate) fn root(dir: PathBuf, entries: Vec<Reminder>, ready: Option<String>) -> Root {
    let batch = Batch {
        dir,
        entries,
        ready,
    };
    Root::new::<Reminders>(move || batch.clone())
}

struct Reminders;

impl Component for Reminders {
    type Props = Batch;
    type Event = NoEvent;
    fn view(batch: Batch, _: Scope<NoEvent>) -> impl IntoElement {
        let mut attributes = WindowAttributes::default();
        attributes.min_size = Some(Some(size(px(470.), px(300.))));
        attributes.level = Some(WindowLevel::Floating);
        attributes.close_on_escape = Some(true);
        let height = match batch.entries.len() {
            1 => 330.,
            2 => 432.,
            _ => 556.,
        };
        desktop::window()
            .id("main")
            .title("DiskDelta · 硬盘提醒")
            .default_size(size(px(588.), px(height)))
            .attributes(attributes)
            .on_open_change(|e| {
                if !e.open {
                    desktop::quit();
                }
            })
            .content(move || panel(batch.clone()))
    }
}

fn entry(item: Reminder) -> View {
    let (level, label) = match item.level {
        Level::Good => (Level::Good, "恢复常规检查"),
        Level::Error => (Level::Error, "请检查"),
        _ => (Level::Warning, "请核对"),
    };
    card()
        .p(px(15.))
        .gap(px(9.))
        .child(
            line()
                .child(title(item.subject).text_size(px(15.)))
                .child(tag(label, level))
                .child(spacer())
                .child(muted(item.at).tabular_nums()),
        )
        .child(body(item.message).selectable(true))
}

fn panel(batch: Batch) -> View {
    let Batch {
        dir,
        entries,
        ready,
    } = batch;
    let level = entries
        .iter()
        .map(|m| m.level)
        .max()
        .unwrap_or(Level::Neutral);
    let count = entries.len();
    let failed = signal(false);
    let mut panel = col()
        .flex_1()
        .gap(px(0.))
        .bg(BACK)
        .child(
            row()
                .bg(white())
                .border_b_1()
                .border_color(LINE)
                .p(px(18.))
                .gap(px(12.))
                .child(logo())
                .child(title("硬盘提醒").text_size(px(20.)))
                .child(spacer())
                .child(tag(format!("共 {count} 条"), level)),
        )
        .child(
            scroll().flex_1().child(
                col()
                    .gap(px(10.))
                    .p(px(16.))
                    .children(entries.into_iter().map(entry)),
            ),
        )
        .child(dynamic(move || {
            failed.get().then(|| {
                danger("无法打开总览，请从应用菜单启动 DiskDelta。")
                    .px(px(16.))
                    .pb(px(8.))
            })
        }))
        .child(
            row()
                .p(px(14.))
                .bg(white())
                .border_t_1()
                .border_color(LINE)
                .child(spacer())
                .child(
                    regular("关闭")
                        .test_id("close-reminder")
                        .on_press(desktop::quit),
                )
                .child(
                    target()
                        .bg(ACCENT)
                        .h(px(34.))
                        .px(px(16.))
                        .hover(|v| v.bg(rgb(0x056b60)))
                        .child(
                            body("查看硬盘总览")
                                .text_color(white())
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .on_press(move || {
                            let opened = std::env::current_exe().and_then(|exe| {
                                Command::new(exe).arg("--data-dir").arg(&dir).spawn()
                            });
                            if opened.is_ok() {
                                desktop::quit();
                            } else {
                                failed.set(true);
                            }
                        }),
                ),
        );
    if let Some(key) = ready {
        let token = stored(Some(key));
        panel = panel.on_layout(move |b: &Bounds<Points>| {
            if b.size.width.0 > 0.
                && b.size.height.0 > 0.
                && let Some(key) = token.with(Option::take)
            {
                spawn(async move {
                    next_frame().await;
                    #[cfg(windows)]
                    if diskdelta::notify::popup::ready(&key).is_err() {
                        desktop::quit();
                    }
                    #[cfg(not(windows))]
                    drop(key);
                });
            }
        });
    }
    panel
}

#[cfg(all(test, feature = "gui-tests"))]
mod tests {
    use super::*;
    use nsh_engine::EngineConfig;
    use nsh_testing::Headless;

    #[test]
    fn alert_batch_is_a_dismissible_window_without_a_hardware_preview() {
        let demo = |level, message: &str| Reminder {
            subject: "盘 2".into(),
            at: "2026-01-01 12:00:00 +08:00".into(),
            message: message.into(),
            level,
        };
        let mut config = EngineConfig::new(root(
            PathBuf::new(),
            vec![
                demo(Level::Error, "设备告警，请备份数据"),
                demo(Level::Good, "观察结束"),
            ],
            None,
        ));
        config.viewport = size(px(588.), px(432.));
        config.environment.os = nsh_core::platform::Os::Linux;
        config.environment.idiom = nsh_core::platform::Idiom::Desktop;
        let mut app = Headless::start(config).unwrap();
        app.first_render().unwrap();
        let text = app.screen().texts().join(" ");
        for expected in [
            "共 2 条",
            "盘 2",
            "请备份数据",
            "恢复常规检查",
            "查看硬盘总览",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("重新检测") && !text.contains("立即检查"));
        app.press("id:close-reminder").unwrap();
        assert!(app.quit());
    }
}
