use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use recast_core::{Index, Program, Revision};
use serde::{Deserialize, Serialize};

use crate::{
    cli::Launch,
    compiler::{self, Plan},
    disk::{self, Session},
    events::Events,
    project::{Project, Snapshot, Target},
    report::{CAPACITY, Report},
    runtime::App,
};

#[derive(Serialize, Deserialize)]
pub struct Setup {
    pub plan: Plan,
    pub target: Target,
    pub baseline_id: String,
    pub index: Index,
}

fn with_parser<T: Send>(f: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    // proc_macro2 keeps source maps in thread-local storage. A short-lived
    // thread releases every span from startup, edits and rejected inputs.
    thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, f)?
            .join()
            .map_err(|_| anyhow::anyhow!("source parser failed"))?
    })
}

impl Setup {
    fn prepare(project: &Project, options: &Launch, dir: &Path) -> Result<(Self, Events)> {
        let mut plan = Plan::prepare(options, dir, &project.root)?;
        let target = project.target(&plan, options.follow.clone())?;
        let baseline = project.initial(&target)?;
        project.freeze(&baseline, dir)?;
        let events = Events::new(project, &target)?;
        let path = dir.join("setup.json");
        // Keep the startup syntax tree and its allocations on a temporary
        // thread. Returning its index directly can pin the parser's heap.
        // The watcher opens the same compact snapshot used by agents.
        with_parser(|| {
            let mut model = Program::parse(&target.entry, &baseline.files)?;
            plan.entry = target.entry.clone();
            plan.incomplete_inputs |= !plan.resources.is_subset(&target.paths);
            plan.resources.retain(|path| {
                target.paths.contains(path)
                    && *path != target.entry
                    && !model.modules.contains_key(path)
            });
            model
                .index
                .reserve_inputs(&baseline.files, &plan.resources, plan.incomplete_inputs);
            plan.compile_host(dir, &model)?;
            disk::write(&dir.join("accepted.json"), &baseline)?;
            let setup = Self {
                plan,
                target,
                baseline_id: baseline.id,
                index: model.index,
            };
            disk::write(&path, &setup)
        })?;
        Ok((disk::read(&path)?, events))
    }

    pub fn candidate(&self, active: &Index, next: &Snapshot) -> Result<Program> {
        self.index
            .candidate_reusing(&self.target.entry, active, &next.files)
    }

    pub fn diff(&self, active: &Index, next: &Snapshot) -> Result<(Revision, Index)> {
        with_parser(|| {
            let mut candidate = self.candidate(active, next)?;
            if self.plan.forbid_unsafe {
                candidate.forbid_unsafe_code();
            }
            if self.plan.arguments.windows(2).any(|pair| {
                matches!(pair[0].as_str(), "--forbid" | "--deny" | "-D" | "-F")
                    && matches!(pair[1].as_str(), "missing_docs" | "missing-docs")
            }) {
                candidate.require_docs();
            }
            Ok((self.index.changes(active, &candidate)?, candidate.index))
        })
    }

    fn snapshot(&self, project: &Project, last: &str) -> Result<Option<Snapshot>> {
        if let Some(branch) = &self.target.branch {
            let id = project.revision(branch)?;
            if id == last {
                return Ok(None);
            }
            return project
                .committed(&self.target, &id)
                .with_context(|| id)
                .map(Some);
        }
        let snapshot = project.local(&self.target)?;
        Ok((snapshot.id != last).then_some(snapshot))
    }
}

pub fn run(project: Project, options: Launch) -> Result<bool> {
    let session = Session::create(&project.cache)?;
    let dir = session.dir.path();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Release))?;
    let (setup, mut events) = Setup::prepare(&project, &options, dir)?;
    let mut active = None;
    fs::create_dir(dir.join("requests"))?;
    let mut app = App::start(&setup.plan, dir, &options.args, None)?;
    let mut report = Report::ready(
        &setup.baseline_id,
        app.child.id(),
        setup.index.functions.len(),
    );
    report.publish(dir)?;
    let mut last = report.running.clone();
    let mut first = true;
    let mut ticket = 0_u64;
    let mut pending = false;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(true);
        }
        if let Some(exit) = app.child.try_wait()? {
            return Ok(exit.success());
        }
        if pending {
            // An acknowledgement failed after dispatch. Leave the user in
            // control of the live process without risking another install.
            thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }
        if !first && !events.changed() {
            continue;
        }
        first = false;
        let start = Instant::now();
        let next = match setup.snapshot(&project, &last) {
            Ok(Some(input)) => input,
            Ok(None) => continue,
            Err(error) => {
                let id = format!("{error}");
                if id != last {
                    last = id;
                    report.begin(&last);
                    report.finish(start, Err(error));
                    report.publish(dir)?;
                }
                continue;
            }
        };
        last.clone_from(&next.id);
        report.begin(&last);
        let mut change = || -> Result<Option<Index>> {
            let (patch, index) = setup.diff(active.as_ref().unwrap_or(&setup.index), &next)?;
            report.record(&patch);
            if patch.changed.is_empty() {
                return Ok(Some(index));
            }
            ensure!(report.loaded < CAPACITY, "revision limit reached");
            ticket += 1;
            let artifact = setup.plan.compile_edit(
                dir,
                &format!("edit_{ticket}"),
                &compiler::library(dir, "recast_resident"),
                &patch,
            )?;
            // A newer save supersedes the entire build, including reverts.
            if !matches!(setup.snapshot(&project, &next.id), Ok(None)) {
                fs::remove_file(artifact)?;
                return Ok(None);
            }
            report.finish(start, Ok("activating"));
            report.publish(dir)?;
            pending = true;
            let error = app.activate(dir, ticket, &cancel)?;
            pending = false;
            if cfg!(unix) || error.is_some() {
                let _ = fs::remove_file(artifact);
            }
            if let Some(message) = error {
                anyhow::bail!("{message}");
            }
            report.loaded += 1;
            Ok(Some(index))
        };
        let result = match change() {
            Ok(None) => {
                first = true;
                continue;
            }
            Ok(Some(index)) => {
                active = Some(index);
                report.running.clone_from(&next.id);
                disk::write(&dir.join("accepted.json"), &next)?;
                Ok(if report.changed == 0 {
                    "unchanged"
                } else {
                    "updated"
                })
            }
            Err(e) => Err(e),
        };
        report.finish(start, result);
        if pending {
            report.status = "activation_unknown".into();
            report.suggestion =
                Some("Reloading paused. Save your state and relaunch the session.".into());
        }
        report.publish(dir)?;
    }
}

pub fn accepted(dir: &Path) -> Result<(Setup, Snapshot, Report)> {
    let setup = disk::read(&dir.join("setup.json"))?;
    let snapshot: Snapshot = disk::read(&dir.join("accepted.json"))?;
    let report: Report = disk::read(&dir.join("status.json"))?;
    ensure!(
        report.running == snapshot.id && report.settled(),
        "activation pending or unknown. Check cargo recast status before retrying"
    );
    Ok((setup, snapshot, report))
}
