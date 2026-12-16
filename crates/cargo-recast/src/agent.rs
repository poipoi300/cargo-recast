use anyhow::{Context, Result, ensure};
use recast_core::Program;
use std::{
    fs,
    io::Write,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crate::{
    cli::{Output, Preview},
    compiler, disk,
    project::Project,
    report::Report,
    runtime::App,
    watch,
};

pub fn check(project: &Project, dir: &Path, format: &Output) -> Result<bool> {
    let start = Instant::now();
    let (setup, accepted, mut report) = match watch::accepted(dir) {
        Ok(snapshot) => snapshot,
        Err(e) => {
            let mut latest: Report = disk::read(&dir.join("status.json"))?;
            if latest.settled() {
                return Err(e);
            }
            if latest.status == "activating" {
                latest.status = "busy".into();
                latest.error = Some("Activation in progress".into());
                latest.suggestion = Some("Retry the check after the application responds.".into());
            }
            return latest.print(format.json);
        }
    };
    report.begin("checkout");
    let mut attempt = || {
        let next = project.overlay(&setup.target, &accepted)?;
        report.attempted.clone_from(&next.id);
        let mut base = Program::candidate(&setup.target.entry, &setup.baseline.files)?;
        setup.reserve_inputs(&mut base.index);
        let previous = base.index.candidate(&setup.target.entry, &accepted.files)?;
        let (patch, _) = setup.diff(&base.index, &previous.index, &next)?;
        report.record(&patch);
        if !patch.changed.is_empty() {
            let scratch = tempfile::tempdir_in(dir)?;
            setup.plan.compile_edit(
                scratch.path(),
                "check",
                &compiler::library(dir, "recast_resident"),
                &patch,
            )?;
        }
        Ok("checked")
    };
    let result = attempt();
    report.finish(start, result);
    report.print(format.json)
}

pub fn preview(project: &Project, dir: &Path, args: &Preview) -> Result<bool> {
    let (setup, accepted, _) = watch::accepted(dir)?;
    let next = project.overlay(&setup.target, &accepted)?;
    let mut base = Program::candidate(&setup.target.entry, &setup.baseline.files)?;
    setup.reserve_inputs(&mut base.index);
    // A new child starts at the host's original table. Reproduce exactly
    // the chosen revision, regardless of updates arriving during this run.
    let (patch, _) = setup.diff(&base.index, &base.index, &next)?;
    let scratch = tempfile::Builder::new()
        .prefix("preview-")
        .tempdir_in(dir.join("requests"))?;
    let folder = scratch.path();
    if !patch.changed.is_empty() {
        setup.plan.compile_edit(
            folder,
            "preview",
            &compiler::library(dir, "recast_resident"),
            &patch,
        )?;
    }
    if args.from_live {
        fs::write(folder.join("request"), b"")?;
        let start = Instant::now();
        while !folder.join("state").is_file() {
            ensure!(
                start.elapsed() < Duration::from_secs(3),
                "no checkpoint. The app must call recast_state::Session::offer in its update loop"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let now: Report = disk::read(&dir.join("status.json"))?;
        ensure!(
            now.running == accepted.id && now.settled(),
            "the running revision changed during capture. Retry preview"
        );
    }
    eprintln!("recast: preview {} based on {}", next.id, accepted.id);
    let mut app = App::start(&setup.plan, dir, &args.args, Some(folder))?;
    if let Some(limit) = args.timeout_ms {
        let start = Instant::now();
        let timeout = Duration::from_millis(limit.get());
        loop {
            if let Some(status) = app.child.try_wait()? {
                return Ok(status.success());
            }
            ensure!(
                start.elapsed() < timeout,
                "preview timed out after {limit} ms"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(app.child.wait()?.success())
}

const INSTRUCTIONS: &str = include_str!("../instructions.md");

pub fn init(path: &Path) -> Result<bool> {
    let old = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    if !old.contains("<!-- cargo-recast -->") {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .context("open AGENTS.md")?;
        if !old.is_empty() {
            writeln!(file)?;
        }
        file.write_all(INSTRUCTIONS.as_bytes())?;
    }
    println!("Recast instructions ready in {}", path.display());
    Ok(true)
}
