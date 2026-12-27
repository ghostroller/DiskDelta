//! A page-scoped notification. Its lifetime belongs to the visible NSH
//! subtree, so leaving this page or starting another action cancels the timer.
use super::style::*;
use diskdelta::app::{Level, Notice};
use nsh_base::toast;
use nsh_core::prelude::*;
use std::time::Duration;

pub(super) fn overlay(
    note: Notice,
    compact: bool,
    dismiss: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let visible = signal(true);
    dynamic(move || {
        if !visible.get() {
            return None;
        }
        let close = move || {
            if visible.get_untracked() {
                visible.set(false);
                dismiss();
            }
        };
        let expanded = signal(false);
        let hover = signal(false);
        let level = note.level;
        if !note.running {
            // No polling. Each hover or expanded result suspends the expiry;
            // collapsing or leaving starts a fresh interval for reading.
            effect(move || {
                if !hover.get() && !expanded.get() {
                    spawn(async move {
                        timer(Duration::from_secs(if level >= Level::Warning {
                            15
                        } else {
                            6
                        }))
                        .await;
                        close();
                    });
                }
            });
        }

        let mut content = col().gap(px(8.));
        let mut header = row()
            .child(
                view()
                    .flex_none()
                    .size(px(9.))
                    .rounded(px(5.))
                    .bg(tone(level)),
            )
            .child(
                body(note.title.clone())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tone(level))
                    .flex_1()
                    .min_w(px(0.)),
            );
        if !note.lines.is_empty() {
            header = header.child(dynamic(move || {
                regular(if expanded.get() { "收起" } else { "详情" })
                    .test_id("notice-details")
                    .on_press(move || expanded.update(|open| *open = !*open))
            }));
        }
        if !note.running {
            header = header.child(regular("关闭").test_id("notice-dismiss").on_press(close));
        }
        content = content.child(header);
        if !note.lines.is_empty() {
            let lines = note.lines.clone();
            let highlight = note.highlight_first;
            content = content.child(dynamic(move || {
                if expanded.get() {
                    Some(col().child(divider()).child(
                        scroll().max_h(px(210.)).child(col().gap(px(6.)).children(
                            lines.iter().enumerate().map(|(i, s)| {
                                body(s.clone())
                                    .selectable(true)
                                    .when(i == 0 && highlight, |t| t.text_color(DANGER))
                            }),
                        )),
                    ))
                } else if level >= Level::Warning || lines.len() == 1 {
                    Some(col().child(muted(lines[0].clone()).number_of_lines(2)))
                } else {
                    None
                }
            }));
        }
        Some(
            view()
                .absolute()
                .bottom(px(if compact { 16. } else { 26. }))
                .right(px(if compact { 16. } else { 26. }))
                .z_index(5)
                .test_id("notice-position")
                .w(px(460.))
                .on_mouse_enter(move |_: &MouseEvent| hover.set(true))
                .on_mouse_leave(move |_: &MouseEvent| hover.set(false))
                .child(
                    toast()
                        .test_id("action-feedback")
                        .accessibility_label(Some(SharedString::from(note.title.clone())))
                        .swipe_direction(None::<nsh_base::SwipeDirection>)
                        .bg(white())
                        .shadow_lg()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(if level == Level::Neutral {
                            LINE
                        } else {
                            tone(level)
                        })
                        .p(px(14.))
                        .child(content),
                ),
        )
    })
}

#[cfg(all(test, feature = "gui-tests"))]
mod tests {
    use super::*;
    use nsh_core::element::Root;
    use nsh_engine::EngineConfig;
    use nsh_testing::Headless;

    fn start() -> Headless {
        struct Example;
        impl Component for Example {
            type Props = crate::desktop::Launch;
            type Event = NoEvent;
            fn view(_: Self::Props, _: Scope<NoEvent>) -> impl IntoElement {
                crate::desktop::main_window(|| {
                    let closed = signal(false);
                    view()
                        .flex_1()
                        .child(body("检查设置"))
                        .child(dynamic(move || closed.get().then(|| body("已关闭通知"))))
                        .child(overlay(
                            Notice {
                                title: "检查依赖    已完成".into(),
                                level: Level::Good,
                                lines: vec!["SQLite 示例".into(), "smartctl 示例".into()],
                                running: false,
                                highlight_first: false,
                            },
                            true,
                            move || closed.set(true),
                        ))
                })
            }
        }
        let root = Root::new::<Example>(|| {
            crate::desktop::Launch(diskdelta::app::Source::new(None, true))
        });
        let mut config = EngineConfig::new(root);
        config.viewport = size(px(840.), px(570.));
        config.clock = nsh_engine::Clock::manual(std::time::SystemTime::UNIX_EPOCH);
        let mut app = Headless::start(config).unwrap();
        app.first_render().unwrap();
        app
    }

    #[test]
    fn dependency_notice_expires_without_reloading_the_page() {
        let mut app = start();
        app.fast_forward(Duration::from_secs(5)).unwrap();
        assert!(app.screen().texts().join("").contains("检查依赖"));
        app.fast_forward(Duration::from_secs(2)).unwrap();
        app.wait_for("text:已关闭通知").unwrap();
        assert!(app.screen().texts().join("").contains("检查设置"));
    }

    #[test]
    fn dependency_notice_expands_and_closes_in_place() {
        let mut app = start();
        let check_corner = |app: &Headless| {
            let bounds = app
                .screen()
                .layout("id:notice-position")
                .unwrap()
                .unwrap()
                .bounds;
            assert_eq!(bounds.origin.x.0 + bounds.size.width.0, 840. - 16.);
            assert_eq!(bounds.origin.y.0 + bounds.size.height.0, 570. - 16.);
        };
        check_corner(&app);
        let wait = |app: &mut Headless, s: &str| {
            app.wait_until(s, Duration::from_secs(2), |screen| {
                screen.texts().join("").contains(s)
            })
            .unwrap()
        };
        wait(&mut app, "检查依赖");
        assert!(!app.screen().texts().join("").contains("smartctl 示例"));
        app.press("id:notice-details").unwrap();
        wait(&mut app, "smartctl 示例");
        check_corner(&app);
        app.fast_forward(Duration::from_secs(8)).unwrap();
        assert!(app.screen().texts().join("").contains("smartctl 示例"));
        app.press("id:notice-dismiss").unwrap();
        wait(&mut app, "已关闭通知");
        let rendered = app.screen().texts().join("");
        assert!(rendered.contains("检查设置") && !rendered.contains("检查依赖"));
    }
}
