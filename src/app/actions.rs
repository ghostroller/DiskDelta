//! Explicit desktop operations run in the paired CLI, including registration.
//! The GUI can exit while a one-shot check continues to its normal commit.
use super::{Source, Tab};
use crate::control::{Outcome, Reply};
use anyhow::{Context as _, Result, ensure};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
};

#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Check,
    Status,
    Install,
    PreviewUninstall,
    Uninstall,
    Doctor,
    Flush,
}

impl Task {
    pub(super) fn tab(self) -> Tab {
        match self {
            Self::Check => Tab::Overview,
            _ => Tab::Settings,
        }
    }

    fn changes_schedule(self) -> bool {
        matches!(self, Self::Install | Self::Uninstall)
    }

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

    pub fn label(self) -> &'static str {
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

pub fn paired_cli() -> Result<PathBuf> {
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
    let reply = Reply::from_result(call(task));
    if task.changes_schedule() {
        return Ok(reply.with_status(call(Task::Status)));
    }
    Ok(reply)
}

fn execute_request(source: &Source, task: Task) -> Result<Reply> {
    ensure!(!source.offline, "回放模式禁止实机操作");
    let path = paired_cli()?;
    #[cfg(windows)]
    if matches!(task, Task::Check | Task::Flush) && protected_write(source) {
        use crate::control::windows::DataWrite;
        return windows::write_data(
            &path,
            &source.dir,
            if task == Task::Check {
                DataWrite::Check
            } else {
                DataWrite::Flush
            },
        );
    }
    #[cfg(windows)]
    if let Some(change) =
        crate::control::windows::ScheduleChange::from_command(Some(task.command()))
    {
        // Only confirm() can start these changes. The same CLI rechecks the
        // result, as the window's limited token may not see SYSTEM tasks.
        if crate::schedule::is_windows_admin()? {
            return invoke(&path, source, task);
        }
        return windows::change_schedule(&path, &source.dir, change);
    }
    perform(source, task, |action| invoke(&path, source, action))
}

#[cfg(windows)]
fn protected_write(source: &Source) -> bool {
    !source.offline
        && crate::protection::is_machine_dir(&source.dir)
        && !crate::schedule::is_windows_admin().unwrap_or(false)
}

pub(super) fn save_frequency(
    source: &Source,
    previous: crate::config::Frequency,
    new: crate::config::Frequency,
) -> Result<()> {
    ensure!(!source.offline, "回放模式禁止保存设置");
    #[cfg(windows)]
    if crate::protection::is_machine_dir(&source.dir) {
        if protected_write(source) {
            let op = crate::control::windows::DataWrite::Frequency { previous, new };
            let reply = windows::write_data(&paired_cli()?, &source.dir, op)?;
            ensure!(reply.outcome == Outcome::Done, "{}", reply.lines.join(" "));
            return Ok(());
        }
        crate::protection::prepare(&source.dir)?;
    }
    new.save(&source.dir, previous)
}

pub struct Feedback {
    pub task: Task,
    pub outcome: Outcome,
    pub title: String,
    pub lines: Vec<String>,
}

impl Feedback {
    fn new(task: Task, reply: Reply) -> Self {
        let mut lines = reply.lines.into_iter();
        // A committed check has a collection summary. Notification failures
        // belong in the details even if they changed the overall outcome.
        let summary = if task == Task::Check && reply.run.is_some() {
            lines.next()
        } else {
            None
        };
        let status = summary.as_deref().unwrap_or(match reply.outcome {
            Outcome::Done => "已完成",
            Outcome::Skipped if task.changes_schedule() => "已取消",
            Outcome::Skipped => "已跳过",
            Outcome::Failed => "执行失败",
            Outcome::Partial => "部分完成",
        });
        let mut lines = lines.collect::<Vec<_>>();
        if reply.outcome == Outcome::Failed {
            if task != Task::Check && !(cfg!(windows) && task.changes_schedule()) {
                lines.push(permission_hint().into());
            } else if task == Task::Check
                && reply.run.is_none()
                && lines.iter().any(|s| {
                    s.contains("无法打开检查锁")
                        || s.contains("无法创建")
                        || s.contains("无法打开数据")
                })
            {
                lines.push("本机检测无需写入。要保存检查记录，请使用有写权限的账户，或切换到可写的本机目录。系统计划仍使用原目录。".into());
            }
        }
        Self {
            task,
            outcome: reply.outcome,
            title: format!("{}    {status}", task.label()),
            lines,
        }
    }
}

struct Running {
    task: Task,
    source: Source,
    rx: mpsc::Receiver<Result<Reply>>,
}

struct Confirmation {
    task: Task,
    source: Source,
    lines: Vec<String>,
}

#[derive(Default)]
pub struct Actions {
    running: Option<Running>,
    feedback: Option<Feedback>,
    confirmation: Option<Confirmation>,
}

impl Actions {
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    pub fn running(&self) -> Option<Task> {
        self.running.as_ref().map(|op| op.task)
    }

    pub fn feedback(&self) -> Option<&Feedback> {
        self.feedback.as_ref()
    }

    pub fn dismiss(&mut self) {
        self.feedback = None;
    }

    pub(super) fn leave(&mut self, tab: Tab) {
        if self.feedback().is_some_and(|f| f.task.tab() == tab) {
            self.dismiss();
        }
    }

    pub fn confirmation(&self) -> Option<Task> {
        self.confirmation.as_ref().map(|c| c.task)
    }

    pub fn confirmation_lines(&self) -> &[String] {
        self.confirmation
            .as_ref()
            .map_or(&[], |c| c.lines.as_slice())
    }

    pub fn cancel(&mut self) {
        self.confirmation = None;
    }

    /// A limited account might not see SYSTEM tasks. On Windows, present the
    /// expected targets and let the authorized CLI perform both checks.
    pub fn request(&mut self, source: &Source, task: Task, wake: Option<i64>) {
        if source.offline || self.busy() || self.confirmation.is_some() {
            return;
        }
        #[cfg(not(windows))]
        if task == Task::Uninstall {
            self.start(source, Task::PreviewUninstall);
            return;
        }
        match task {
            #[cfg(windows)]
            Task::Check | Task::Flush if protected_write(source) => {
                let description = if task == Task::Check {
                    "本次将读取硬盘及系统日志，保存检查记录并按需投递通知。"
                } else {
                    "本次将补发通知并更新投递记录。"
                };
                let mut lines = vec![description.into(),
                    "系统数据目录受保护。确认后 Windows UAC 仅授权配套 CLI 执行本次操作，主窗口保持普通权限。".into(),
                    format!("目录    {}", source.dir.display())];
                if let Ok(path) = paired_cli() {
                    lines.push(format!("程序    {}", path.display()));
                }
                self.confirmation = Some(Confirmation {
                    task,
                    source: source.clone(),
                    lines,
                });
            }
            Task::Install | Task::Uninstall => {
                let mut lines = if task == Task::Install {
                    vec![
                        "将安装或更新系统计划。请确认程序、smartctl 和数据目录仅管理员可修改。"
                            .into(),
                    ]
                } else {
                    vec!["将移除系统检查和通知补发计划。配置、历史和待发通知都会保留。".into(),
                         "授权后会逐项核对下方程序和数据目录。任务不完整、目标不匹配或无法核实时，均会阻止卸载。".into()]
                };
                if task == Task::Install
                    && let Some(minutes) = wake
                {
                    lines.push(format!("按当前配置，系统每 {minutes} 分钟唤起一次 CLI，仅对到期或新发现的盘读取 SMART。"));
                }
                #[cfg(windows)]
                {
                    if task == Task::Install {
                        lines.push(
                            "开机检查、定时检查以及登录和解锁时的通知补发将以 SYSTEM 运行。".into(),
                        );
                    }
                    lines.push("确认后如需授权，Windows UAC 仅为下方 CLI 请求管理员权限，主窗口权限保持不变。".into());
                }
                if let Ok(cli) = paired_cli() {
                    lines.push(format!("程序    {}", cli.display()));
                }
                lines.push(format!("目录    {}", source.dir.display()));
                self.confirmation = Some(Confirmation {
                    task,
                    source: source.clone(),
                    lines,
                });
            }
            _ => self.start(source, task),
        }
    }

    pub fn confirm(&mut self, source: &Source) {
        if let Some(confirmation) = self.confirmation.take()
            && confirmation.source == *source
        {
            self.start(source, confirmation.task);
        }
    }

    fn start(&mut self, source: &Source, task: Task) {
        if source.offline || self.busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.running = Some(Running {
            task,
            source: source.clone(),
            rx,
        });
        self.feedback = None;
        let source = source.clone();
        std::thread::spawn(move || {
            let result = execute_request(&source, task);
            let _ = tx.send(result);
        });
    }

    /// Returns true if stored records or the pending notification count may
    /// have changed. Other commands only update feedback and confirmation.
    pub fn receive(&mut self) -> bool {
        let Some(op) = &self.running else {
            return false;
        };
        let task = op.task;
        let result = match op.rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("命令执行中断")),
        };
        let mut reply =
            result.unwrap_or_else(|e| Reply::new(Outcome::Failed, vec![format!("{e:#}")]));
        if task == Task::PreviewUninstall && reply.outcome == Outcome::Done {
            if reply.lines.len() == 2 && reply.lines.iter().all(|s| !s.trim().is_empty()) {
                reply.lines.insert(
                    0,
                    "将移除已核实的 DiskDelta 系统计划。已有历史、配置和通知记录会保留。".into(),
                );
                self.confirmation = Some(Confirmation {
                    task: Task::Uninstall,
                    source: op.source.clone(),
                    lines: reply.lines,
                });
                self.running = None;
                return false;
            }
            reply = Reply::new(
                Outcome::Failed,
                vec!["无法核实计划的程序和目录，已阻止卸载".into()],
            );
        }
        self.feedback = Some(Feedback::new(task, reply));
        self.running = None;
        matches!(task, Task::Check | Task::Flush)
    }
}

pub fn permission_hint() -> &'static str {
    if cfg!(windows) {
        "更改计划或写入受保护的系统数据时，Windows 按需仅授权配套 CLI。查询结果受当前权限限制。"
    } else if cfg!(target_os = "macos") {
        "系统计划需要管理员权限。可在终端用 sudo 运行配套 CLI 的 schedule 命令，并检查系统通知授权。"
    } else {
        "系统计划需要管理员权限。可在终端用 sudo 运行配套 CLI 的 schedule 命令，并确认 systemd 可用。"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> Source {
        Source {
            dir: "目录 1".into(),
            offline: false,
        }
    }

    fn completed(task: Task, reply: Reply) -> Actions {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(reply)).unwrap();
        Actions {
            running: Some(Running {
                task,
                source: source(),
                rx,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn notices_belong_to_one_tab_and_leave_does_not_cancel_a_worker() {
        for (task, tab) in [
            (Task::Doctor, Tab::Settings),
            (Task::Status, Tab::Settings),
            (Task::Check, Tab::Overview),
        ] {
            let mut actions = completed(task, Reply::new(Outcome::Done, vec!["检测结果".into()]));
            actions.leave(tab);
            assert_eq!(actions.running().unwrap().tab(), tab);
            actions.receive();
            actions.leave(Tab::History);
            assert_eq!(actions.feedback().unwrap().task.tab(), tab);
            actions.leave(tab);
            assert!(actions.feedback().is_none());
        }
    }

    #[test]
    fn check_feedback_shows_collection_and_delivery_separately() {
        let reply = Reply {
            outcome: Outcome::Partial,
            run: Some(12),
            lines: vec!["运行 #12  采集完成".into(), "通知投递失败".into()],
        };
        let mut actions = completed(Task::Check, reply);
        assert!(actions.receive());
        let feedback = actions.feedback().unwrap();
        assert!(feedback.title.contains("运行 #12  采集完成"));
        assert!(!feedback.title.contains("部分完成"));
        assert_eq!(feedback.lines, ["通知投递失败"]);
        actions.dismiss();
        assert!(actions.feedback().is_none());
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
            let mut actions = Actions::default();
            actions.request(&source, task, None);
            assert!(!actions.busy() && actions.confirmation().is_none());
            assert!(perform(&source, task, |_| panic!("attempted real operation")).is_err());
        }
    }

    #[test]
    fn changes_requery_status_even_when_a_job_is_refused() {
        for task in [Task::Install, Task::Uninstall] {
            let reply = perform(&source(), task, |op| {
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
    fn schedule_cancellation_and_failed_recheck_are_distinct() {
        for task in [Task::Install, Task::Uninstall] {
            let cancelled = Feedback::new(task, Reply::new(Outcome::Skipped, vec![]));
            assert!(cancelled.title.contains("已取消"));
            assert!(cancelled.lines.is_empty());
        }
        let status = Reply::new(Outcome::Done, vec!["安装成功".into()])
            .with_status(Err(anyhow::anyhow!("查询超时")));
        assert_eq!(status.outcome, Outcome::Partial);
        assert!(status.lines[1].contains("查询超时"));
    }

    #[test]
    fn only_verified_preview_results_open_the_removal_dialog() {
        for (outcome, lines, expected) in [
            (Outcome::Failed, vec!["拒绝".into()], None),
            (Outcome::Done, vec![], None),
            (Outcome::Done, vec!["/cli".into(), "  ".into()], None),
            (
                Outcome::Done,
                vec!["已注册程序 /cli".into(), "数据目录 /store".into()],
                Some(Task::Uninstall),
            ),
        ] {
            let mut actions = completed(Task::PreviewUninstall, Reply::new(outcome, lines));
            assert!(!actions.receive() && !actions.busy());
            assert_eq!(actions.confirmation(), expected);
            if expected.is_some() {
                assert_eq!(
                    actions.confirmation_lines()[1..],
                    ["已注册程序 /cli", "数据目录 /store"]
                );
            } else {
                assert_eq!(actions.feedback().unwrap().outcome, Outcome::Failed);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn uninstall_confirmation_needs_no_task_visibility_and_rejects_stale_directories() {
        for cancel in [true, false] {
            let mut actions = Actions::default();
            actions.request(&source(), Task::Uninstall, None);
            assert_eq!(actions.confirmation(), Some(Task::Uninstall));
            assert!(!actions.busy());
            let preview = actions.confirmation_lines().join("\n");
            for expected in ["核对", "目录 1", "diskdelta.exe", "Windows UAC", "阻止卸载"] {
                assert!(preview.contains(expected));
            }
            if cancel {
                actions.cancel();
                actions.confirm(&source());
            } else {
                actions.confirm(&Source {
                    dir: "目录 2".into(),
                    offline: false,
                });
            }
            assert!(!actions.busy() && actions.confirmation().is_none());
        }
    }

    #[test]
    fn cancelled_or_stale_confirmation_never_starts_a_command() {
        let mut install = Actions::default();
        install.request(&source(), Task::Install, Some(5));
        assert!(install.confirmation_lines().join("").contains("每 5 分钟"));
        assert_eq!(install.confirmation(), Some(Task::Install));
        let mut remove = completed(
            Task::PreviewUninstall,
            Reply::new(Outcome::Done, vec!["/cli".into(), "/store".into()]),
        );
        remove.receive();
        assert_eq!(remove.confirmation(), Some(Task::Uninstall));
        for mut actions in [install, remove] {
            actions.request(&source(), Task::Doctor, None);
            assert!(!actions.busy());
            actions.cancel();
            actions.confirm(&source());
            assert!(actions.confirmation().is_none() && !actions.busy());
        }
        let mut actions = Actions::default();
        actions.request(&source(), Task::Install, None);
        actions.confirm(&Source {
            dir: "目录 2".into(),
            offline: false,
        });
        assert!(actions.confirmation().is_none() && !actions.busy());
    }

    #[test]
    fn repeated_click_cannot_start_a_second_command() {
        let (sender, rx) = mpsc::channel();
        let mut actions = Actions {
            running: Some(Running {
                task: Task::Check,
                source: source(),
                rx,
            }),
            ..Default::default()
        };
        actions.request(&source(), Task::Doctor, None);
        assert_eq!(actions.running(), Some(Task::Check));
        assert!(!actions.receive());
        drop(sender);
        assert!(actions.receive() && !actions.busy());
        assert_eq!(actions.feedback().unwrap().outcome, Outcome::Failed);
    }
}
