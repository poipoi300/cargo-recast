mod agent;
mod cli;
mod compiler;
mod disk;
mod events;
mod inputs;
mod project;
mod report;
mod runtime;
mod watch;

use anyhow::Result;
use cli::{Action, Cli};
use disk::Session;
use report::Report;
use std::process::ExitCode;

fn dispatch(cli: Cli) -> Result<bool> {
    let project = project::Project::find(cli.action.is_none())?;
    let active = || Session::active(&project.cache);
    match cli.action {
        None => watch::run(project, cli.launch),
        Some(Action::Status(output)) => {
            let report: Report = disk::read(&active()?.join("status.json"))?;
            report.print(output.json)
        }
        Some(Action::Check(output)) => agent::check(&project, &active()?, &output),
        Some(Action::Preview(args)) => agent::preview(&project, &active()?, &args),
        Some(Action::Init) => agent::init(&project.root.join("AGENTS.md")),
    }
}

fn run() -> Result<bool> {
    if let Some(ok) = runtime::run()? {
        return Ok(ok);
    }
    if let Some(ok) = compiler::wrapper()? {
        return Ok(ok);
    }
    let cli = Cli::read();
    let json = matches!(&cli.action,Some(Action::Check(o)|Action::Status(o)) if o.json);
    match dispatch(cli) {
        Err(error) if json => {
            let message = disk::bounded(&format!("{error:#}"), 1024);
            println!(
                "{}",
                serde_json::json!({"status":"unavailable","error":message})
            );
            Ok(false)
        }
        result => result,
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("recast: {}", disk::bounded(&format!("{e:#}"), 2048));
            ExitCode::FAILURE
        }
    }
}
