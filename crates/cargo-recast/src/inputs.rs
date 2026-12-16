//! Use Cargo artifacts and rustc dependency metadata so the watched set is
//! exactly the compiled graph, including embedded files and local libraries.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::compiler::Plan;

pub fn capture(cargo: &mut Command, dir: &Path, project: &Path) -> Result<Plan> {
    let out = cargo
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()?;
    ensure!(
        out.status.success(),
        "Cargo could not prepare this target. See the diagnostic above"
    );
    let mut plan: Plan = crate::disk::read(&dir.join("compiler.json"))
        .context("Cargo didn't select a Rust binary. Use --bin NAME")?;
    // Only the binary's own depfile contains resources needed by the
    // generated crates. Dependency source trees stay outside the mirror.
    plan.frozen = dir.join("inputs");
    for path in &plan.inputs {
        if let Ok(relative) = path.canonicalize()?.strip_prefix(project) {
            plan.resources.insert(relative.to_owned());
        }
    }
    let mut paths = BTreeSet::new();
    let mut generated = BTreeSet::new();
    for line in out.stdout.split(|c| *c == b'\n') {
        let Ok(msg) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        match msg["reason"].as_str() {
            Some("build-script-executed") => {
                let Some(out_dir) = msg["out_dir"].as_str() else {
                    continue;
                };
                generated.insert(PathBuf::from(out_dir));
                if Some(out_dir) != plan.variables.get("OUT_DIR").map(String::as_str) {
                    continue;
                }
                for pair in msg["env"].as_array().into_iter().flatten() {
                    if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
                        plan.variables.insert(k.into(), v.into());
                    }
                }
            }
            Some("compiler-artifact") => {
                let Some(manifest) = msg["manifest_path"].as_str().map(Path::new) else {
                    continue;
                };
                let local = manifest.starts_with(project);
                if local {
                    plan.inputs.insert(manifest.to_owned());
                }
                for name in msg["filenames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    let file = Path::new(name);
                    if let Some(parent) = file.parent() {
                        paths.insert(parent.to_path_buf());
                    }
                    if local && let Some(records) = depfile(file) {
                        plan.inputs.extend(dependencies(
                            &records,
                            &plan.root,
                            &mut BTreeMap::new(),
                        )?);
                    }
                }
            }
            _ => {}
        }
    }
    // OUT_DIR is an output even when Cargo puts generated files inside a
    // custom in-tree build directory. Git only owns the original inputs.
    plan.inputs
        .retain(|path| !generated.iter().any(|dir| path.starts_with(dir)));
    // Newer Cargo versions may use separate output directories for each
    // crate and pass only --extern for direct dependencies. The generated
    // boot and edit crates also need to resolve all transitive dependencies.
    for args in plan.arguments.windows(2) {
        if args[0] == "--extern"
            && let Some((_, path)) = args[1].split_once('=')
            && Path::new(path).is_absolute()
            && let Some(parent) = Path::new(path).parent()
            && Path::new(path).is_file()
        {
            paths.insert(parent.to_path_buf());
        }
    }
    for path in paths {
        plan.arguments.push("-L".into());
        plan.arguments
            .push(format!("dependency={}", path.display()));
    }
    Ok(plan)
}

fn depfile(artifact: &Path) -> Option<PathBuf> {
    let stem = artifact.file_stem()?.to_str()?;
    let parent = artifact.parent()?;
    [stem.strip_prefix("lib"), Some(stem)]
        .into_iter()
        .flatten()
        .map(|name| parent.join(format!("{name}.d")))
        .find(|path| path.is_file())
}

pub fn dependencies(
    depfile: &Path,
    cwd: &Path,
    vars: &mut BTreeMap<String, String>,
) -> Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    let records = fs::read_to_string(depfile)?;
    for line in records.lines() {
        if let Some(name) = line
            .strip_prefix("# env-dep:")
            .and_then(|s| s.split_once('=').map(|(k, _)| k))
        {
            if let Ok(value) = std::env::var(name) {
                vars.insert(name.to_owned(), value);
            }
        } else if !line.starts_with('#')
            && let Some(source) = line.strip_suffix(':')
        {
            let path = cwd.join(source.replace("\\ ", " "));
            if path.is_file() {
                paths.insert(path);
            }
        }
    }
    Ok(paths)
}
