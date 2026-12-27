//! Framework-independent desktop session. Views consume owned display data
//! and send commands. Only this layer owns workers, selections and effects.
mod actions;
mod data;
mod frequency;
mod live;
pub mod overview;
pub mod records;
pub mod reminders;
#[cfg(test)]
mod tests;
pub mod trend;
mod view;

use crate::config::Config;
use actions::Actions;
pub use actions::Task;
pub use data::{Evidence, Source, Tab, metric};
use data::{Filter, Page, load};
pub use frequency::FrequencyForm;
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
    EditFrequency,
    DraftFrequency([String; 3]),
    SaveFrequency([String; 3]),
    Run(Task),
    Dismiss,
    Confirm,
    Cancel,
}

struct ReadResult {
    page: Result<Page, String>,
    config: Option<anyhow::Result<Config>>,
    protection: Option<Result<(), String>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Update {
    None,
    Details,
    Page,
}

/// The specific region waiting for data. A read within an existing page
/// keeps the last committed data and its original filters visible together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loading {
    Page,
    Refresh,
    Comparison,
    Snapshots,
    History,
    Events,
    Config,
    Notifications,
    Evidence,
    Schedule,
    Diagnostics,
}

enum Raw {
    Reading(mpsc::Receiver<String>),
    Ready(String),
}

pub struct Session {
    source: Source,
    filter: Filter,
    applied: Filter,
    loaded: Option<ReadResult>,
    reader: Option<mpsc::Receiver<ReadResult>>,
    read_area: Loading,
    read_error: Option<String>,
    reload_pending: bool,
    tasks: Actions,
    frequency: frequency::Edit,
    live: live::Preview,
    expanded: Option<usize>,
    metrics: bool,
    key: String,
    raw: Option<Raw>,
    raw_offset: usize,
}

impl Session {
    /// Starts a read without probing hardware. The native entry point
    /// explicitly sends Preview once when opening a live session.
    pub fn new(source: Source) -> Self {
        let mut session = Self {
            source,
            filter: Filter::default(),
            applied: Filter::default(),
            loaded: None,
            reader: None,
            read_area: Loading::Page,
            read_error: None,
            reload_pending: false,
            tasks: Actions::default(),
            frequency: frequency::Edit::default(),
            live: live::Preview::default(),
            expanded: None,
            metrics: false,
            key: String::new(),
            raw: None,
            raw_offset: 0,
        };
        session.reload();
        session
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn tab(&self) -> Tab {
        self.filter.tab
    }

    pub fn pending(&self) -> bool {
        self.reader.is_some()
            || matches!(self.raw, Some(Raw::Reading(_)))
            || self.page().is_some_and(Page::reading_disk)
            || self.tasks.busy()
            || self.frequency.saving()
            || self.live.busy()
    }

    fn page(&self) -> Option<&Page> {
        self.loaded.as_ref()?.page.as_ref().ok()
    }

    pub fn reading_page(&self) -> bool {
        self.reader.is_some()
    }

    pub fn loading(&self) -> Option<Loading> {
        if matches!(self.raw, Some(Raw::Reading(_))) {
            return Some(Loading::Evidence);
        }
        if self.reading_page() {
            return Some(self.read_area);
        }
        if self.filter.tab != Tab::Settings || self.frequency.form.is_some() {
            return None;
        }
        match self.tasks.running()? {
            Task::Doctor | Task::Flush => Some(Loading::Diagnostics),
            Task::Status | Task::Install | Task::PreviewUninstall | Task::Uninstall => {
                Some(Loading::Schedule)
            }
            Task::Check => None,
        }
    }

    pub fn detail_notice(&self) -> Option<overview::DetailNotice> {
        self.page().and_then(overview::detail_notice)
    }

    pub fn displayed_disk(&self) -> Option<i64> {
        self.page().and_then(Page::displayed_disk)
    }

    fn reload(&mut self) {
        // Crossing a tab or directory boundary must drop the previous
        // page immediately, even when the outgoing query hasn't finished.
        self.loaded = None;
        self.applied = Filter::default();
        self.start_read(Loading::Page);
    }

    fn start_read(&mut self, area: Loading) {
        // Only one page read at a time. Coalesce changes to the filter
        // and re-read against the latest one before publishing any result.
        self.reload_pending = self.reader.is_some();
        self.read_error = None;
        self.read_area = if self.loaded.is_none() {
            Loading::Page
        } else if self.reload_pending && self.read_area == Loading::Refresh {
            Loading::Refresh
        } else {
            area
        };
        if self.reload_pending {
            return;
        }
        let previous = self
            .page()
            .and_then(|p| p.reuse(&self.source, &self.filter));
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
            #[cfg(windows)]
            let protection = if filter.tab == Tab::Settings && !source.offline {
                config
                    .as_ref()
                    .and_then(|cfg| cfg.as_ref().ok())
                    .map(|cfg| {
                        actions::paired_cli()
                            .and_then(|cli| crate::protection::audit(&source.dir, &cli, cfg))
                            .map_err(|e| format!("{e:#}"))
                    })
            } else {
                None
            };
            #[cfg(not(windows))]
            let protection = None;
            let _ = tx.send(ReadResult {
                page,
                config,
                protection,
            });
        });
    }

    fn inspect(&mut self, evidence: Evidence) {
        // The modal has its own short-lived connection. Closing the modal
        // also drops the receiver, so a late result cannot reopen it.
        let (tx, rx) = mpsc::channel();
        self.raw = Some(Raw::Reading(rx));
        let source = self.source.clone();
        std::thread::spawn(move || {
            let text = crate::query::open(&source.dir, source.offline)
                .and_then(|db| crate::query::evidence_text(&db, evidence))
                .unwrap_or_else(|e| format!("无法读取原始输出。{e:#}"));
            let _ = tx.send(text);
        });
    }

    /// Non-blocking. Returns true when the caller needs a new view.
    pub fn poll(&mut self) -> bool {
        self.poll_update() != Update::None
    }

    /// The detail worker never invalidates the list or its scroll state.
    pub fn poll_update(&mut self) -> Update {
        let mut changed = self.live.receive();
        if let Some(Raw::Reading(rx)) = &self.raw {
            let result = match rx.try_recv() {
                Ok(text) => Some(text),
                Err(mpsc::TryRecvError::Disconnected) => Some("原始输出读取中断，请重试。".into()),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(text) = result {
                self.raw = Some(Raw::Ready(text));
                changed = true;
            }
        }
        if self.frequency.poll() {
            if self.frequency.form.is_none() {
                self.tasks.dismiss();
                self.start_read(Loading::Config);
            }
            changed = true;
        }
        let details = self
            .loaded
            .as_mut()
            .and_then(|r| r.page.as_mut().ok())
            .is_some_and(|page| page.poll_disk(&self.source));
        if let Some(rx) = &self.reader {
            let result = match rx.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Disconnected) => Some(ReadResult {
                    page: Err("读取线程中断，请刷新".into()),
                    config: None,
                    protection: None,
                }),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.reader = None;
                if self.reload_pending {
                    self.start_read(self.read_area);
                } else if let Err(reason) = &result.page
                    && matches!(self.filter.tab, Tab::History | Tab::Events)
                    && self.page().is_some_and(|p| p.home.last.is_some())
                {
                    // A failed change leaves pagination and row actions
                    // bound to the records still shown.
                    self.filter = self.applied.clone();
                    self.read_error = Some(reason.clone());
                    changed = true;
                } else {
                    if self.filter.pages.is_empty()
                        && let Ok(page) = &result.page
                        && let Some(first) = page.current
                    {
                        self.filter.pages.push(first);
                        self.filter.disk = page.selected;
                    }
                    self.applied = self.filter.clone();
                    self.loaded = Some(result);
                    changed = true;
                }
            }
        }
        let running = self.tasks.running();
        if self.tasks.receive() {
            if self.filter.tab == Tab::Settings && running == Some(Task::Flush) {
                self.start_read(Loading::Notifications);
            } else {
                self.start_read(Loading::Refresh);
            }
        }
        // A dependency probe may finish after leaving its page. Don't
        // surface an old probe as a fresh result when that page is reopened.
        if self.filter.tab != Tab::Settings
            && self
                .tasks
                .feedback()
                .is_some_and(|f| f.task == Task::Doctor)
        {
            self.tasks.dismiss();
        }
        if running.is_some()
            && self.tasks.feedback().is_some_and(|f| {
                matches!(f.task, Task::Install | Task::Uninstall)
                    && f.outcome == crate::control::Outcome::Done
            })
        {
            self.frequency.saved = None;
        }
        if changed || running != self.tasks.running() {
            Update::Page
        } else if details {
            Update::Details
        } else {
            Update::None
        }
    }

    fn allowed(&self, task: Task) -> bool {
        !self.source.offline
            && (task == Task::Check || !self.reading_page())
            && self.frequency.form.is_none()
            && !self.tasks.busy()
            && self.tasks.confirmation().is_none()
            && (task != Task::Check || !self.live.busy())
            && (task != Task::Flush || self.page().is_some_and(|p| p.home.pending > 0))
    }

    pub fn dispatch(&mut self, command: Command) {
        use Command::*;
        if let Some(form) = &mut self.frequency.form {
            match command {
                DraftFrequency(values) if !form.saving => {
                    form.values = values;
                    form.error = None;
                }
                SaveFrequency(values) => self.frequency.save(&self.source, values),
                Cancel if !self.frequency.saving() => self.frequency.form = None,
                _ => {}
            }
            return;
        }
        if self.tasks.confirmation().is_some() {
            match command {
                Confirm => self.tasks.confirm(&self.source),
                Cancel => self.tasks.cancel(),
                _ => {}
            }
            return;
        }
        if let Some(raw) = &self.raw {
            match command {
                EarlierBytes => self.raw_offset = self.raw_offset.saturating_sub(RAW_BYTES),
                LaterBytes if matches!(raw, Raw::Ready(s) if self.raw_offset + RAW_BYTES < s.len()) => {
                    self.raw_offset += RAW_BYTES
                }
                Cancel => {
                    self.raw = None;
                    self.raw_offset = 0;
                }
                _ => {}
            }
            return;
        }
        // Do not act on the previous drive through a focused control under
        // the mask. List selection and top-level navigation remain available.
        if self.detail_notice().is_some()
            && matches!(
                command,
                Metric(_) | ShowMetrics(_) | ShowDisk(Tab::History | Tab::Events, Some(_))
            )
        {
            return;
        }
        // Keep the filter controls live for rapid changes, but do not
        // accept a cursor or row action from a page about to be replaced.
        if self.reading_page()
            && (matches!(command, Previous | Next)
                || (self.read_area != Loading::Comparison
                    && matches!(command, Inspect(_) | Endpoint(_, _) | LatestPair)))
        {
            return;
        }
        let before = self.filter.clone();
        match command {
            Navigate(tab) => {
                if tab == before.tab {
                    return;
                }
                let disk = if tab == Tab::History {
                    self.page().and_then(|p| p.selected)
                } else {
                    None
                };
                self.filter.show(tab, disk);
            }
            ShowDisk(Tab::Overview, Some(disk))
                if self.filter.tab == Tab::Overview && self.loaded.is_some() =>
            {
                if let Some(page) = self.loaded.as_mut().and_then(|r| r.page.as_mut().ok())
                    && page.select_disk(&self.source, disk)
                {
                    self.filter.disk = Some(disk);
                    // Retain an outstanding refresh (including a newly
                    // completed check) but bind it to the new selection.
                    self.reload_pending = self.reader.is_some();
                }
                // Keep the view and metric preference. Trend::new falls back
                // when the selected drive has no samples for that metric.
                return;
            }
            ShowDisk(tab, disk) => {
                self.filter.show(tab, disk);
                self.filter.unconfirmed = tab == Tab::History && disk.is_none();
                self.key.clear();
            }
            Refresh => {
                if self.reading_page() || (before.tab == Tab::Settings && self.tasks.busy()) {
                    return;
                }
                self.frequency.saved = None;
                self.filter.pages.clear();
                // Same source and tab. Retain the rendered page until the
                // replacement arrives; don't reuse an old comparison.
                self.start_read(Loading::Refresh);
                return;
            }
            SwitchDirectory(path) if !self.tasks.busy() && !path.as_os_str().is_empty() => {
                if let Ok(dir) = std::path::absolute(path) {
                    self.source.dir = dir;
                    self.frequency.saved = None;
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
            CompareMode(mode) if before.tab == Tab::History && mode < 3 => self.filter.mode = mode,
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
            EventView(i) if before.tab == Tab::Events && i < 3 && i != self.filter.event_view => {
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
            Inspect(source) => self.inspect(source),
            EditFrequency if self.filter.tab == Tab::Settings && self.allowed(Task::Status) => {
                if let Some(Ok(cfg)) = self.loaded.as_ref().and_then(|r| r.config.as_ref()) {
                    #[cfg(windows)]
                    let protected = crate::protection::is_machine_dir(&self.source.dir);
                    #[cfg(not(windows))]
                    let protected = false;
                    self.frequency.form = Some(FrequencyForm::new(cfg, protected));
                }
            }
            Run(task) if self.allowed(task) => {
                let wake = self
                    .loaded
                    .as_ref()
                    .and_then(|r| r.config.as_ref()?.as_ref().ok())
                    .map(|cfg| crate::config::Frequency::from(cfg).wake_minutes());
                self.tasks.request(&self.source, task, wake);
            }
            Dismiss => {
                self.read_error = None;
                self.tasks.dismiss();
            }
            _ => {}
        }
        if self.filter.tab != before.tab {
            self.tasks.leave(before.tab);
            self.reload();
        } else if self.filter != before {
            let area = match self.filter.tab {
                Tab::Events => Loading::Events,
                Tab::History => {
                    let old = &self.applied;
                    let new = &self.filter;
                    let pages = old.pages != new.pages;
                    let comparison = old.pair != new.pair || old.mode != new.mode;
                    if old.disk != new.disk
                        || old.unconfirmed != new.unconfirmed
                        || (pages && comparison)
                    {
                        Loading::History
                    } else if pages {
                        Loading::Snapshots
                    } else {
                        Loading::Comparison
                    }
                }
                _ => Loading::Refresh,
            };
            self.start_read(area);
        }
    }
}
