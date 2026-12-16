use anyhow::{Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use serde::Deserialize;
use std::{env, ffi::OsString, path::PathBuf, process::Command};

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
    pub fn configure(&self, cmd: &mut Command) -> Result<()> {
        // cargo rustc needs a concrete package, even at a virtual workspace
        // root with exactly one default member. Resolve only on first launch.
        let implicit_target = self.bin.is_none() && self.example.is_none();
        if self.package.is_none() || implicit_target {
            let mut metadata = Command::new(cmd.get_program());
            metadata.args(["metadata", "--no-deps", "--format-version=1"]);
            self.cargo_flags(&mut metadata);
            let out = metadata.output()?;
            ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let workspace: Workspace = serde_json::from_slice(&out.stdout)?;
            let (package, binary) = workspace.target(self)?;
            if self.package.is_none() {
                cmd.arg("--package").arg(package);
            }
            if implicit_target {
                cmd.arg("--bin").arg(binary);
            }
        }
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
        if self.no_default_features {
            cmd.arg("--no-default-features");
        }
        self.cargo_flags(cmd);
        Ok(())
    }

    fn cargo_flags(&self, cmd: &mut Command) {
        for (key, enabled) in [("--locked", self.locked), ("--offline", self.offline)] {
            if enabled {
                cmd.arg(key);
            }
        }
    }
}

#[derive(Deserialize)]
struct Workspace {
    packages: Vec<Package>,
    workspace_default_members: Vec<String>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    manifest_path: PathBuf,
    default_run: Option<String>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
}

impl Workspace {
    fn target(&self, launch: &Launch) -> Result<(&str, &str)> {
        let kind = if launch.example.is_some() {
            "example"
        } else {
            "bin"
        };
        let requested = launch.bin.as_ref().or(launch.example.as_ref());
        let cwd = env::current_dir()?.canonicalize()?;
        let nearest = cwd
            .ancestors()
            .map(|dir| dir.join("Cargo.toml"))
            .find(|p| p.is_file());
        let mut member = None;
        for package in &self.packages {
            let selected = if let Some(name) = &launch.package {
                // Cargo still validates the version constraint on the
                // original package spec passed to rustc.
                let plain = name.split_once('@').map_or(name.as_str(), |(n, _)| n);
                plain == package.name || name == &package.id
            } else {
                nearest.as_ref() == Some(&package.manifest_path.canonicalize()?)
            };
            if selected {
                member = Some(&package.id);
                break;
            }
        }
        ensure!(
            launch.package.is_none() || member.is_some(),
            "No matching package. Use -p PACKAGE --{kind} NAME"
        );
        let mut matches = vec![];
        for package in &self.packages {
            let default = self.workspace_default_members.contains(&package.id);
            // Never launch a sibling application's binary by accident.
            if member.is_some_and(|id| id != &package.id)
                || (member.is_none() && requested.is_none() && !default)
            {
                continue;
            }
            let name = requested.or(package.default_run.as_ref());
            for target in &package.targets {
                if target.kind.iter().any(|k| k == kind) && name.is_none_or(|n| n == &target.name) {
                    matches.push((default, package.name.as_str(), target.name.as_str()));
                }
            }
        }
        let priority = matches.iter().map(|m| m.0).max();
        matches.retain(|m| Some(m.0) == priority);
        match matches.as_slice() {
            [(_, package, binary)] => Ok((package, binary)),
            [] => bail!("No matching {kind} target. Use -p PACKAGE --{kind} NAME"),
            _ => bail!("Several {kind} targets match. Select one with -p PACKAGE --{kind} NAME"),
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
