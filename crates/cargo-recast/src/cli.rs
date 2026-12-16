use clap::{Args, Parser, Subcommand};
use std::{ffi::OsString, process::Command};

/// Apply changes to a running Rust binary without clearing its state.
#[derive(Parser)]
#[command(name = "cargo recast", bin_name = "cargo recast", version)]
pub struct Cli {
    #[command(subcommand)]
    pub action: Option<Action>,
    #[command(flatten)]
    pub launch: Launch,
}

#[derive(Subcommand)]
pub enum Action {
    /// Show the last result, including the accepted and failed revisions.
    Status(Output),
    /// Compile this checkout's changes without starting or updating the app.
    Check(Output),
    /// Run this checkout against an isolated copy of the warm application.
    Preview(Preview),
    /// Add the fast check and state rules to this project's AGENTS.md.
    Init,
}

#[derive(Args)]
pub struct Output {
    /// Emit one bounded, machine-readable result.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct Preview {
    /// Request an app-provided checkpoint from the running instance.
    #[arg(long)]
    pub from_live: bool,
    /// Stop a preview that is still running after this many milliseconds.
    #[arg(long)]
    pub timeout_ms: Option<std::num::NonZeroU64>,
    #[arg(last = true)]
    pub args: Vec<OsString>,
}

#[derive(Args)]
pub struct Launch {
    /// Follow completed commits to this local Git branch instead of file saves.
    #[arg(long, value_name = "BRANCH")]
    pub follow: Option<String>,
    /// Select a Cargo package.
    #[arg(short = 'p', long)]
    package: Option<String>,
    /// Select a binary.
    #[arg(long, conflicts_with = "example")]
    bin: Option<String>,
    /// Select an example binary.
    #[arg(long)]
    example: Option<String>,
    /// Cargo features for the initial build.
    #[arg(short = 'F', long)]
    features: Option<String>,
    #[arg(long)]
    no_default_features: bool,
    #[arg(long)]
    locked: bool,
    #[arg(long)]
    offline: bool,
    /// Pass arguments to the running binary after --.
    #[arg(last = true)]
    pub args: Vec<OsString>,
}

impl Launch {
    pub fn configure(&self, cmd: &mut Command) {
        for (key, value) in [
            ("--package", &self.package),
            ("--bin", &self.bin),
            ("--example", &self.example),
            ("--features", &self.features),
        ] {
            if let Some(v) = value {
                cmd.arg(key).arg(v);
            }
        }
        for (key, enabled) in [
            ("--no-default-features", self.no_default_features),
            ("--locked", self.locked),
            ("--offline", self.offline),
        ] {
            if enabled {
                cmd.arg(key);
            }
        }
    }
}

impl Cli {
    pub fn read() -> Self {
        let mut args: Vec<_> = std::env::args_os().collect();
        if args.get(1).is_some_and(|s| s == "recast") {
            args.remove(1);
        }
        Self::parse_from(args)
    }
}
