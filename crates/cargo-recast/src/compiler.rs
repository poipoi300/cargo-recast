//! Cargo selects dependencies once. Subsequent builds call only that exact compiler.
use anyhow::{Context, Result, bail, ensure};
use recast_core::{Program, Revision, Sources};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::{cli::Launch, disk};

const CAPTURE: &str = "_CARGO_RECAST_CAPTURE";
const MARK: &str = "--cfg=recast_capture";

#[derive(Deserialize, Serialize)]
pub struct Plan {
    pub root: PathBuf,
    pub entry: PathBuf,
    pub libdir: PathBuf,
    pub manifest: PathBuf,
    compiler: PathBuf,
    pub(super) arguments: Vec<String>,
    pub inputs: BTreeSet<PathBuf>,
    pub(super) resources: BTreeSet<PathBuf>,
    #[serde(default)]
    pub(super) incomplete_inputs: bool,
    pub(super) frozen: PathBuf,
    pub(super) forbid_unsafe: bool,
    crate_name: String,
    pub(super) variables: BTreeMap<String, String>,
}

impl Plan {
    pub fn prepare(options: &Launch, dir: &Path, project: &Path) -> Result<Self> {
        ensure!(
            env::var_os("RUSTC_WORKSPACE_WRAPPER").is_none_or(|v| v.is_empty()),
            "a RUSTC_WORKSPACE_WRAPPER is already active. Run Recast without that wrapper"
        );
        let path = dir.join("compiler.json");
        let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cargo
            .arg("rustc")
            .arg("--quiet")
            .arg("--message-format=json-render-diagnostics");
        options.configure(&mut cargo)?;
        cargo
            .args(["--", MARK, "--print=cfg"])
            .env("RUSTC_WORKSPACE_WRAPPER", env::current_exe()?)
            .env(CAPTURE, &path);
        crate::inputs::capture(&mut cargo, dir, project)
    }

    pub fn compile_host(&self, dir: &Path, model: &Program) -> Result<()> {
        let host = self.compile(
            dir,
            &model.host,
            Some(&model.modules),
            "recast_resident",
            None,
        )?;
        // Keep unsafe linkage attributes out of applications that forbid them.
        let entry = r#"#![doc(hidden)]
        #[allow(unsafe_code)] #[unsafe(no_mangle)] pub extern "C" fn recast_start()->bool {
            ::std::panic::catch_unwind(::recast_resident::__recast_entry).unwrap_or(false)
        }"#;
        self.compile(dir, entry, None, "recast_boot", Some((&host, None)))?;
        Ok(())
    }

    pub fn compile_edit(
        &self,
        dir: &Path,
        name: &str,
        host: &Path,
        change: &Revision,
    ) -> Result<PathBuf> {
        self.compile(
            dir,
            &change.code,
            Some(&change.modules),
            name,
            Some((host, Some(change))),
        )
    }

    fn compile(
        &self,
        dir: &Path,
        source: &str,
        modules: Option<&Sources>,
        name: &str,
        edit: Option<(&Path, Option<&Revision>)>,
    ) -> Result<PathBuf> {
        let scratch = tempfile::tempdir_in(dir)?;
        let tree = scratch.path();
        let src = tree.join(&self.entry);
        let output = library(dir, name);
        fs::create_dir_all(src.parent().unwrap())?;
        fs::write(&src, source)?;
        if let Some(modules) = modules {
            // Preserve rustc's own macro expansion paths, including calls
            // in doc attributes and macro_rules! invoked in other modules.
            for (path, code) in modules {
                let file = tree.join(path);
                fs::create_dir_all(file.parent().unwrap())?;
                fs::write(file, code)?;
            }
            for path in &self.resources {
                let file = tree.join(path);
                fs::create_dir_all(file.parent().unwrap())?;
                fs::hard_link(self.frozen.join(path), file)?;
            }
        }
        let mut cmd = Command::new(&self.compiler);
        cmd.current_dir(&self.root)
            .envs(&self.variables)
            .args(&self.arguments)
            .args([
                "--crate-name",
                if modules.is_some() {
                    &self.crate_name
                } else {
                    name
                },
                "--error-format=json",
                "-Cprefer-dynamic",
                "-Cdebuginfo=0",
                "-Awarnings",
            ])
            .arg(format!("-Cmetadata={name}"))
            .arg(format!("--remap-path-prefix={}=", tree.display()))
            .arg(&src)
            .arg("-o")
            .arg(&output)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some((host, _)) = edit {
            cmd.arg("--crate-type=cdylib")
                .arg("--extern")
                .arg(format!("recast_resident={}", host.display()));
        } else {
            cmd.arg("--crate-type=dylib");
        }
        let mut child = cmd
            .spawn()
            .context("launch the compiler selected by Cargo")?;
        let mut errors = vec![];
        for line in BufReader::new(child.stderr.take().unwrap()).lines() {
            let line = line?;
            if errors.len() < 4
                && let Some(message) = diagnostic(&line, edit.and_then(|(_, p)| p))
            {
                errors.push(message);
            }
        }
        let status = child.wait()?;
        if !status.success() {
            let _ = fs::remove_file(&output);
            if errors.is_empty() {
                bail!("compiler exited with {status}");
            }
            bail!("{}", errors.join("\n"));
        }
        Ok(output)
    }
}

pub fn library(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!(
        "{}{name}{}",
        env::consts::DLL_PREFIX,
        env::consts::DLL_SUFFIX
    ))
}

fn diagnostic(line: &str, patch: Option<&Revision>) -> Option<String> {
    let Ok(data) = serde_json::from_str::<Value>(line) else {
        return Some(disk::bounded(line, 300));
    };
    let message = data.get("message")?.as_str()?;
    if data["level"] != "error" || message.starts_with("aborting due to") {
        return None;
    }
    let mut output = String::new();
    if let Some(label) = data["spans"]
        .as_array()?
        .iter()
        .find(|s| s["is_primary"] == true)
    {
        let line = label["line_start"].as_u64()? as usize;
        let path = Path::new(label["file_name"].as_str()?);
        let (file, number) = patch
            .and_then(|p| p.original(path, line))
            .unwrap_or((path, line));
        if data["code"]["code"] == "E0034"
            && let Some(patch) = patch
            && let Some(name) = patch.method_check(path, line).or_else(|| {
                data["children"]
                    .as_array()?
                    .iter()
                    .find_map(|note| patch.competing_method(note["message"].as_str()?))
            })
        {
            return Some(format!(
                "{}:{number}: rebuild required. The method name {name} conflicts with a trait already implemented by this type",
                file.display()
            ));
        }
        output.push_str(&format!(
            "{}:{}:{}: ",
            file.display(),
            number,
            label["column_start"]
        ));
    }
    if let Some(code) = data["code"]["code"].as_str() {
        output.push_str(&format!("{code} "));
    }
    output.push_str(message);
    for hint in data["children"].as_array().into_iter().flatten() {
        if hint["level"] == "help"
            && let Some(text) = hint["message"].as_str()
        {
            output.push_str(&format!(". {text}"));
            break;
        }
    }
    Some(disk::bounded(&output, 450))
}

/// Called by Cargo only inside the preparation step. Dependencies still go
/// through the configured compiler and any outer compiler cache.
pub fn wrapper() -> Result<Option<bool>> {
    let Some(path) = env::var_os(CAPTURE) else {
        return Ok(None);
    };
    let mut args = env::args().skip(1);
    let compiler = PathBuf::from(args.next().context("wrapper missing rustc")?);
    let args: Vec<_> = args.collect();
    if !args.iter().any(|v| v == MARK) {
        return Ok(Some(Command::new(compiler).args(args).status()?.success()));
    }
    let name = args
        .windows(2)
        .find(|a| a[0] == "--crate-name")
        .map(|pair| pair[1].clone())
        .context("missing crate name")?;
    let (arguments, entry) = arguments(args)?;
    let mut variables = env::vars()
        .filter(|(k, _)| {
            k.starts_with("CARGO_PKG_")
                || matches!(
                    k.as_str(),
                    "OUT_DIR"
                        | "CARGO_MANIFEST_DIR"
                        | "CARGO_MANIFEST_PATH"
                        | "CARGO_CRATE_NAME"
                        | "CARGO_BIN_NAME"
                )
        })
        .collect();
    let libdir = Command::new(&compiler)
        .args(["--print", "target-libdir"])
        .output()?;
    ensure!(
        libdir.status.success(),
        "rustc could not locate the target runtime"
    );
    let root = env::current_dir()?;
    let deps = Path::new(&path).with_extension("d");
    let status = Command::new(&compiler)
        .args(&arguments)
        .arg(&entry)
        .args([
            "--crate-name",
            &name,
            "--crate-type=bin",
            "--error-format=short",
        ])
        .arg(format!(
            "--emit=dep-info={},metadata={}",
            deps.display(),
            deps.with_extension("rmeta").display()
        ))
        .status()?;
    ensure!(
        status.success(),
        "the original Cargo target did not type-check"
    );
    let inputs = crate::inputs::dependencies(&deps, &root, &mut variables)?;
    fs::remove_file(&deps)?;
    fs::remove_file(deps.with_extension("rmeta"))?;
    let (arguments, forbid_unsafe) = generated_arguments(arguments);
    let plan = Plan {
        inputs,
        crate_name: name,
        forbid_unsafe,
        resources: BTreeSet::new(),
        incomplete_inputs: false,
        frozen: PathBuf::new(),
        root,
        entry,
        arguments,
        compiler,
        variables,
        manifest: env::var("CARGO_MANIFEST_DIR")?.into(),
        libdir: String::from_utf8(libdir.stdout)?.trim().into(),
    };
    disk::write(Path::new(&path), &plan)?;
    Ok(Some(true))
}

// Apply these exceptions only after checking the unmodified crate. Keep
// Cargo's unsafe_code forbid on all application scopes while allowing the
// two generated entry points to export their symbols.
fn generated_arguments(args: Vec<String>) -> (Vec<String>, bool) {
    let mut forbid_unsafe = false;
    let mut keep = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let Some(flag) = ["--forbid", "--deny", "-F", "-D"]
            .into_iter()
            .find(|flag| arg.starts_with(flag))
        else {
            keep.push(arg);
            continue;
        };
        let mut value = arg[flag.len()..].trim_start_matches('=').to_owned();
        if value.is_empty() {
            value = iter.next().unwrap_or_default();
        }
        let name = value.replace('-', "_");
        if recast_core::GENERATED_LINTS.contains(&name.as_str()) {
            continue;
        }
        if name == "unsafe_code" && matches!(flag, "--forbid" | "-F") {
            forbid_unsafe = true;
            keep.push("--deny=unsafe_code".into());
        } else {
            keep.extend([flag.to_owned(), value]);
        }
    }
    (keep, forbid_unsafe)
}

fn arguments(args: Vec<String>) -> Result<(Vec<String>, PathBuf)> {
    let mut keep = Vec::new();
    let mut source = None;
    let mut binary = false;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--crate-type" => binary = it.next().as_deref() == Some("bin"),
            "--crate-name" | "--out-dir" => {
                it.next();
            }
            "-C" => {
                let flag = it.next().context("expected option after -C")?;
                if !matches!(
                    flag.split('=').next(),
                    Some(
                        "metadata"
                            | "extra-filename"
                            | "debuginfo"
                            | "incremental"
                            | "instrument-coverage"
                            | "split-debuginfo"
                    )
                ) {
                    keep.extend([arg, flag]);
                }
            }
            "--target" => bail!("Recast requires a native host. Remove the explicit build target"),
            MARK | "--print=cfg" => {}
            _ if ["--json=", "--emit=", "--error-format="]
                .iter()
                .any(|p| arg.starts_with(p)) => {}
            _ if !arg.starts_with('-') && arg.ends_with(".rs") => source = Some(PathBuf::from(arg)),
            _ => keep.push(arg),
        }
    }
    ensure!(binary, "select a binary target with --bin NAME");
    Ok((
        keep,
        source.context("could not find crate root in rustc arguments")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retains_cargo_dependencies_but_owns_outputs() {
        let args = "--edition=2024 --crate-type bin a.rs --crate-name a --json=artifacts --emit=link --out-dir /tmp -C extra-filename=-1 -C metadata=2 -C link-arg=foo --extern x=file.rlib";
        let (values, path) =
            arguments(args.split_whitespace().map(str::to_owned).collect()).unwrap();
        assert_eq!(path, Path::new("a.rs"));
        assert_eq!(
            values,
            [
                "--edition=2024",
                "-C",
                "link-arg=foo",
                "--extern",
                "x=file.rlib"
            ]
        );
        for bad in [
            "--crate-type lib a.rs",
            "--crate-type bin",
            "--target win",
            "-C",
        ] {
            assert!(arguments(bad.split_whitespace().map(str::to_owned).collect()).is_err());
        }
    }
}
