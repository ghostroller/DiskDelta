//! NSH is a thin adapter around the application session. A signal invalidates
//! the visible tree on a command or worker update, never on an idle timer.
mod evidence;
mod overview;
mod picker;
mod plot;
mod settings;
mod style;

use diskdelta::app::{
    Command, Content, Dialog as AppDialog, Level, Screen, Session, Source, Tab, Task as Operation,
};
use nsh_core::{
    desktop::WindowAttributes,
    element::{AnyValue, Owner, PropError, PropSpec, Root, TsTypes, desktop},
    prelude::*,
};
#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(windows)]
use nsh_platform_windows as platform;
use std::{process::ExitCode, time::Duration};
use style::*;

// Rust-only root props preserve the OS path, including non-Unicode directory
// names. No conversion to JavaScript strings or process-wide state is needed.
#[derive(Clone, PartialEq)]
pub(crate) struct Launch(pub Source);

impl Props for Launch {
    fn spec(_: &mut TsTypes) -> Vec<PropSpec> {
        vec![]
    }
    fn initial() -> Self {
        Self(Source {
            dir: Default::default(),
            offline: true,
        })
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

const MENU: [(Tab, &str); 4] = [
    (Tab::Overview, "硬盘总览"),
    (Tab::History, "快照对比"),
    (Tab::Events, "系统事件"),
    (Tab::Settings, "计划与诊断"),
];

pub(crate) fn run(root: Root) -> ExitCode {
    let options = platform::AppOptions {
        app_id: "local.diskdelta.desktop".into(),
        title: "DiskDelta".into(),
        size: (1140, 800),
        ..Default::default()
    };
    let result = platform::run_app(platform::AppSource::Rust(root), options);
    #[cfg(target_os = "linux")]
    {
        if result == platform::gtk4::glib::ExitCode::SUCCESS {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
    #[cfg(not(target_os = "linux"))]
    result
}

pub(crate) fn main_window<E: IntoElement>(content: impl Fn() -> E + 'static) -> impl IntoElement {
    let mut attributes = WindowAttributes::default();
    attributes.min_size = Some(Some(size(px(840.), px(570.))));
    desktop::window()
        .id("main")
        .title("DiskDelta")
        .default_size(size(px(1140.), px(800.)))
        .attributes(attributes)
        .on_open_change(|e| {
            if !e.open {
                desktop::quit()
            }
        })
        .content(content)
}

#[derive(Clone, Copy)]
struct Ui {
    owner: Owner,
    session: Stored<Session>,
    version: Signal<u64>,
    picker_error: Signal<Option<String>>,
}

impl Ui {
    fn send(self, cmd: Command) {
        self.session.with(|app| app.dispatch(cmd));
        self.version.update(|v| *v += 1);
    }

    fn pick_directory(self) {
        let dir = self.session.with(|s| s.source().dir.clone());
        self.picker_error.set(None);
        // A worker update may redraw the button while the native picker is open.
        self.owner.run(|| {
            spawn(async move {
                match file_dialog()
                    .title("选择 DiskDelta 数据目录")
                    .directory(dir)
                    .open_folder()
                    .await
                {
                    Ok(Some(dir)) => self.send(Command::SwitchDirectory(dir)),
                    Ok(None) => {}
                    Err(e) => self
                        .picker_error
                        .set(Some(format!("无法打开目录选择器。{e}"))),
                }
            })
        });
    }
}

pub(crate) fn mount(session: Session) -> impl IntoElement {
    let ui = Ui {
        owner: Owner::current(),
        session: stored(session),
        version: signal(0),
        picker_error: signal(None),
    };
    // A single short-lived task drains the workers. It belongs to the window,
    // so a refresh of its contents cannot strand a pending command.
    let busy = signal(true);
    effect(move || {
        ui.version.get();
        busy.set(ui.session.with(|s| s.pending()));
    });
    effect(move || {
        if busy.get() {
            spawn(async move {
                loop {
                    timer(Duration::from_millis(35)).await;
                    let (changed, pending) = ui.session.with(|s| (s.poll(), s.pending()));
                    if changed {
                        ui.version.update(|v| *v += 1);
                    }
                    if !pending {
                        break;
                    }
                }
            });
        }
    });
    on_key("escape", move |_| ui.send(Command::Cancel));
    let compact = signal(false);
    view()
        .flex_1()
        .bg(BACK)
        .on_layout(move |b: &Bounds<Points>| compact.set(b.size.width.0 < 990.))
        .child(dynamic(move || {
            ui.version.get();
            let screen = ui.session.with(|session| session.screen());
            layout(ui, screen, compact.get())
        }))
}

fn layout(ui: Ui, screen: Screen, compact: bool) -> View {
    let tab = screen.tab;
    let gap = if compact { 16. } else { 26. };
    let side = col()
        .w(px(if compact { 170. } else { 204. }))
        .flex_none()
        .bg(white())
        .border_r_1()
        .border_color(LINE)
        .px(px(if compact { 11. } else { 16. }))
        .py(px(24.))
        .gap(px(6.))
        .child(
            row().pl(px(5.)).mb(px(24.)).child(logo()).child(
                title("DiskDelta")
                    .text_size(px(if compact { 19. } else { 22. }))
                    .font_weight(FontWeight::BOLD),
            ),
        )
        .children(MENU.into_iter().map(move |(id, name)| {
            let selected = tab == id;
            let color = if selected { ACCENT } else { MUTED };
            target()
                .selected(selected)
                .h(px(46.))
                .px(px(12.))
                .flex_row()
                .justify_start()
                .gap(px(12.))
                .bg(if selected { WASH } else { rgb(0xffffff) })
                .hover(|v| v.bg(rgb(0xeef5f6)))
                .test_id(&format!("nav-{id:?}"))
                .on_press(move || ui.send(Command::Navigate(id)))
                .child(symbol(id, color))
                .child(
                    body(name)
                        .text_color(if selected { ACCENT } else { INK })
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        }),
                )
        }))
        .child(spacer())
        .child(divider())
        .child(
            col()
                .p(px(6.))
                .gap(px(10.))
                .child(
                    row()
                        .child(view().size(px(8.)).rounded(px(4.)).bg(if screen.offline {
                            rgb(0x6974b5)
                        } else {
                            ACCENT
                        }))
                        .child(
                            body(if screen.offline {
                                "离线回放"
                            } else {
                                "本机数据"
                            })
                            .font_weight(FontWeight::SEMIBOLD),
                        ),
                )
                .child(
                    muted(screen.dir.display().to_string())
                        .number_of_lines(3)
                        .tooltip(hint(screen.dir.display().to_string())),
                )
                .child(
                    regular("切换目录")
                        .disabled(!screen.can_switch)
                        .on_press(move || ui.pick_directory()),
                ),
        );
    let name = MENU.iter().find(|(t, _)| *t == tab).unwrap().1;
    let header = row()
        .flex_none()
        .h(px(if compact { 68. } else { 82. }))
        .px(px(gap))
        .child(title(name).text_size(px(25.)).font_weight(FontWeight::BOLD))
        .child(spacer())
        .child(ui.action("刷新", Command::Refresh, true))
        .when(tab == Tab::Overview && !screen.offline, |v| {
            v.child(ui.primary("立即检查", Command::Run(Operation::Check), screen.can_check))
        });
    let mut page = col()
        .px(px(gap))
        .pb(px(32.))
        .gap(px(16.))
        .flex_none()
        .child(ui.picker_error.get().map(danger));
    if let Some(note) = screen.feedback {
        let level = note.level;
        page = page.child(
            card()
                .test_id("action-feedback")
                .border_color(if level == Level::Neutral {
                    LINE
                } else {
                    tone(level)
                })
                .when(level >= Level::Warning, |v| v.bg(tint(level)))
                .child(
                    row()
                        .child(title(note.title).text_color(tone(level)).flex_1())
                        .when(!note.running, |v| {
                            v.child(ui.action("收起", Command::Dismiss, true))
                        }),
                )
                .when(!note.lines.is_empty(), |v| {
                    v.child(scroll().max_h(px(182.)).child(col().gap(px(6.)).children(
                        note.lines.into_iter().enumerate().map(|(i, s)| {
                            body(s)
                                .selectable(true)
                                .when(i == 0 && note.highlight_first, |t| t.text_color(DANGER))
                        }),
                    )))
                }),
        );
    }
    if let Some(live) = screen.preview {
        page = page.child(overview::preview(ui, live, screen.can_check));
    }
    if let Some(summary) = screen.summary {
        page = page.child(
            line()
                .when(tab == Tab::Overview && !screen.offline, |v| {
                    v.child(title("已保存的检查"))
                })
                .child(tag(summary.outcome, summary.level).test_id("collection-state"))
                .child(muted(summary.run).tabular_nums())
                .when(summary.gap, |v| v.child(tag("日志有缺口", Level::Warning)))
                .child(spacer())
                .child(muted(summary.queue).when(summary.pending, |t| t.text_color(WARN))),
        );
    }
    page = match screen.content {
        Content::Loading => page.child(muted("正在读取本机记录…")),
        Content::Empty {
            heading,
            message,
            level,
        } => page.child(
            card()
                .p(px(26.))
                .when(level == Level::Error, |v| {
                    v.bg(DANGER_BG).border_color(DANGER)
                })
                .child(title(heading).when(level == Level::Error, |t| t.text_color(DANGER)))
                .child(body(message).selectable(true))
                .child(muted(screen.dir.display().to_string()).selectable(true)),
        ),
        Content::Overview(data) => page.child(overview::saved(ui, *data, compact)),
        Content::Records(data) => page.child(evidence::records(ui, *data)),
        Content::Settings(data) => {
            page.child(settings::settings(ui, data, screen.offline, screen.dir))
        }
    };
    view()
        .flex_row()
        .flex_1()
        .child(side)
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .child(header)
                .child(scroll().key(format!("{tab:?}")).flex_1().child(page)),
        )
        .child(screen.dialog.map(|d| dialog(ui, d)))
}

fn dialog(ui: Ui, dialog: AppDialog) -> impl IntoElement {
    let panel = match dialog {
        AppDialog::Confirm {
            title: label,
            lines,
            removal,
        } => card()
            .w(px(562.))
            .p(px(24.))
            .child(title(label).when(removal, |t| t.text_color(DANGER)))
            .child(
                scroll().max_h(px(300.)).child(
                    col()
                        .gap(px(12.))
                        .children(lines.into_iter().map(|s| body(s).selectable(true))),
                ),
            )
            .child(
                row()
                    .justify_end()
                    .child(ui.action("取消", Command::Cancel, true))
                    .child(if removal {
                        ui.primary("确认卸载", Command::Confirm, true)
                            .bg(DANGER)
                            .hover(|v| v.bg(rgb(0x991b2c)))
                            .active(|v| v.bg(rgb(0x821829)))
                    } else {
                        ui.primary("确认执行", Command::Confirm, true)
                    }),
            ),
        AppDialog::Raw {
            range,
            text,
            previous,
            next,
        } => card()
            .w_full()
            .flex_1()
            .child(
                row()
                    .child(title("原始输出"))
                    .child(muted(range.clone()))
                    .child(spacer())
                    .child(ui.action("上一段", Command::EarlierBytes, previous))
                    .child(ui.action("下一段", Command::LaterBytes, next))
                    .child(ui.action("关闭", Command::Cancel, true)),
            )
            .child(
                scroll().key(range).bg(BACK).flex_1().child(
                    body(text)
                        .selectable(true)
                        .font_family("monospace")
                        .p(px(14.)),
                ),
            ),
    };
    nsh_base::dialog()
        .animation(ModalAnimation::Fade)
        .on_close(move || ui.send(Command::Cancel))
        .child(
            view()
                .flex_1()
                .bg(rgba(0x182b3a77))
                .items_center()
                .justify_center()
                .p(px(42.))
                .child(panel),
        )
}
