//! Presentation data. No database handles, worker channels or toolkit objects
//! cross this boundary. Raw output is the only potentially large text and is
//! sliced before it leaves the session.
use super::{Level, Session, Tab, Task, actions, data::trigger, overview, records, trend::Trend};
use crate::{control::Outcome, model::local, query::Collection};
use std::path::PathBuf;

impl From<Collection> for Level {
    fn from(collection: Collection) -> Self {
        match collection {
            Collection::Complete => Self::Good,
            Collection::Partial => Self::Warning,
            Collection::Failed => Self::Error,
            Collection::Standby | Collection::SomeStandby | Collection::LogsOnly => Self::Neutral,
        }
    }
}

impl From<Outcome> for Level {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Done => Self::Good,
            Outcome::Partial => Self::Warning,
            Outcome::Failed => Self::Error,
            Outcome::Skipped => Self::Neutral,
        }
    }
}

pub struct Screen {
    pub tab: Tab,
    pub dir: PathBuf,
    pub offline: bool,
    pub can_switch: bool,
    pub can_check: bool,
    pub preview: Option<overview::Live>,
    pub summary: Option<Summary>,
    pub content: Content,
    pub feedback: Option<Notice>,
    pub dialog: Option<Dialog>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub run: String,
    pub outcome: &'static str,
    pub level: Level,
    pub gap: bool,
    pub queue: String,
    pub pending: bool,
}

pub enum Content {
    Loading,
    Empty {
        heading: &'static str,
        message: String,
        level: Level,
    },
    Overview(Box<Overview>),
    Records(Box<records::Records>),
    Settings(Settings),
}

pub struct Overview {
    pub saved: overview::Saved,
    pub metrics: bool,
    pub trend: Option<Trend>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub protection: Option<Result<(), String>>,
    pub cli: Option<String>,
    pub values: Result<Vec<(&'static str, String)>, String>,
    pub collector: Option<(String, String)>,
    pub permission: &'static str,
    pub available: bool,
    pub queue: Result<i64, String>,
    pub queue_level: Level,
    pub can_flush: bool,
    pub wake_minutes: Option<i64>,
    pub saved: Option<(Level, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub lines: Vec<String>,
    pub level: Level,
    pub highlight_first: bool,
    pub running: bool,
}

#[derive(Clone, PartialEq)]
pub enum Dialog {
    Reading,
    Frequency(super::FrequencyForm),
    Confirm {
        title: &'static str,
        lines: Vec<String>,
        removal: bool,
    },
    Raw {
        range: String,
        text: String,
        previous: bool,
        next: bool,
    },
}

pub(super) const RAW_BYTES: usize = 8192;

fn boundary(s: &str, byte: usize) -> usize {
    let mut i = byte.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

impl Session {
    pub fn screen(&self) -> Screen {
        let offline = self.source.offline;
        let tab = self.filter.tab;
        let preview = (!offline && tab == Tab::Overview)
            .then(|| overview::preview(&self.live, self.expanded));
        let summary = self.page().and_then(|page| {
            let home = &page.home;
            let run = home.last.as_ref()?;
            let collection = run.collection(home.slots.iter().map(|s| &s.snapshot));
            Some(Summary {
                run: format!(
                    "{}检查    {}    运行 #{}",
                    trigger(&run.trigger),
                    local(run.at),
                    run.id
                ),
                outcome: collection.label(),
                level: collection.into(),
                gap: !run.log_gap.is_empty(),
                pending: !offline && home.pending > 0,
                queue: format!(
                    "{}通知 {} 条",
                    if offline { "模拟" } else { "待发" },
                    home.pending
                ),
            })
        });
        let feedback = self
            .tasks
            .running()
            .filter(|task| task.tab() == tab)
            .map(|task| Notice {
                title: format!("正在执行{}…", task.label()),
                lines: Vec::new(),
                level: Level::Neutral,
                highlight_first: false,
                running: true,
            })
            .or_else(|| {
                self.tasks
                    .feedback()
                    .filter(|result| result.task.tab() == tab)
                    .map(|result| Notice {
                        title: result.title.clone(),
                        lines: result.lines.clone(),
                        level: result.outcome.into(),
                        // A failed change may be followed by successful status
                        // lines. Only the first diagnostic describes the failure.
                        highlight_first: result.outcome == Outcome::Failed
                            && matches!(
                                result.task,
                                Task::Install
                                    | Task::Uninstall
                                    | Task::PreviewUninstall
                                    | Task::Status
                                    | Task::Doctor
                            ),
                        running: false,
                    })
            })
            .or_else(|| {
                self.read_error.as_ref().map(|e| Notice {
                    title: "读取失败，仍显示上次结果".into(),
                    lines: vec![e.clone()],
                    level: Level::Error,
                    running: false,
                    highlight_first: true,
                })
            });
        Screen {
            tab,
            dir: self.source.dir.clone(),
            offline,
            can_switch: !self.tasks.busy()
                && self.tasks.confirmation().is_none()
                && self.frequency.form.is_none(),
            can_check: self.allowed(Task::Check),
            preview,
            summary,
            content: self.content(),
            feedback,
            dialog: self.dialog(),
        }
    }

    fn dialog(&self) -> Option<Dialog> {
        if let Some(form) = &self.frequency.form {
            return Some(Dialog::Frequency(form.clone()));
        }
        if let Some(task) = self.tasks.confirmation() {
            let mut lines = self.tasks.confirmation_lines().to_vec();
            if !cfg!(windows) {
                lines.push(actions::permission_hint().into());
            }
            return Some(Dialog::Confirm {
                title: task.label(),
                lines,
                removal: task == Task::Uninstall,
            });
        }
        let raw = match self.raw.as_ref()? {
            super::Raw::Reading(_) => return Some(Dialog::Reading),
            super::Raw::Ready(raw) => raw,
        };
        let start = boundary(raw, self.raw_offset);
        let end = boundary(raw, self.raw_offset + RAW_BYTES);
        Some(Dialog::Raw {
            range: format!("字节 {start} – {end} / {}", raw.len()),
            text: raw[start..end].to_owned(),
            previous: start > 0,
            next: end < raw.len(),
        })
    }

    fn content(&self) -> Content {
        let Some(read) = &self.loaded else {
            return Content::Loading;
        };
        let tab = self.filter.tab;
        if tab == Tab::Settings {
            let values = match &read.config {
                Some(Ok(cfg)) => Ok(vec![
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
                ]),
                Some(Err(e)) => Err(format!("{e:#}")),
                None => Err("未能读取配置，请刷新".into()),
            };
            return Content::Settings(Settings {
                protection: read.protection.clone(),
                wake_minutes: read
                    .config
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map(|cfg| crate::config::Frequency::from(cfg).wake_minutes()),
                saved: if self.loading() == Some(super::Loading::Config) {
                    None
                } else {
                    self.frequency.saved.clone()
                },
                cli: actions::paired_cli().ok().map(|p| p.display().to_string()),
                values,
                collector: read
                    .config
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map(|cfg| {
                        (
                            cfg.smartctl.display().to_string(),
                            format!("{} 秒", cfg.timeout_seconds),
                        )
                    }),
                permission: actions::permission_hint(),
                available: self.allowed(Task::Status),
                can_flush: self.allowed(Task::Flush),
                queue_level: match &read.page {
                    Err(e) if e.starts_with("暂无数据") => Level::Neutral,
                    Err(_) => Level::Error,
                    Ok(page) if !self.source.offline && page.home.pending > 0 => Level::Warning,
                    Ok(_) => Level::Neutral,
                },
                queue: read
                    .page
                    .as_ref()
                    .map(|p| p.home.pending)
                    .map_err(|e| format!("通知待发数量未知。{e}")),
            });
        }
        let page =
            match &read.page {
                Ok(page) if page.home.last.is_some() => page,
                Err(e) if !e.starts_with("暂无数据") => {
                    return Content::Empty {
                        heading: "暂时无法读取数据",
                        message: e.clone(),
                        level: Level::Error,
                    };
                }
                _ => return Content::Empty {
                    heading: "暂无检查记录",
                    level: Level::Neutral,
                    message: if self.source.offline {
                        "请切换到含有 replay.sqlite 的目录。"
                    } else {
                        "本机检测不会保存记录。点击“立即检查”可为支持 SMART 的硬盘建立比较基线。"
                    }
                    .into(),
                },
            };
        if tab == Tab::Overview {
            let target = read
                .config
                .as_ref()
                .and_then(|c| c.as_ref().ok())
                .map(|c| c.stable_checks);
            Content::Overview(Box::new(Overview {
                saved: overview::saved(page, self.source.offline, target),
                metrics: self.metrics,
                trend: if self.metrics {
                    None
                } else {
                    Trend::new(&page.history, &self.key)
                },
                truncated: page.more,
            }))
        } else {
            Content::Records(Box::new(records::records(page, &self.applied)))
        }
    }
}
