use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use anyhow::Result;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use crate::project::{Project, Target};

/// A one-element channel coalesces editor rename bursts even during a build.
/// Periodic reconciliation covers dropped events and Git ref backends.
pub struct Events {
    _watcher: RecommendedWatcher,
    events: Receiver<()>,
    last: Instant,
}

impl Events {
    pub fn new(project: &Project, target: &Target) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let git = target.branch.is_some();
        let files: BTreeSet<PathBuf> = target
            .paths
            .iter()
            .map(|path| project.root.join(path))
            .collect();
        let parents: BTreeSet<_> = files
            .iter()
            .filter_map(|path| path.parent().map(|dir| dir.to_path_buf()))
            .collect();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(e) = event
                    && (e.kind.is_access() || (!git && !e.paths.iter().any(|p| files.contains(p))))
                {
                    return;
                }
                let _ = tx.try_send(());
            })?;
        if git {
            if let Some(common) = &project.common {
                watcher.watch(common, RecursiveMode::NonRecursive)?;
                let heads = common.join("refs/heads");
                if heads.exists() {
                    watcher.watch(&heads, RecursiveMode::Recursive)?;
                }
            }
        } else {
            for dir in parents {
                watcher.watch(&dir, RecursiveMode::NonRecursive)?;
            }
        }
        Ok(Self {
            _watcher: watcher,
            events: rx,
            last: Instant::now(),
        })
    }

    pub fn changed(&mut self) -> bool {
        if self.events.recv_timeout(Duration::from_millis(40)).is_ok() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(80)
                && self.events.recv_timeout(Duration::from_millis(12)).is_ok()
            {}
        } else if self.last.elapsed() < Duration::from_secs(2) {
            return false;
        }
        self.last = Instant::now();
        true
    }
}
