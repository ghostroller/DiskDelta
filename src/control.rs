//! Versioned desktop/CLI protocol. A process exit alone never confirms a check.
use crate::{
    alerts,
    model::{State, local},
    query::{self, Collection},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub mod windows;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Copy, Clone)]
pub enum Outcome {
    Done,
    Partial,
    Skipped,
    Failed,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Reply {
    pub outcome: Outcome,
    pub run: Option<i64>,
    pub lines: Vec<String>,
}

impl Reply {
    pub fn from_result(result: Result<Self>) -> Self {
        result.unwrap_or_else(|e| Self::new(Outcome::Failed, vec![format!("{e:#}")]))
    }

    /// Recheck with the same privileges as the change. A successful status
    /// query must never turn a failed registration into a success.
    pub fn with_status(mut self, status: Result<Self>) -> Self {
        match status {
            Ok(status) => {
                if status.outcome != Outcome::Done && self.outcome == Outcome::Done {
                    self.outcome = Outcome::Partial;
                }
                self.lines.extend(status.lines);
            }
            Err(e) => {
                if self.outcome == Outcome::Done {
                    self.outcome = Outcome::Partial;
                }
                self.lines.push(format!("无法复核计划状态。{e:#}"));
            }
        }
        self
    }

    pub fn new(outcome: Outcome, lines: Vec<String>) -> Self {
        Self {
            outcome,
            run: None,
            lines,
        }
    }
}

/// Caller holds the normal CLI check lock from before this call until return.
/// A failed scan can commit a diagnostic run. A pre-commit failure cannot.
pub fn check(
    db: &mut Connection,
    collect: impl FnOnce(&mut Connection) -> Result<()>,
    send: impl Fn(&str) -> Result<()>,
) -> Result<Reply> {
    check_with_delivery(db, collect, |db| alerts::flush(db, send))
}

pub fn check_with_delivery(
    db: &mut Connection,
    collect: impl FnOnce(&mut Connection) -> Result<()>,
    flush: impl FnOnce(&Connection) -> Result<()>,
) -> Result<Reply> {
    let previous: i64 = db.query_row("SELECT coalesce(max(id),0) FROM runs", [], |r| r.get(0))?;
    let result = collect(db);
    let delivery = deliver(db, flush, "投递通知").unwrap_or_else(|e| {
        Reply::new(
            Outcome::Failed,
            vec![format!("无法核实通知投递状态。{e:#}")],
        )
    });
    let Some(run) = query::manual_after(db, previous)? else {
        result?;
        anyhow::bail!("本次检查未生成新的运行记录，无法确认完成。请检查数据目录和写入权限");
    };
    let snapshots = query::run_snapshots(db, run.id)?;
    let collection = run.collection(&snapshots);
    let query::Run {
        id,
        at,
        problem,
        log_gap: gap,
        ..
    } = run;
    let mut lines = vec![format!("运行 #{id}  {}  {}", local(at), collection.label())];
    lines.extend(delivery.lines);
    if !problem.is_empty() {
        lines.push(format!("{problem}。请检查 smartctl、访问权限及设备连接"));
    }
    if !gap.is_empty() {
        lines.push(format!("{gap}。请检查系统日志访问权限和保留范围"));
    }
    for snapshot in snapshots {
        let reading = snapshot.reading;
        let state = reading.state;
        let disk = snapshot
            .disk
            .map_or_else(|| "待确认".into(), |n| format!("盘 {n}"));
        let advice = match state {
            State::Read if snapshot.disk.is_none() => "请核对型号、序列号和容量",
            State::Read => "",
            State::Standby => "已跳过休眠盘，唤醒后可重新检查",
            State::Denied => "请核对当前账户的设备读取权限",
            State::Unsupported => "请核对设备或 USB 桥接芯片的 SMART 支持",
            State::Missing => "请核对设备连接及路径",
            State::Timeout => "请检查线缆、控制器和查询超时配置",
            State::Partial | State::Failed => "请查看原始输出，核对 smartctl 和设备访问权限",
        };
        let mut description = format!(
            "{disk}  {}  {}  快照 #{}  {}  {}  {}  {advice}",
            reading.identity.label(),
            snapshot.path,
            snapshot.id,
            state.label(),
            reading.detail,
            snapshot.reason
        );
        if !snapshot.valid
            && let Some(disk) = snapshot.disk
        {
            let last: Option<(i64, i64)> = db
                .query_row(
                    "SELECT id,at FROM snapshots
                     WHERE disk=? AND valid AND id<? ORDER BY id DESC LIMIT 1",
                    (disk, snapshot.id),
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((previous, at)) = last {
                description.push_str(&format!("  上次有效读数 #{previous}  {}", local(at)));
            }
        }
        lines.push(description.trim_end().to_string());
    }
    let outcome = if let Err(error) = result {
        if problem != format!("{error:#}") {
            lines.push(format!("检查失败。{error:#}"));
        }
        Outcome::Failed
    } else if collection == Collection::Failed {
        lines.push("本次没有取得有效的 SMART 数据。".into());
        Outcome::Failed
    } else if collection != Collection::Complete
        || !gap.is_empty()
        || delivery.outcome != Outcome::Done
    {
        Outcome::Partial
    } else {
        Outcome::Done
    };
    Ok(Reply {
        outcome,
        run: Some(id),
        lines,
    })
}

pub fn flush(db: &Connection, send: impl Fn(&str) -> Result<()>) -> Result<Reply> {
    flush_with_delivery(db, |db| alerts::flush(db, send))
}

pub fn flush_with_delivery(
    db: &Connection,
    flush: impl FnOnce(&Connection) -> Result<()>,
) -> Result<Reply> {
    deliver(db, flush, "补发")
}

fn deliver(
    db: &Connection,
    flush: impl FnOnce(&Connection) -> Result<()>,
    action: &str,
) -> Result<Reply> {
    let pending = || {
        db.query_row(
            "SELECT count(*) FROM notifications WHERE delivered_at IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        )
    };
    let before = pending()?;
    let result = flush(db);
    let after = pending()?;
    let sent = before - after;
    let mut lines = vec![format!("本次{action} {sent} 条，待投递 {after} 条")];
    let outcome = if let Err(error) = result {
        #[cfg(windows)]
        lines.push(format!("提醒窗口尚未确认投递，通知已保留。{error:#}"));
        #[cfg(not(windows))]
        lines.push(format!(
            "通知投递失败，请登录本机桌面并检查通知权限。{error:#}"
        ));
        if sent == 0 {
            Outcome::Failed
        } else {
            Outcome::Partial
        }
    } else if after > 0 {
        Outcome::Partial
    } else {
        Outcome::Done
    };
    Ok(Reply::new(outcome, lines))
}
