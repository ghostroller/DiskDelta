//! One read-only preview at launch, then only on explicit request. This worker
//! never loads an executable path from a database directory opened for browsing.
use super::{data::*, style::*};
use diskdelta::{
    config::Config,
    inventory::{self, Drive, Inventory},
    model::{State, local},
};
use eframe::egui::*;
use std::sync::mpsc;

#[derive(Default)]
pub(crate) struct Panel {
    pending: Option<mpsc::Receiver<(Inventory, bool)>>,
    pub(super) view: Inventory,
    at: Option<i64>,
    expanded: Option<usize>,
}

impl Panel {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn start(&mut self, ctx: &Context, source: &Source) {
        if source.offline || self.busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        *self = Self {
            pending: Some(rx),
            at: Some(chrono::Utc::now().timestamp()),
            ..Default::default()
        };
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let cfg = Config {
                timeout_seconds: 8,
                ..Config::default()
            };
            let view = inventory::probe(&cfg, |view| {
                if !view.drives.is_empty() && tx.send((view.clone(), false)).is_ok() {
                    ctx.request_repaint();
                }
            });
            if tx.send((view, true)).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub fn receive(&mut self) {
        while let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok((view, done)) => {
                    self.view = view;
                    if done {
                        self.pending = None;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.view.notices.push("检测中断，请重新检测".into());
                    self.pending = None;
                }
            }
        }
    }

    pub fn draw(&mut self, ui: &mut Ui, source: &Source, allowed: bool) {
        if source.offline {
            return;
        }
        card(ui, |ui| {
            toolbar(ui, 28., |ui| {
                let n = self.view.drives.len();
                let title = if self.busy() {
                    "正在检测本机磁盘…".into()
                } else {
                    format!("本机磁盘    {n}")
                };
                ui.label(heading(title, 17.));
                if let Some(at) = self.at {
                    ui.label(muted(local(at)));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(allowed && !self.busy(), Link::new("重新检测"))
                        .clicked()
                    {
                        self.start(ui.ctx(), source);
                    }
                });
            });
            for note in &self.view.notices {
                ui.colored_label(WARN, note);
            }
            if !self.busy() && self.view.drives.is_empty() && self.view.notices.is_empty() {
                ui.label("未检测到磁盘，请检查连接或在“计划与诊断”中检查依赖。");
            }
            for (index, drive) in self.view.drives.iter().enumerate() {
                ui.separator();
                let expanded = self.expanded == Some(index);
                if row(ui, drive, self.busy(), expanded) {
                    self.expanded = (!expanded).then_some(index);
                }
            }
        });
    }
}

fn row(ui: &mut Ui, drive: &Drive, pending: bool, expanded: bool) -> bool {
    let disk = &drive.physical;
    let r = drive.reading.as_ref();
    let status = if pending && disk.smart.is_none() {
        "正在读取 SMART…".into()
    } else {
        drive.status()
    };
    let color = if r.is_some_and(|r| !r.warnings.is_empty()) {
        DANGER
    } else if r.is_some_and(|r| r.state == State::Read && r.valid()) {
        ACCENT
    } else {
        INK
    };
    let mut toggle = false;
    let show_details = r.is_some_and(|r| !r.metrics.is_empty() || !r.detail.is_empty())
        || (disk.io.is_some() && r.is_some_and(|r| r.valid()));
    ui.horizontal_wrapped(|ui| {
        ui.label(heading(&disk.name, 15.));
        ui.label(muted(drive.description()));
        if show_details && ui.link(if expanded { "收起" } else { "详情" }).clicked() {
            toggle = true;
        }
    });
    ui.colored_label(color, status);
    if let Some(io) = &disk.io
        && (expanded || r.is_none_or(|r| !r.valid()))
    {
        ui.label(muted(io.summary())).on_hover_text(
            "macOS 当前驱动实例的累计值，重新连接或启动后可能重置。不能代替 SMART 或判定硬盘健康。",
        );
    }
    if let Some(r) = r {
        for warning in &r.warnings {
            ui.colored_label(DANGER, warning);
        }
        if expanded {
            if !r.detail.is_empty() {
                ui.label(&r.detail);
            }
            Grid::new(("preview", &disk.path)).show(ui, |ui| {
                for (key, value) in &r.metrics {
                    ui.label(metric(key)).on_hover_text(key);
                    ui.label(value.value.to_string());
                    ui.label(muted(unit_name(&value.unit)));
                    ui.end_row();
                }
            });
        }
    }
    toggle
}
