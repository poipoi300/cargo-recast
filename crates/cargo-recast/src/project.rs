//! Read only committed bytes in follow mode. A second worktree checks its
//! changes against an immutable accepted revision using a three-way merge.
use anyhow::{Context, Result, bail, ensure};
use recast_core::Sources;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::compiler::Plan;

pub struct Project {
    pub root: PathBuf,
    pub common: Option<PathBuf>,
    pub cache: PathBuf,
}

#[derive(Deserialize, Serialize)]
pub struct Target {
    pub entry: PathBuf,
    pub paths: BTreeSet<PathBuf>,
    pub branch: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Snapshot {
    pub id: String,
    pub files: Sources,
}

impl Snapshot {
    fn local(files: Sources) -> Self {
        let mut hash = DefaultHasher::new();
        files.hash(&mut hash);
        Self {
            id: format!("local-{:016x}", hash.finish()),
            files,
        }
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

impl Project {
    pub fn find(starting: bool) -> Result<Self> {
        let cwd = env::current_dir()?;
        if let Ok(top) = git(&cwd, &["rev-parse", "--show-toplevel"]) {
            let root = PathBuf::from(top);
            let common = PathBuf::from(git(
                &root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?);
            return Ok(Self {
                cache: common.join("cargo-recast"),
                root,
                common: Some(common),
            });
        }
        let mut manifests = cwd
            .ancestors()
            .filter(|dir| dir.join("Cargo.toml").is_file());
        let nearest = manifests.next().context("run this in a Cargo project")?;
        let root = if starting {
            // Cargo owns workspace membership, including nested exclusions.
            let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
                .args(["locate-project", "--workspace", "--message-format", "plain"])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Path::new(String::from_utf8(output.stdout)?.trim_end())
                .parent()
                .context("missing workspace directory")?
                .to_owned()
        } else {
            // Read-only agent commands never need to invoke Cargo. An
            // enclosing session is relevant only if it uses this manifest.
            std::iter::once(nearest)
                .chain(manifests)
                .find(|dir| {
                    crate::disk::Session::active(&dir.join("target/recast")).is_ok_and(|session| {
                        session
                            .join("inputs")
                            .join(nearest.strip_prefix(dir).unwrap())
                            .join("Cargo.toml")
                            .is_file()
                    })
                })
                .unwrap_or(nearest)
                .to_owned()
        };
        Ok(Self {
            cache: root.join("target").join("recast"),
            root,
            common: None,
        })
    }

    pub fn target(&self, plan: &Plan, branch: Option<String>) -> Result<Target> {
        // Git and Cargo report ordinary paths, while canonicalization returns
        // Windows' verbatim spelling. Compare only canonical paths.
        let root = fs::canonicalize(&self.root)?;
        let entry = fs::canonicalize(plan.root.join(&plan.entry))?
            .strip_prefix(&root)
            .context("start Recast at the workspace root")?
            .to_owned();
        let mut paths = BTreeSet::new();
        paths.insert(entry.clone());
        let package = fs::canonicalize(&plan.manifest)?;
        let workspace = fs::canonicalize(&plan.root)?;
        for dir in [workspace.strip_prefix(&root)?, package.strip_prefix(&root)?] {
            for name in [
                "Cargo.toml",
                "build.rs",
                "Cargo.lock",
                "rust-toolchain.toml",
                ".cargo/config.toml",
            ] {
                let file = dir.join(name);
                if self.root.join(&file).is_file() {
                    paths.insert(file);
                }
            }
        }
        let build = fs::canonicalize(plan.root.join("target")).unwrap_or(workspace.join("target"));
        for input in &plan.inputs {
            let actual = fs::canonicalize(input)?;
            if let Ok(relative) = actual.strip_prefix(&root)
                && !actual.starts_with(&build)
            {
                paths.insert(relative.to_owned());
            }
        }
        if branch.is_some() {
            let tracked = git(&self.root, &["ls-files", "-z"])?;
            let tracked: BTreeSet<_> = tracked.split('\0').map(Path::new).collect();
            paths.retain(|path| {
                if tracked.contains(path.as_path()) {
                    return true;
                }
                !matches!(
                    path.file_name().and_then(|s| s.to_str()),
                    Some("Cargo.lock" | "rust-toolchain.toml" | "config.toml")
                )
            });
        }
        Ok(Target {
            entry,
            paths,
            branch,
        })
    }

    pub fn freeze(&self, snapshot: &Snapshot, dir: &Path) -> Result<()> {
        for (path, expected) in &snapshot.files {
            let input = dir.join("inputs").join(path);
            let data = fs::read(self.root.join(path))?;
            ensure!(
                &encoded(&data) == expected,
                "{} changed during startup. Retry",
                path.display()
            );
            fs::create_dir_all(input.parent().unwrap())?;
            fs::write(input, data)?;
        }
        Ok(())
    }

    pub fn revision(&self, branch: &str) -> Result<String> {
        let name = format!("refs/heads/{branch}");
        git(&self.root, &["check-ref-format", &name])?;
        git(&self.root, &["rev-parse", "--verify", &name])
    }

    pub fn initial(&self, target: &Target) -> Result<Snapshot> {
        let local = self.local(target)?;
        if let Some(branch) = &target.branch {
            let id = self.revision(branch)?;
            ensure!(
                git(&self.root, &["symbolic-ref", "HEAD"])? == format!("refs/heads/{branch}"),
                "start --follow {branch} in the checkout of {branch}"
            );
            let accepted = self.committed(target, &id)?;
            ensure!(
                local.files == accepted.files,
                "start --follow {branch} with clean sources and Cargo inputs"
            );
            return Ok(accepted);
        }
        Ok(local)
    }

    pub fn local(&self, target: &Target) -> Result<Snapshot> {
        let mut files = Sources::new();
        for path in &target.paths {
            let text = fs::read(self.root.join(path)).with_context(|| {
                format!(
                    "{}: input removed or unreadable. Restore it or rebuild",
                    path.display()
                )
            })?;
            files.insert(path.clone(), encoded(&text));
        }
        Ok(Snapshot::local(files))
    }

    pub fn committed(&self, target: &Target, id: &str) -> Result<Snapshot> {
        let mut git = Command::new("git")
            .args(["cat-file", "--batch"])
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = git.stdin.take().unwrap();
        let mut output = BufReader::new(git.stdout.take().unwrap());
        let result = target
            .paths
            .iter()
            .map(|path| {
                let name = path
                    .to_str()
                    .context("source path is not UTF-8")?
                    .replace(std::path::MAIN_SEPARATOR, "/");
                ensure!(
                    !name.contains(['\n', '\r']),
                    "unsupported filename {}",
                    path.display()
                );
                writeln!(input, "{id}:{name}")?;
                let mut line = String::new();
                output.read_line(&mut line)?;
                let mut fields = line.split_ascii_whitespace();
                let len = match (fields.next(), fields.next(), fields.next()) {
                    (_, Some("blob"), Some(bytes)) => bytes.parse::<usize>()?,
                    _ => bail!("{name}: input removed or untracked in {id}. Restore it or rebuild"),
                };
                let mut bytes = vec![0; len + 1];
                output.read_exact(&mut bytes)?;
                bytes.pop();
                Ok((path.clone(), encoded(&bytes)))
            })
            .collect::<Result<Sources>>();
        drop(input);
        drop(output);
        let status = git.wait()?;
        let files = result?;
        ensure!(status.success(), "could not read revision {id}");
        Ok(Snapshot {
            id: id.into(),
            files,
        })
    }

    pub fn overlay(&self, target: &Target, active: &Snapshot) -> Result<Snapshot> {
        let local = self.local(target)?;
        if target.branch.is_none() {
            return Ok(local);
        }
        let base_id = git(&self.root, &["merge-base", &active.id, "HEAD"])?;
        if base_id == active.id {
            return Ok(local);
        }
        let base = self.committed(target, &base_id)?;
        let mut merged = Sources::new();
        for (path, agent) in local.files {
            let live = &active.files[&path];
            let common = &base.files[&path];
            let content = if common == &agent || live == &agent {
                live.to_owned()
            } else if common == live {
                agent
            } else {
                merge(&path, live, common, &agent)?
            };
            merged.insert(path, content);
        }
        Ok(Snapshot::local(merged))
    }
}

fn encoded(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut hash = DefaultHasher::new();
    bytes.hash(&mut hash);
    format!("\0binary:{:016x}", hash.finish())
}

fn merge(path: &Path, live: &str, base: &str, agent: &str) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let mut cmd = Command::new("git");
    cmd.args(["merge-file", "--stdout"]);
    for (name, value) in [("live", live), ("base", base), ("agent", agent)] {
        let path = scratch.path().join(name);
        fs::write(&path, value)?;
        cmd.arg(path);
    }
    let output = cmd.output()?;
    ensure!(
        output.status.success(),
        "{}: merge conflict with the running revision. Resolve it in your checkout and check again",
        path.display()
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A spelling of `dir` that differs from its canonical form like Git's
    /// and Cargo's paths do on Windows: a symlink on Unix, and the plain path
    /// there (canonicalization yields the verbatim form).
    pub(crate) fn alias(dir: &Path) -> PathBuf {
        #[cfg(unix)]
        {
            let link = dir.with_file_name("alias");
            std::os::unix::fs::symlink(dir, &link).unwrap();
            link
        }
        #[cfg(not(unix))]
        dir.to_owned()
    }

    #[test]
    fn target_accepts_noncanonical_cargo_and_git_paths() {
        let scratch = tempfile::tempdir().unwrap();
        let real = scratch.path().join("app");
        fs::create_dir_all(real.join("src")).unwrap();
        fs::create_dir_all(real.join("target")).unwrap();
        fs::write(real.join("target/out.rs"), "").unwrap();
        for file in ["Cargo.toml", "Cargo.lock", "src/main.rs", "src/data.txt"] {
            fs::write(real.join(file), "").unwrap();
        }
        let root = alias(&real);
        let plan: Plan = serde_json::from_value(serde_json::json!({
            "root": root, "entry": "src/main.rs", "libdir": "", "manifest": root,
            "compiler": "rustc", "arguments": [], "resources": [], "frozen": "",
            "forbid_unsafe": false, "crate_name": "app", "variables": {},
            "inputs": [root.join("src/data.txt"), root.join("target/out.rs")],
        }))
        .unwrap();
        let project = Project {
            cache: root.join("target/recast"),
            root,
            common: None,
        };
        let target = project.target(&plan, None).unwrap();
        assert_eq!(target.entry, Path::new("src/main.rs"));
        let expected = ["Cargo.lock", "Cargo.toml", "src/data.txt", "src/main.rs"];
        assert_eq!(
            target.paths,
            expected.iter().map(PathBuf::from).collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn independent_changes_merge_and_conflicts_fail() {
        let path = Path::new("menu.rs");
        assert_eq!(
            merge(path, "a\n2\n3\n", "1\n2\n3\n", "1\n2\nb\n").unwrap(),
            "a\n2\nb\n"
        );
        assert!(
            merge(path, "a\n", "base\n", "b\n")
                .unwrap_err()
                .to_string()
                .contains("menu.rs")
        );
    }
}
