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
    pub baseline: Snapshot,
}

impl Setup {
    pub fn reserve_inputs(&self, index: &mut Index) {
        index.reserve_inputs(
            &self.baseline.files,
            &self.plan.resources,
            self.plan.incomplete_inputs,
        );
    }

    pub fn diff(&self, base: &Index, active: &Index, next: &Snapshot) -> Result<(Revision, Index)> {
        // proc_macro2 keeps source maps in thread-local storage. A parser
        // thread per batch releases every span, including rejected inputs.
        thread::scope(|scope| {
            let handle = thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    let mut candidate = base.candidate(&self.target.entry, &next.files)?;
                    if self.plan.forbid_unsafe {
                        candidate.forbid_unsafe_code();
                    }
                    if self.plan.arguments.windows(2).any(|pair| {
                        matches!(pair[0].as_str(), "--forbid" | "--deny" | "-D" | "-F")
                            && matches!(pair[1].as_str(), "missing_docs" | "missing-docs")
                    }) {
                        candidate.require_docs();
                    }
                    Ok((base.changes(active, &candidate)?, candidate.index))
                })?;
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("source parser failed"))?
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
    let plan = Plan::prepare(&options, dir, &project.root)?;
    let target = project.target(&plan, options.follow.clone())?;
    let baseline = project.initial(&target)?;
    project.freeze(&baseline, dir)?;
    let mut setup = Setup {
        plan,
        target,
        baseline,
    };
    let mut events = Events::new(&project, &setup.target)?;
    let mut model = Program::parse(&setup.target.entry, &setup.baseline.files)?;
    setup.plan.entry = setup.target.entry.clone();
    setup.plan.incomplete_inputs |= !setup.plan.resources.is_subset(&setup.target.paths);
    setup.plan.resources.retain(|path| {
        setup.target.paths.contains(path)
            && *path != setup.target.entry
            && !model.modules.contains_key(path)
    });
    setup.reserve_inputs(&mut model.index);
    setup.plan.compile_host(dir, &model)?;
    let base = model.index;
    let mut active = None;
    disk::write(&dir.join("setup.json"), &setup)?;
    disk::write(&dir.join("accepted.json"), &setup.baseline)?;
    fs::create_dir(dir.join("requests"))?;
    let mut app = App::start(&setup.plan, dir, &options.args, None)?;
    let mut report = Report::ready(&setup.baseline.id, app.child.id(), base.functions.len());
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
            let (patch, index) = setup.diff(&base, active.as_ref().unwrap_or(&base), &next)?;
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
