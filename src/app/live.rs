//! One-shot inventory preview, independent of saved records and the selected
//! directory's configuration. Never launch an executable specified by that directory.
use super::Source;
use crate::{
    config::Config,
    inventory::{self, Inventory},
};
use std::sync::mpsc;

#[derive(Default)]
pub struct Preview {
    pending: Option<mpsc::Receiver<(Inventory, bool)>>,
    pub view: Inventory,
    pub at: Option<i64>,
}

impl Preview {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn start(&mut self, source: &Source) {
        if source.offline || self.busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        *self = Self {
            pending: Some(rx),
            at: Some(chrono::Utc::now().timestamp()),
            ..Default::default()
        };
        std::thread::spawn(move || {
            let cfg = Config {
                timeout_seconds: 8,
                ..Config::default()
            };
            let view = inventory::probe(&cfg, |view| {
                if !view.drives.is_empty() {
                    let _ = tx.send((view.clone(), false));
                }
            });
            let _ = tx.send((view, true));
        });
    }

    /// Returns true for an initial inventory, a final reading, or an interruption.
    pub fn receive(&mut self) -> bool {
        let mut changed = false;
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
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_never_starts_inventory() {
        let mut preview = Preview::default();
        preview.start(&Source {
            dir: Default::default(),
            offline: true,
        });
        assert!(!preview.busy() && preview.at.is_none());
    }

    #[test]
    fn discovery_is_visible_before_smart_finishes() {
        let (tx, rx) = mpsc::channel();
        let mut preview = Preview {
            pending: Some(rx),
            ..Default::default()
        };
        assert!(!preview.receive());
        let mut view = Inventory::default();
        view.notices.push("清单".into());
        tx.send((view, false)).unwrap();
        assert!(preview.receive() && preview.busy());
        assert_eq!(preview.view.notices, ["清单"]);
        tx.send((Inventory::default(), true)).unwrap();
        drop(tx);
        assert!(preview.receive() && !preview.busy());
        assert!(preview.view.notices.is_empty());
        assert!(!preview.receive());
    }
}
