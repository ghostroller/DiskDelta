mod actions;
mod chart;
mod data;
mod evidence;
mod fonts;
mod live;
mod overview;
mod style;
#[cfg(test)]
mod tests;
pub(crate) use data::Source;
use data::*;
use diskdelta::{config::Config, model::local};
use eframe::egui::*;
use std::sync::mpsc;
use style::*;

pub(crate) fn options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([1120., 760.])
            .with_min_inner_size([840., 570.]),
        ..Default::default()
    }
}

pub(crate) struct ReadResult {
    pub(crate) page: Result<Page, String>,
    config: Option<anyhow::Result<Config>>,
}

pub(crate) struct Desktop {
    source: Source,
    filter: Filter,
    pub(crate) loaded: Option<ReadResult>,
    reader: Option<mpsc::Receiver<ReadResult>>,
    reload_pending: bool,
    edit_dir: Option<String>,
    key: String,
    metrics: bool,
    raw_offset: usize,
    tasks: actions::Actions,
    pub(crate) live: live::Panel,
}
const MENU: [(Tab, &str, Icon); 4] = [
    (Tab::Overview, "硬盘总览", Icon::Drive),
    (Tab::History, "快照对比", Icon::Compare),
    (Tab::Events, "系统事件", Icon::Pulse),
    (Tab::Settings, "计划与诊断", Icon::Sliders),
];

impl Desktop {
    pub(crate) fn new(ctx: &Context, source: Source) -> Self {
        setup(ctx);
        let mut app = Self {
            source,
            filter: Default::default(),
            loaded: None,
            reader: None,
            reload_pending: false,
            edit_dir: None,
            key: String::new(),
            metrics: false,
            raw_offset: 0,
            tasks: Default::default(),
            live: Default::default(),
        };
        app.reload(ctx);
        app
    }
    fn reload(&mut self, ctx: &Context) {
        let previous = self
            .loaded
            .take()
            .and_then(|r| r.page.ok())
            .and_then(|page| page.reuse(&self.source, &self.filter));
        // Coalesce clicks and navigation into one read of the latest selection.
        // Never show a reply from an earlier directory or filter.
        self.reload_pending = self.reader.is_some();
        if self.reload_pending {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.reader = Some(rx);
        let (source, filter, ctx) = (self.source.clone(), self.filter.clone(), ctx.clone());
        std::thread::spawn(move || {
            // Settings stay usable even before the first database exists.
            // Read outside the SQLite transaction, on the same bounded worker.
            let page = load(&source, &filter, previous).map_err(|e| format!("{e:#}"));
            let needs_target = filter.tab == Tab::Overview
                && page
                    .as_ref()
                    .is_ok_and(|p| p.home.disks.iter().any(|d| d.disk.watch));
            let config =
                (filter.tab == Tab::Settings || needs_target).then(|| Config::read(&source.dir));
            let result = ReadResult { page, config };
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    fn sidebar(&mut self, ctx: &Context) {
        let compact = ctx.content_rect().width() < 980.;
        SidePanel::left("side")
            .exact_width(if compact { 158. } else { 192. })
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(WHITE)
                    .inner_margin(Margin::symmetric(15, if compact { 18 } else { 29 })),
            )
            .show(ctx, |ui| {
                toolbar(ui, 36., |ui| {
                    ui.add_space(12.);
                    ui.label(heading("DiskDelta", 23.));
                });
                ui.add_space(20.);
                for (tab, name, symbol) in MENU {
                    if nav(ui, name, symbol, self.filter.tab == tab) {
                        let disk = if tab == Tab::History {
                            self.loaded
                                .as_ref()
                                .and_then(|res| res.page.as_ref().ok())
                                .and_then(|p| p.selected)
                        } else {
                            None
                        };
                        self.filter.show(tab, disk);
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if ui
                        .add_enabled(!self.tasks.busy(), Link::new("切换目录"))
                        .clicked()
                    {
                        self.edit_dir = Some(self.source.dir.display().to_string());
                    }
                    ui.add(Label::new(muted(self.source.dir.display().to_string())).truncate())
                        .on_hover_text(self.source.dir.display().to_string());
                    ui.label(heading(
                        if self.source.offline {
                            "离线回放"
                        } else {
                            "本机数据"
                        },
                        14.,
                    ));
                    ui.add_space(4.);
                    ui.separator();
                });
            });
    }
    fn directory(&mut self, ctx: &Context) {
        let Some(input) = &mut self.edit_dir else {
            return;
        };
        let mut accept = false;
        let mut cancel = false;
        Modal::new(Id::new("source")).show(ctx, |ui| {
            ui.set_width(440.);
            ui.label(heading("打开本机数据目录", 18.));
            ui.label(muted(if self.source.offline {
                "仅打开该目录中的 replay.sqlite"
            } else {
                "使用该目录的 diskdelta.sqlite 与 config.toml"
            }));
            ui.add(TextEdit::singleline(input).desired_width(f32::INFINITY));
            ui.horizontal(|ui| {
                accept = ui
                    .add_enabled(!input.trim().is_empty(), Button::new("使用此目录"))
                    .clicked();
                cancel = ui.button("取消").clicked();
            });
        });
        if accept && let Ok(dir) = std::path::absolute(&input) {
            self.source.dir = dir;
            self.tasks = Default::default();
            self.filter = Default::default();
            self.key.clear();
            self.reload(ctx);
        }
        if accept || cancel || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.edit_dir = None;
        }
    }
    fn body(&mut self, ui: &mut Ui) {
        let tab = self.filter.tab;
        let title = MENU.iter().find(|e| e.0 == tab).unwrap().1;
        if !ui.fonts_mut(|fonts| fonts.has_glyph(&FontId::proportional(14.), '盘')) {
            ui.colored_label(WARN, "Chinese font missing. Install Noto Sans CJK (Linux) or Chinese system fonts and restart DiskDelta.");
        }
        toolbar(ui, 36., |ui| {
            ui.label(heading(title, 25.));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.source.offline && tab == Tab::Overview {
                    ui.add_enabled_ui(!self.live.busy(), |ui| self.tasks.check(ui, &self.source));
                }
                if action(ui, "刷新", false).clicked() {
                    if self.filter.pages.is_empty() {
                        self.reload(ui.ctx());
                    } else {
                        // The filter change at the end of this frame schedules a new read.
                        self.filter.pages.clear();
                    }
                }
            });
        });
        self.tasks.feedback(ui);
        let Some(ReadResult { page, config }) = &self.loaded else {
            ui.label(muted("正在读取本机记录…"));
            return;
        };
        if let Ok(page) = page
            && let Some(run) = &page.home.last
        {
            ui.horizontal_wrapped(|ui| {
                let outcome = run
                    .collection(page.home.slots.iter().map(|s| &s.snapshot))
                    .label();
                ui.label(muted(format!(
                    "最近{}检查   {}    运行 #{}    {outcome}",
                    trigger(&run.trigger),
                    local(run.at),
                    run.id
                )));
                if !run.log_gap.is_empty() {
                    ui.colored_label(WARN, "日志有缺口");
                }
                ui.label(muted(format!(
                    "{}通知 {} 条",
                    if self.source.offline {
                        "模拟"
                    } else {
                        "待发"
                    },
                    page.home.pending
                )));
            });
        }
        ui.add_space(10.);
        ScrollArea::vertical()
            .id_salt((tab as u8, self.filter.pages.len()))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if tab == Tab::Overview && !self.source.offline {
                    self.live.draw(ui, &self.source, !self.tasks.busy());
                    if page.as_ref().is_ok_and(|p| p.home.last.is_some()) {
                        ui.label(heading("已保存的检查", 17.));
                    }
                }
                if tab == Tab::Settings {
                    if let Some(config) = config {
                        self.tasks.settings(
                            ui,
                            &self.source,
                            page.as_ref()
                                .map(|p| p.home.pending)
                                .map_err(String::as_str),
                            config,
                        );
                    } else if let Err(message) = page {
                        ui.colored_label(WARN, message);
                    }
                    return;
                }
                match page {
                    Err(message) => welcome(ui, &self.source, Some(message)),
                    Ok(p) if p.home.last.is_none() => welcome(ui, &self.source, None),
                    Ok(p) => match tab {
                        Tab::Overview => overview::draw(
                            ui,
                            p,
                            &mut self.filter,
                            &mut self.key,
                            &mut self.metrics,
                            config
                                .as_ref()
                                .and_then(|c| c.as_ref().ok())
                                .map(|c| c.stable_checks),
                        ),
                        Tab::History => evidence::history(ui, p, &mut self.filter),
                        Tab::Events => evidence::events(ui, p, &mut self.filter),
                        Tab::Settings => unreachable!(),
                    },
                }
            });
    }
}

fn welcome(ui: &mut Ui, source: &Source, message: Option<&str>) {
    let missing = message.is_none_or(|s| s.starts_with("暂无数据"));
    card(ui, |ui| {
        ui.label(heading(
            if missing {
                "暂无检查记录"
            } else {
                "暂时无法读取数据"
            },
            19.,
        ));
        if !missing && let Some(msg) = message {
            ui.colored_label(WARN, msg);
        }
        ui.label(source.dir.display().to_string());
        if source.offline {
            ui.label("当前为只读回放。请切换到含有 replay.sqlite 的目录。");
        } else if missing {
            ui.label("本机检测不会保存记录。点击“立即检查”可为支持 SMART 的硬盘建立比较基线。");
        } else {
            ui.label("请核对目录、读取权限与数据库版本。历史库可用配套 CLI 升级。");
        }
    });
}

impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}
impl Desktop {
    fn draw(&mut self, ctx: &Context) {
        self.live.receive();
        if let Some(rx) = &self.reader {
            match rx.try_recv() {
                Ok(result) => {
                    self.loaded = Some(result);
                    self.reader = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.loaded = Some(ReadResult {
                        page: Err("读取线程中断，请刷新".into()),
                        config: None,
                    });
                    self.reader = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.tasks.receive() || (self.reader.is_none() && self.reload_pending) {
            self.reload(ctx);
        }
        // Pin the browsing range without keeping a read transaction open.
        if self.filter.pages.is_empty()
            && let Some(Ok(p)) = self.loaded.as_ref().map(|r| &r.page)
            && let Some(first) = p.current
        {
            self.filter.pages.push(first);
            self.filter.disk = p.selected;
        }
        let before = self.filter.clone();
        self.sidebar(ctx);
        let margin = if ctx.content_rect().width() < 980. {
            18
        } else {
            29
        };
        CentralPanel::default()
            .frame(Frame::new().fill(CANVAS).inner_margin(margin))
            .show(ctx, |ui| self.body(ui));
        if let Some(Ok(p)) = self.loaded.as_ref().map(|res| &res.page)
            && let Some(content) = &p.evidence
            && evidence::raw(ctx, content, &mut self.raw_offset)
        {
            self.filter.evidence = None;
        }
        self.tasks.confirmation(ctx, &self.source);
        self.directory(ctx);
        if before.evidence != self.filter.evidence {
            self.raw_offset = 0;
        }
        if self.filter != before {
            self.reload(ctx);
        }
    }
}
