//! One bounded result per project. Diagnostics from a rejected edit never
//! replace the accepted source snapshot or append to a log.
use std::{
    io::{self, IsTerminal},
    path::Path,
    time::Instant,
};

use anyhow::Result;
use recast_core::Revision;
use serde::{Deserialize, Serialize};

use crate::disk;

pub use recast_core::CAPACITY;

#[derive(Serialize, Deserialize)]
pub struct Report {
    pub status: String,
    pub running: String,
    pub attempted: String,
    pub pid: u32,
    pub available: usize,
    pub loaded: u32,
    pub capacity: u32,
    pub changed: usize,
    pub functions: Vec<String>,
    pub elapsed_ms: u128,
    pub error: Option<String>,
    pub suggestion: Option<String>,
}

impl Report {
    pub fn settled(&self) -> bool {
        !matches!(self.status.as_str(), "activating" | "activation_unknown")
    }

    pub fn ready(id: &str, pid: u32, count: usize) -> Self {
        Self {
            status: "running".into(),
            running: id.into(),
            attempted: id.into(),
            pid,
            available: count,
            loaded: 0,
            capacity: CAPACITY,
            changed: 0,
            functions: vec![],
            elapsed_ms: 0,
            error: None,
            suggestion: None,
        }
    }

    pub fn begin(&mut self, id: &str) {
        self.attempted = disk::bounded(id, 80);
        self.changed = 0;
        self.functions.clear();
        self.error = None;
        self.suggestion = None;
    }

    pub fn record(&mut self, patch: &Revision) {
        self.changed = patch.changed.len();
        self.functions = patch
            .changed
            .iter()
            .take(10)
            .map(|name| disk::bounded(name, 100))
            .collect();
    }

    pub fn finish(&mut self, start: Instant, result: Result<&str>) {
        self.elapsed_ms = start.elapsed().as_millis();
        self.status = match result {
            Ok(status) => status.into(),
            Err(error) => {
                let msg = format!("{error:#}");
                self.error = Some(disk::bounded(&msg, 2048));
                let (status, help) = if msg.contains("rebuild required")
                    || msg.contains("Restore it or rebuild")
                {
                    let suggestion = if msg.contains("module import") {
                        "Keep the original module imports. Use a full path or put the new use inside the edited function."
                    } else if msg.contains("method name") {
                        "Choose an unused method name or add a free helper that takes the object as an argument."
                    } else if msg.contains("method set") {
                        "Keep existing method signatures. Add a free helper that takes the object as an argument."
                    } else {
                        "Keep the same signatures and types. Use keyed state with a fallback, or save and relaunch explicitly."
                    };
                    ("rebuild_required", suggestion)
                } else if msg.contains("merge conflict") {
                    (
                        "conflict",
                        "Reconcile the conflicting file in your checkout, then run cargo recast check.",
                    )
                } else if msg.contains("revision limit") {
                    (
                        "limit",
                        "Save your state and start a new session to release old code.",
                    )
                } else {
                    (
                        "rejected",
                        "Fix the reported source, then run cargo recast check. The running revision is unchanged.",
                    )
                };
                self.suggestion = Some(help.into());
                status.into()
            }
        };
    }

    pub fn publish(&self, dir: &Path) -> Result<()> {
        disk::write(&dir.join("status.json"), self)?;
        if self.status == "running" {
            eprintln!(
                "recast: {} functions ready in PID {}. Check edits with cargo recast status",
                self.available, self.pid
            );
        } else if io::stderr().is_terminal() {
            let message = if let Some(error) = &self.error {
                disk::bounded(&error.replace(['\r', '\n'], " "), 140)
            } else {
                format!("{} functions in {} ms", self.changed, self.elapsed_ms)
            };
            eprint!("\r\x1b[2Krecast: {}  {}", self.status, message);
        }
        Ok(())
    }

    pub fn print(&self, json: bool) -> Result<bool> {
        if json {
            println!("{}", serde_json::to_string(self)?);
        } else {
            println!(
                "{}  {}  {} functions  {} ms",
                self.status, self.attempted, self.changed, self.elapsed_ms
            );
            println!(
                "Running {} in PID {} with {}/{} revisions loaded",
                self.running, self.pid, self.loaded, self.capacity
            );
            if !self.functions.is_empty() {
                println!("{}", self.functions.join(", "));
            }
            if let Some(msg) = &self.error {
                println!("{msg}");
            }
            if let Some(help) = &self.suggestion {
                println!("{help}");
            }
        }
        Ok(self.error.is_none())
    }
}
