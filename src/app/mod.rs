//! Framework-independent desktop session. Views consume owned display data
//! and send commands. Only this layer owns workers, selections and effects.
mod actions;
mod data;
mod live;
pub mod overview;
pub mod records;
#[cfg(test)]
mod tests;
pub mod trend;
mod view;

use crate::config::Config;
use actions::Actions;
pub use actions::Task;
pub use data::{Evidence, Source, Tab, metric};
use data::{Filter, Page, load};
use std::{path::PathBuf, sync::mpsc};
pub use view::*;

/// Severity is independent of the toolkit and its color scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    #[default]
    Neutral,
    Good,
    Warning,
    Error,
}

impl From<crate::model::State> for Level {
    fn from(state: crate::model::State) -> Self {
        use crate::model::State;
        match state {
            State::Read => Self::Good,
            State::Unsupported | State::Standby => Self::Neutral,
            State::Partial | State::Missing => Self::Warning,
            State::Denied | State::Timeout | State::Failed => Self::Error,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    Navigate(Tab),
    ShowDisk(Tab, Option<i64>),
    Refresh,
    SwitchDirectory(PathBuf),
    Preview,
    Expand(usize),
    Metric(String),
    ShowMetrics(bool),
    CompareMode(usize),
    Endpoint(usize, i64),
    LatestPair,
    EventView(usize),
    Previous,
    Next,
    Inspect(Evidence),
    EarlierBytes,
    LaterBytes,
    Run(Task),
    Dismiss,
    Confirm,
    Cancel,
}

struct ReadResult {
    page: Result<Page, String>,
    config: Option<anyhow::Result<Config>>,
}

pub struct Session {
    source: Source,
    filter: Filter,
    loaded: Option<ReadResult>,
    reader: Option<mpsc::Receiver<ReadResult>>,
    reload_pending: bool,
    tasks: Actions,
    live: live::Preview,
    expanded: Option<usize>,
    metrics: bool,
    key: String,
    raw_offset: usize,
}

impl Session {
    /// Starts a read without probing hardware. The native entry point
    /// explicitly sends Preview once when opening a live session.
    pub fn new(source: Source) -> Self {
        let mut session = Self {
            source,
            filter: Filter::default(),
            loaded: None,
            reader: None,
            reload_pending: false,
            tasks: Actions::default(),
            live: live::Preview::default(),
            expanded: None,
            metrics: false,
            key: String::new(),
            raw_offset: 0,
        };
        session.reload();
        session
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn pending(&self) -> bool {
        self.reader.is_some() || self.tasks.busy() || self.live.busy()
    }

    fn page(&self) -> Option<&Page> {
        self.loaded.as_ref()?.page.as_ref().ok()
    }

    fn reload(&mut self) {
        let previous = self
            .loaded
            .take()
            .and_then(|r| r.page.ok())
            .and_then(|p| p.reuse(&self.source, &self.filter));
        // One outstanding read. A stale result is never published.
        self.reload_pending = self.reader.is_some();
        if self.reload_pending {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.reader = Some(rx);
        let (source, filter) = (self.source.clone(), self.filter.clone());
        std::thread::spawn(move || {
            let page = load(&source, &filter, previous).map_err(|e| format!("{e:#}"));
            let watching = filter.tab == Tab::Overview
                && page
                    .as_ref()
                    .is_ok_and(|p| p.home.disks.iter().any(|d| d.disk.watch));
            // Settings are still available before the first check.
            let config =
                (filter.tab == Tab::Settings || watching).then(|| Config::read(&source.dir));
            let _ = tx.send(ReadResult { page, config });
        });
    }

    /// Non-blocking. Returns true when the caller needs a new view.
    pub fn poll(&mut self) -> bool {
        let mut changed = self.live.receive();
        if let Some(rx) = &self.reader {
            let result = match rx.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Disconnected) => Some(ReadResult {
                    page: Err("读取线程中断，请刷新".into()),
                    config: None,
                }),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.reader = None;
                if self.reload_pending {
                    self.reload();
                } else {
                    if self.filter.pages.is_empty()
                        && let Ok(page) = &result.page
                        && let Some(first) = page.current
                    {
                        self.filter.pages.push(first);
                        self.filter.disk = page.selected;
                    }
                    self.loaded = Some(result);
                    changed = true;
                }
            }
        }
        let running = self.tasks.busy();
        if self.tasks.receive() {
            self.reload();
        }
        changed || running != self.tasks.busy()
    }

    fn allowed(&self, task: Task) -> bool {
        !self.source.offline
            && !self.tasks.busy()
            && self.tasks.confirmation().is_none()
            && (task != Task::Check || !self.live.busy())
            && (task != Task::Flush || self.page().is_some_and(|p| p.home.pending > 0))
    }

    pub fn dispatch(&mut self, command: Command) {
        use Command::*;
        if self.tasks.confirmation().is_some() {
            match command {
                Confirm => self.tasks.confirm(&self.source),
                Cancel => self.tasks.cancel(),
                _ => {}
            }
            return;
        }
        if self.filter.evidence.is_some() {
            match command {
                EarlierBytes => self.raw_offset = self.raw_offset.saturating_sub(RAW_BYTES),
                LaterBytes
                    if self
                        .page()
                        .and_then(|p| p.evidence.as_ref())
                        .is_some_and(|s| self.raw_offset + RAW_BYTES < s.len()) =>
                {
                    self.raw_offset += RAW_BYTES
                }
                Cancel => {
                    self.filter.evidence = None;
                    self.raw_offset = 0;
                    self.reload();
                }
                _ => {}
            }
            return;
        }
        let before = self.filter.clone();
        match command {
            Navigate(tab) => {
                let disk = if tab == Tab::History {
                    self.page().and_then(|p| p.selected)
                } else {
                    None
                };
                self.filter.show(tab, disk);
            }
            ShowDisk(tab, disk) => {
                self.filter.show(tab, disk);
                self.filter.unconfirmed = tab == Tab::History && disk.is_none();
                self.key.clear();
            }
            Refresh => {
                self.filter.pages.clear();
                self.reload();
                return;
            }
            SwitchDirectory(path) if !self.tasks.busy() && !path.as_os_str().is_empty() => {
                if let Ok(dir) = std::path::absolute(path) {
                    self.source.dir = dir;
                    self.tasks.dismiss();
                    self.filter = Filter::default();
                    self.key.clear();
                    self.metrics = false;
                    self.reload();
                }
                return;
            }
            Preview if self.allowed(Task::Check) => {
                self.expanded = None;
                self.live.start(&self.source);
            }
            Expand(i) => self.expanded = (self.expanded != Some(i)).then_some(i),
            Metric(key) => self.key = key,
            ShowMetrics(show) => self.metrics = show,
            CompareMode(mode) if mode < 3 => self.filter.mode = mode,
            Endpoint(i, id)
                if i < 2
                    && self.filter.pair[1 - i] != Some(id)
                    && self.filter.tab == Tab::History
                    && self.page().is_some_and(|p| {
                        p.history
                            .iter()
                            .any(|s| s.id == id && s.disk.is_some() && s.disk == p.selected)
                    }) =>
            {
                self.filter.pair[i] = Some(id);
            }
            LatestPair => self.filter.pair = [None; 2],
            EventView(i) if i < 3 && i != self.filter.event_view => {
                self.filter.event_view = i;
                self.filter.pages.clear();
            }
            Previous if self.filter.pages.len() > 1 => {
                self.filter.pages.pop();
            }
            Next => {
                if let Some(next) = self.page().and_then(|p| p.next) {
                    self.filter.pages.push(next);
                }
            }
            Inspect(source) => self.filter.evidence = Some(source),
            Run(task) if self.allowed(task) => self.tasks.request(&self.source, task),
            Dismiss => self.tasks.dismiss(),
            _ => {}
        }
        if self.filter != before {
            self.reload();
        }
    }
}
