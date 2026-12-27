//! The NSH adapter publishes changes to independent page regions. Only
//! navigation, overview updates and layout changes rebuild the page shell.
mod evidence;
mod feedback;
mod loading;
mod overview;
mod picker;
mod plot;
mod refresh;
pub(crate) mod reminders;
mod settings;
mod style;

use diskdelta::app::{
    Command, Content, Dialog as AppDialog, Level, Loading, Notice, Screen, Session, Settings,
    Source, Summary, Tab, Task as Operation, Update, records::Records,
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
use std::{path::PathBuf, process::ExitCode, rc::Rc, time::Duration};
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
    first_frame: Stored<Option<Screen>>,
    route: Signal<(Tab, PathBuf)>,
    loading: Signal<Option<Loading>>,
    busy: Signal<bool>,
    records: Signal<Option<Rc<Records>>>,
    settings: Signal<Option<Rc<Settings>>>,
    summary: Signal<Option<Summary>>,
    empty: Signal<Option<(&'static str, String, Level)>>,
    can_switch: Signal<bool>,
    feedback: Signal<Option<Notice>>,
    dialog: Signal<Option<AppDialog>>,
    picker_error: Signal<Option<String>>,
    plot_width: Signal<f32>,
    displayed: Signal<Option<i64>>,
    detail: Signal<Option<diskdelta::app::overview::DetailNotice>>,
    refresh_pulse: Signal<Option<Tab>>,
}

impl Ui {
    fn send(self, cmd: Command) {
        let local = matches!(
            cmd,
            Command::ShowDisk(Tab::Overview, Some(_)) | Command::Refresh
        );
        self.session.with(|app| app.dispatch(cmd));
        self.sync(!local);
    }

    // Publish the model and its loading state together. A worker completing
    // on an existing records/settings page never remounts that page.
    fn sync(self, full: bool) {
        batch(|| {
            self.session.with(|s| {
                self.busy.set(s.pending());
                self.loading.set(s.loading());
                self.displayed.set(s.displayed_disk());
                self.detail.set(s.detail_notice());
                if !full {
                    return;
                }
                let mut screen = s.screen();
                self.route.set((screen.tab, screen.dir.clone()));
                self.summary.set(screen.summary.take());
                self.can_switch.set(screen.can_switch);
                self.dialog.set(screen.dialog.take());
                self.feedback.set(screen.feedback.take());
                let (records, settings, empty) =
                    match std::mem::replace(&mut screen.content, Content::Loading) {
                        Content::Records(model) => (Some(Rc::from(model)), None, None),
                        Content::Settings(model) => (None, Some(Rc::new(model)), None),
                        Content::Empty {
                            heading,
                            message,
                            level,
                        } => (None, None, Some((heading, message, level))),
                        content => {
                            screen.content = content;
                            (None, None, None)
                        }
                    };
                self.records.set(records);
                self.settings.set(settings);
                self.empty.set(empty);
                if screen.tab == Tab::Overview {
                    // Hand the already formatted plot to the next render once.
                    self.first_frame.with(|slot| *slot = Some(screen));
                    self.version.update(|v| *v += 1);
                } else {
                    self.first_frame.with(|slot| *slot = None);
                }
            })
        });
    }

    fn refresh(self, tab: Tab) {
        // A local read can finish in one frame. Let the icon make a visible
        // half-turn without holding back either the result or the page.
        self.refresh_pulse.set(Some(tab));
        self.owner.run(|| {
            set_timeout(Duration::from_millis(500), move || {
                if self.refresh_pulse.get_untracked() == Some(tab) {
                    self.refresh_pulse.set(None);
                }
            });
        });
        self.send(Command::Refresh);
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
        detail: signal(session.detail_notice()),
        displayed: signal(session.displayed_disk()),
        route: signal((session.tab(), session.source().dir.clone())),
        loading: signal(None),
        busy: signal(false),
        records: signal(None),
        settings: signal(None),
        summary: signal(None),
        empty: signal(None),
        can_switch: signal(true),
        feedback: signal(None),
        dialog: signal(None),
        refresh_pulse: signal(None),
        session: stored(session),
        first_frame: stored(None),
        version: signal(0),
        picker_error: signal(None),
        plot_width: signal(0.),
    };
    // A single short-lived task drains the workers. It belongs to the window,
    // so a refresh of its contents cannot strand a pending command.
    ui.sync(true);
    effect(move || {
        if ui.busy.get() {
            spawn(async move {
                loop {
                    timer(Duration::from_millis(35)).await;
                    let (update, pending) = ui.session.with(|s| (s.poll_update(), s.pending()));
                    if update != Update::None || !pending {
                        ui.sync(update == Update::Page);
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
            ui.route.get();
            let screen = ui
                .first_frame
                .with(Option::take)
                .unwrap_or_else(|| ui.session.with(|s| s.screen()));
            layout(ui, screen, compact.get())
        }))
        .child(dynamic(move || {
            let note = ui.feedback.get()?;
            ui.dialog.with(Option::is_none).then(|| {
                feedback::overlay(note, compact.get(), move || {
                    ui.session.with(|app| app.dispatch(Command::Dismiss));
                    ui.feedback.set(None);
                })
            })
        }))
        // A resize can rebuild the layout, but not the active input fields.
        .child(when(
            move || ui.dialog.with(Option::is_some),
            move || dialog(ui),
        ))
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
                        .disabled(move || !ui.can_switch.get())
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
        .child(dynamic(move || {
            let busy = matches!(ui.loading.get(), Some(Loading::Page | Loading::Refresh))
                || ui.refresh_pulse.get() == Some(tab);
            refresh::refresh(ui, tab, busy)
        }))
        .when(tab == Tab::Overview && !screen.offline, |v| {
            v.child(ui.primary("立即检查", Command::Run(Operation::Check), screen.can_check))
        });
    let mut page = col()
        .px(px(gap))
        .pb(px(32.))
        .gap(px(16.))
        .flex_none()
        .child(ui.picker_error.get().map(danger));
    if let Some(live) = screen.preview {
        page = page.child(overview::preview(ui, live, screen.can_check));
    }
    let offline = screen.offline;
    let dir = screen.dir.clone();
    let summary = move |s: Summary| {
        line()
            .min_h(px(24.))
            .when(tab == Tab::Overview && !offline, |v| {
                v.child(title("已保存的检查"))
            })
            .child(tag(s.outcome, s.level).test_id("collection-state"))
            .child(muted(s.run).tabular_nums())
            .when(s.gap, |v| v.child(tag("日志有缺口", Level::Warning)))
            .child(spacer())
            .child(muted(s.queue).when(s.pending, |t| t.text_color(WARN)))
    };
    let empty = move |heading: &'static str, message: String, level: Level| {
        card()
            .p(px(26.))
            .when(level == Level::Error, |v| v.bg(DANGER_BG))
            .child(title(heading).when(level == Level::Error, |t| t.text_color(DANGER)))
            .child(body(message).selectable(true))
            .child(muted(dir.display().to_string()).selectable(true))
    };
    page = page.child(dynamic(move || ui.summary.get().map(summary)));
    page = match tab {
        Tab::Overview => match screen.content {
            Content::Overview(data) => page.child(overview::saved(ui, *data, compact)),
            _ => match ui.empty.get() {
                Some((heading, message, level)) => page.child(empty(heading, message, level)),
                None => page.child(loading::placeholder(120.)),
            },
        },
        Tab::Settings => page.child(settings::settings(ui, offline, screen.dir)),
        Tab::History | Tab::Events => page.child(dynamic(move || match ui.empty.get() {
            Some((heading, message, level)) => empty(heading, message, level),
            None => evidence::records(ui, tab),
        })),
    };
    view().flex_row().flex_1().child(side).child(
        view()
            .flex_1()
            .min_w(px(0.))
            .child(header)
            .child(scroll().key(format!("{tab:?}")).flex_1().child(page)),
    )
}

fn dialog_panel(ui: Ui, dialog: AppDialog) -> View {
    match dialog {
        AppDialog::Frequency(form) => settings::editor(ui, form),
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
        AppDialog::Reading => card()
            .test_id("raw-loading")
            .w_full()
            .flex_1()
            .child(
                row()
                    .child(title("原始输出"))
                    .child(spacer())
                    .child(ui.action("关闭", Command::Cancel, true)),
            )
            .child(
                view()
                    .flex_1()
                    .bg(BACK)
                    .child(loading::loading_mask("raw-progress", "正在读取原始输出…")),
            ),
        AppDialog::Raw {
            range,
            text,
            previous,
            next,
        } => card()
            .test_id("raw-result")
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
    }
}

fn dialog(ui: Ui) -> impl IntoElement {
    nsh_base::dialog()
        .animation(ModalAnimation::Fade)
        .on_close(move || ui.send(Command::Cancel))
        .child(
            view()
                .test_id("dialog-host")
                .flex_1()
                .bg(rgba(0x182b3a77))
                .items_center()
                .justify_center()
                .p(px(42.))
                .child(dynamic(move || {
                    ui.dialog.get().map(|d| dialog_panel(ui, d))
                })),
        )
}
