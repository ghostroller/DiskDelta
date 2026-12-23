//! Explicit desktop operations run in the paired CLI, including registration.
//! The GUI can exit while a one-shot check continues to its normal commit.
use super::{data::Source, style::*};
use anyhow::{Context as _, Result, ensure};
use diskdelta::{
    config::Config,
    control::{Outcome, Reply},
};
use eframe::egui::*;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Task {
    Check,
    Status,
    Install,
    PreviewUninstall,
    Uninstall,
    Doctor,
    Flush,
}
impl Task {
    fn command(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Status => "status",
            Self::Install => "install",
            Self::PreviewUninstall => "preview-uninstall",
            Self::Uninstall => "uninstall-verified",
            Self::Doctor => "doctor",
            Self::Flush => "flush",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Check => "立即检查",
            Self::Status => "查询计划",
            Self::Install => "安装计划",
            Self::PreviewUninstall => "核对卸载目标",
            Self::Uninstall => "卸载计划",
            Self::Doctor => "检查依赖",
            Self::Flush => "补发通知",
        }
    }
}

fn paired_cli() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(if cfg!(windows) {
        "diskdelta.exe"
    } else {
        "diskdelta"
    }))
}

fn invoke(path: &Path, source: &Source, action: Task) -> Result<Reply> {
    ensure!(!source.offline, "回放模式禁止实机操作");
    ensure!(
        path.is_file(),
        "未找到 {}。请将同版本 CLI 和 GUI 放在同一目录。",
        path.display()
    );
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .arg("--data-dir")
        .arg(&source.dir)
        .args(["desktop", env!("CARGO_PKG_VERSION"), action.command()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("配套 CLI 启动失败，请核对执行权限")?;
    ensure!(
        output.status.success(),
        "CLI 异常退出，请核对程序版本和权限"
    );
    let reply: Reply =
        serde_json::from_slice(&output.stdout).context("CLI 返回内容不兼容，请使用同版本程序")?;
    if action == Task::Check && matches!(reply.outcome, Outcome::Done | Outcome::Partial) {
        ensure!(reply.run.is_some(), "未返回本次检查的运行编号");
    }
    Ok(reply)
}
fn perform(source: &Source, task: Task, call: impl Fn(Task) -> Result<Reply>) -> Result<Reply> {
    ensure!(!source.offline, "回放模式禁止实机操作");
    let mut reply =
        call(task).unwrap_or_else(|e| Reply::new(Outcome::Failed, vec![format!("{e:#}")]));
    if matches!(task, Task::Install | Task::Uninstall) {
        match call(Task::Status) {
            Ok(status) => {
                if status.outcome != Outcome::Done && reply.outcome == Outcome::Done {
                    reply.outcome = Outcome::Partial;
                }
                reply.lines.extend(status.lines);
            }
            Err(e) => {
                if reply.outcome == Outcome::Done {
                    reply.outcome = Outcome::Partial;
                }
                reply.lines.push(format!("无法复核计划状态。{e:#}"));
            }
        }
    }
    Ok(reply)
}

#[derive(Default)]
pub struct Actions {
    busy: Option<(Task, mpsc::Receiver<Result<Reply>>)>,
    result: Option<(Task, Reply)>,
    confirm: Option<Task>,
}
impl Actions {
    pub fn busy(&self) -> bool {
        self.busy.is_some()
    }
    fn start(&mut self, ctx: &Context, source: &Source, task: Task) {
        if source.offline || self.busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let source = source.clone();
        self.busy = Some((task, rx));
        self.result = None;
        std::thread::spawn(move || {
            let result = perform(&source, task, |action| {
                invoke(&paired_cli()?, &source, action)
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
    pub fn check(&mut self, ui: &mut Ui, source: &Source) {
        ui.add_enabled_ui(!self.busy(), |ui| {
            if action(ui, "立即检查", true).clicked() {
                self.start(ui.ctx(), source, Task::Check);
            }
        });
    }
    pub fn receive(&mut self) -> bool {
        let Some((task, rx)) = &self.busy else {
            return false;
        };
        let task = *task;
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("命令执行中断")),
        };
        let mut reply =
            result.unwrap_or_else(|e| Reply::new(Outcome::Failed, vec![format!("{e:#}")]));
        if task == Task::PreviewUninstall && reply.outcome == Outcome::Done {
            if reply.lines.len() == 2 && reply.lines.iter().all(|s| !s.trim().is_empty()) {
                self.confirm = Some(Task::Uninstall);
            } else {
                reply = Reply::new(
                    Outcome::Failed,
                    vec!["无法核实计划的程序和目录，已阻止卸载".into()],
                );
            }
        }
        self.result = Some((task, reply));
        self.busy = None;
        matches!(task, Task::Check | Task::Flush)
    }
    pub fn feedback(&mut self, ui: &mut Ui) {
        if let Some((task, _)) = &self.busy {
            ui.colored_label(ACCENT, format!("正在执行{}，请稍候…", task.label()));
        }
        let Some((task, reply)) = &self.result else {
            return;
        };
        let (text, color) = match reply.outcome {
            Outcome::Done => ("已完成", ACCENT),
            Outcome::Skipped => ("已跳过", WARN),
            Outcome::Failed => ("执行失败", DANGER),
            Outcome::Partial => ("部分完成", WARN),
        };
        // A committed check has a collection summary followed by per-drive
        // details and delivery status. The wire outcome covers all three.
        let mut lines = reply.lines.iter();
        let text = if *task == Task::Check && reply.run.is_some() {
            lines.next().map_or(text, String::as_str)
        } else {
            text
        };
        let mut dismiss = false;
        Frame::new()
            .fill(WHITE)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(14)
            .corner_radius(10)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.colored_label(color, format!("{}    {text}", task.label()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        dismiss = ui.link("收起").clicked();
                    });
                });
                ScrollArea::vertical()
                    .id_salt("results")
                    .max_height(138.)
                    .show(ui, |ui| {
                        for line in lines {
                            ui.label(line);
                        }
                        if reply.outcome == Outcome::Failed && *task != Task::Check {
                            ui.label(muted(permission_hint()));
                        }
                        if *task == Task::Check && reply.outcome == Outcome::Failed
                            && reply.run.is_none() && reply.lines.iter().any(|s|
                                s.contains("无法打开检查锁") || s.contains("无法创建") || s.contains("无法打开数据"))
                        {
                            ui.label(muted("本机检测无需写入。要保存检查记录，请使用有写权限的账户，或在左下角切换到可写的本机目录。系统计划仍使用原目录。"));
                        }
                    });
            });
        if dismiss {
            self.result = None;
        }
    }
    pub fn settings(
        &mut self,
        ui: &mut Ui,
        source: &Source,
        pending: Result<i64, &str>,
        config: &Result<Config>,
    ) {
        if let Err(message) = pending {
            ui.colored_label(WARN, format!("通知待发数量未知。{message}"));
            if source.offline {
                ui.label(muted("请核对 replay.sqlite 的目录与读取权限。"));
            } else if message.starts_with("暂无数据") {
                ui.label(muted(
                    "请切换到已有数据的目录，或在硬盘总览中执行首次检查。",
                ));
            } else {
                ui.label(muted("请核对所选目录和数据库读取权限，解决后刷新。"));
            }
        }
        card(ui, |ui| {
            ui.label(heading("系统计划", 18.));
            ui.label(muted("定时检查由操作系统运行，关闭窗口后仍然生效。"));
            Grid::new("locations")
                .num_columns(2)
                .min_col_width(60.)
                .max_col_width((ui.available_width() - 90.).max(100.))
                .spacing([20., 6.])
                .show(ui, |ui| {
                    ui.label(muted("数据目录"));
                    ui.label(source.dir.display().to_string());
                    ui.end_row();
                    if let Ok(exe) = paired_cli() {
                        ui.label(muted("配套 CLI"));
                        ui.label(exe.display().to_string());
                        ui.end_row();
                    }
                });
            if source.offline {
                ui.label(muted(
                    "离线回放只供查看。已停用实际检查、任务管理和通知操作。",
                ));
            } else {
                ui.add_enabled_ui(!self.busy(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if action(ui, "查询计划", false).clicked() {
                            self.start(ui.ctx(), source, Task::Status);
                        }
                        if action(ui, Task::Install.label(), false).clicked() {
                            self.confirm = Some(Task::Install);
                        }
                        if action(ui, Task::Uninstall.label(), false).clicked() {
                            self.start(ui.ctx(), source, Task::PreviewUninstall);
                        }
                    });
                });
                ui.label(muted(permission_hint()));
            }
        });
        ui.add_space(5.);
        card(ui, |ui| {
            ui.label(heading("检查设置", 18.));
            ui.label(muted(
                "配置来自所选目录的 config.toml。未配置的项目使用默认值。",
            ));
            match config {
                Ok(cfg) => {
                    Grid::new("config")
                        .num_columns(2)
                        .min_col_width(60.)
                        .max_col_width((ui.available_width() - 90.).max(100.))
                        .spacing([20., 12.])
                        .show(ui, |ui| {
                            for (label, value) in [
                                ("常规检查", format!("每 {} 分钟", cfg.normal_minutes)),
                                (
                                    "观察期",
                                    format!(
                                        "每 {} 分钟，连续 {} 次稳定后恢复",
                                        cfg.watch_minutes, cfg.stable_checks
                                    ),
                                ),
                                ("失败重试", format!("{} 分钟后", cfg.retry_minutes)),
                                ("重复提醒", format!("间隔 {} 小时", cfg.remind_hours)),
                                (
                                    "smartctl",
                                    format!(
                                        "{}    超时 {} 秒",
                                        cfg.smartctl.display(),
                                        cfg.timeout_seconds
                                    ),
                                ),
                            ] {
                                ui.label(muted(label));
                                ui.label(value);
                                ui.end_row();
                            }
                        });
                }
                Err(e) => {
                    ui.colored_label(WARN, format!("{e:#}"));
                }
            }
        });
        if !source.offline {
            ui.add_space(5.);
            card(ui, |ui| {
                ui.label(heading("依赖与通知", 18.));
                if let Ok(n) = pending {
                    ui.label(format!("待投递通知 {n} 条"));
                }
                ui.add_enabled_ui(!self.busy(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if action(ui, Task::Doctor.label(), false).clicked() {
                            self.start(ui.ctx(), source, Task::Doctor);
                        }
                        ui.add_enabled_ui(pending.is_ok_and(|n| n > 0), |ui| {
                            if action(ui, Task::Flush.label(), false).clicked() {
                                self.start(ui.ctx(), source, Task::Flush);
                            }
                        });
                    });
                });
            });
        }
    }
    pub fn confirmation(&mut self, ctx: &Context, source: &Source) {
        let Some(task) = self.confirm else { return };
        let mut go = false;
        let modal = Modal::new(Id::new("confirm")).show(ctx, |ui| {
            ui.set_width(460.);
            ui.label(heading(task.label(), 19.));
            ui.label(if task == Task::Install {
                "将安装或更新系统级开机和定时任务。请确认程序与配置位于管理员控制的目录。"
            } else {
                "将移除已核实的 DiskDelta 系统计划。已有历史、配置和通知记录会保留。"
            });
            let mut verified = task == Task::Install;
            if task == Task::Uninstall {
                if let Some((Task::PreviewUninstall, reply)) = &self.result {
                    verified = reply.outcome == Outcome::Done;
                    for line in &reply.lines {
                        ui.label(line);
                    }
                }
            } else {
                if let Ok(cli) = paired_cli() {
                    ui.label(format!("程序    {}", cli.display()));
                }
                ui.label(format!("目录    {}", source.dir.display()));
            }
            ui.label(muted(permission_hint()));
            ui.horizontal(|ui| {
                if action(ui, "取消", false).clicked() {
                    self.confirm = None;
                }
                ui.add_enabled_ui(verified, |ui| go = action(ui, "确认执行", true).clicked());
            });
        });
        if modal.should_close() {
            self.confirm = None;
        }
        if go && self.confirm.take().is_some() {
            self.start(ctx, source, task);
        }
    }
}
fn permission_hint() -> &'static str {
    if cfg!(windows) {
        "系统计划需要管理员权限。可在管理员 PowerShell 中运行同目录的 diskdelta.exe schedule 命令。"
    } else if cfg!(target_os = "macos") {
        "系统计划需要管理员权限。可在终端用 sudo 运行配套 CLI 的 schedule 命令，并检查系统通知授权。"
    } else {
        "系统计划需要管理员权限。可在终端用 sudo 运行配套 CLI 的 schedule 命令，并确认 systemd 可用。"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn check_feedback_shows_collection_and_delivery_separately() {
        let ctx = Context::default();
        setup(&ctx);
        let reply = Reply {
            outcome: Outcome::Partial,
            run: Some(12),
            lines: vec!["运行 #12  采集完成".into(), "通知投递失败".into()],
        };
        let mut actions = Actions {
            result: Some((Task::Check, reply)),
            ..Default::default()
        };
        let out = ctx.run(Default::default(), |ctx| {
            CentralPanel::default().show(ctx, |ui| actions.feedback(ui));
        });
        let text: String = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        assert!(
            text.contains("运行 #12  采集完成") && text.contains("通知投递失败"),
            "{text}"
        );
        assert!(!text.contains("部分完成"));
    }

    #[test]
    fn dry_run_operations_cannot_launch_a_child() {
        let source = Source {
            dir: PathBuf::new(),
            offline: true,
        };
        for task in [
            Task::Check,
            Task::Doctor,
            Task::Status,
            Task::Install,
            Task::PreviewUninstall,
            Task::Uninstall,
            Task::Flush,
        ] {
            assert!(perform(&source, task, |_| panic!("attempted real operation")).is_err());
        }
    }
    #[test]
    fn changes_requery_status_even_when_a_job_is_refused() {
        let source = Source {
            dir: "目录 1".into(),
            offline: false,
        };
        for task in [Task::Install, Task::Uninstall] {
            let reply = perform(&source, task, |op| {
                Ok(Reply::new(
                    if op == Task::Status {
                        Outcome::Done
                    } else {
                        Outcome::Failed
                    },
                    vec![op.command().to_string()],
                ))
            })
            .unwrap();
            assert_eq!(reply.outcome, Outcome::Failed);
            assert_eq!(reply.lines, [task.command(), "status"]);
        }
    }
    #[test]
    fn escape_cancels_both_schedule_changes_without_a_command() {
        let ctx = Context::default();
        setup(&ctx);
        let source = Source {
            dir: "目录 1".into(),
            offline: false,
        };
        for task in [Task::Install, Task::Uninstall] {
            let mut actions = Actions {
                confirm: Some(task),
                ..Default::default()
            };
            let _ = ctx.run(Default::default(), |ctx| actions.confirmation(ctx, &source));
            assert_eq!(actions.confirm, Some(task));
            let input = RawInput {
                events: vec![Event::Key {
                    key: Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| actions.confirmation(ctx, &source));
            assert!(actions.confirm.is_none() && !actions.busy() && actions.result.is_none());
        }
    }
    #[test]
    fn only_verified_registration_opens_the_removal_dialog() {
        for (outcome, lines, expected) in [
            (Outcome::Failed, vec!["拒绝".into()], None),
            (Outcome::Done, vec![], None),
            (
                Outcome::Done,
                vec!["已注册程序 /cli".into(), "数据目录 /store".into()],
                Some(Task::Uninstall),
            ),
        ] {
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(Reply::new(outcome, lines))).unwrap();
            let mut actions = Actions {
                busy: Some((Task::PreviewUninstall, rx)),
                ..Default::default()
            };
            assert!(!actions.receive());
            assert_eq!(actions.confirm, expected);
            assert!(!actions.busy());
        }
    }
    #[test]
    fn repeated_click_cannot_start_a_second_command() {
        let (_sender, rx) = mpsc::channel();
        let mut actions = Actions {
            busy: Some((Task::Check, rx)),
            ..Default::default()
        };
        actions.start(
            &Context::default(),
            &Source {
                dir: PathBuf::new(),
                offline: false,
            },
            Task::Doctor,
        );
        assert_eq!(actions.busy.unwrap().0, Task::Check);
    }
}
