//! Typed host and revision sources for a local, trusted Rust binary.
//!
//! Build the host once. Compare each candidate with the *accepted* program,
//! and commit that candidate only after its revision loads successfully.

mod generate;
mod imports;
mod includes;
mod model;
mod parse;
mod reuse;
mod visibility;

use anyhow::{Result, ensure};
use model::{ExtensionImport, Module, Slot};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

/// Paths are relative to the source snapshot, including the crate root.
pub type Sources = BTreeMap<PathBuf, String>;

/// Each accepted revision retains both its code and an immutable slot table.
pub const CAPACITY: u32 = 512;

/// Partial revisions can omit callers. Private host types become visible
/// to the revision without changing their original Debug implementations.
pub const GENERATED_LINTS: &[&str] = &[
    "missing_debug_implementations",
    "unused_imports",
    "unused_macros",
    "dead_code",
    "unused",
    "warnings",
];

pub struct Program {
    pub host: String,
    /// Transformed out-of-line modules and item includes, at their original paths.
    pub modules: Sources,
    pub index: Index,
    root: Module,
    slots: Vec<Option<Box<Slot>>>,
    extensions: Vec<ExtensionImport>,
}

#[derive(Serialize, Deserialize)]
pub struct Index {
    pub functions: Vec<String>,
    bodies: Vec<String>,
    shape: BTreeMap<PathBuf, Arc<Vec<Definition>>>,
    regions: BTreeMap<PathBuf, reuse::Region>,
    declared: BTreeSet<String>,
    extra: BTreeMap<String, String>,
    documented_extras: BTreeSet<String>,
    imports: imports::Imports,
    access: imports::Access,
    // Never introduce a method that could replace a call already compiled
    // into the resident code, for example one resolved through a trait.
    resident_names: BTreeSet<String>,
    opaque_includes: bool,
    strict_docs: bool,
}

/// Overrides relative to one immutable host. Only slots whose bodies
/// differ from that host have entries. A revert removes the entry.
#[derive(Default, Serialize, Deserialize)]
pub struct Applied {
    bodies: BTreeMap<usize, String>,
    extra: BTreeMap<String, String>,
    documented_extras: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
struct Definition {
    line: usize,
    label: String,
    syntax: String,
    documented: Vec<String>,
}

#[derive(Default)]
pub struct Revision {
    pub code: String,
    pub modules: Sources,
    pub changed: Vec<String>,
    locations: Vec<Location>,
}

struct Location {
    first: usize,
    last: usize,
    path: PathBuf,
    line: usize,
    method_check: Option<(String, String)>,
}

impl Revision {
    fn location(&self, file: &Path, line: usize) -> Option<&Location> {
        self.locations
            .iter()
            .find(|s| s.path == file && (s.first..=s.last).contains(&line))
    }

    /// A generated method reference asks rustc to check for competing traits.
    pub fn method_check(&self, file: &Path, line: usize) -> Option<&str> {
        Some(&self.location(file, line)?.method_check.as_ref()?.1)
    }

    /// A competing trait can be imported only in the caller's scope.
    pub fn competing_method(&self, note: &str) -> Option<&str> {
        let mut names = note.split(|c: char| !c.is_alphanumeric() && c != '_');
        names.find_map(|name| {
            self.locations
                .iter()
                .filter_map(|l| l.method_check.as_ref())
                .find(|(id, _)| id == name)
                .map(|(_, method)| method.as_str())
        })
    }

    /// Translate a compiler error in a replacement body back to the editor.
    pub fn original(&self, file: &Path, line: usize) -> Option<(&Path, usize)> {
        let origin = self.location(file, line)?;
        Some((&origin.path, origin.line + line - origin.first))
    }
}

impl Program {
    /// Include a Cargo-level missing_docs rule in source compatibility checks.
    pub fn require_docs(&mut self) {
        self.index.strict_docs = true;
    }

    /// Apply a Cargo forbid to all user code outside generated linkage.
    pub fn forbid_unsafe_code(&mut self) {
        self.root
            .lints
            .extend(quote::quote!(#[forbid(unsafe_code)]));
    }

    /// Resolve out-of-line modules from the supplied snapshot without reading disk.
    pub fn parse(entry: &Path, files: &Sources) -> Result<Self> {
        parse::parse(entry, files, true, None, None)
    }

    /// Index candidate files without rebuilding the initial entry point.
    pub fn candidate(entry: &Path, files: &Sources) -> Result<Self> {
        parse::parse(entry, files, false, None, None)
    }
}

impl Index {
    /// Account for every file rustc read through an include, even if the
    /// invocation was aliased, nested or assembled by another macro.
    pub fn reserve_inputs(
        &mut self,
        files: &Sources,
        resources: &BTreeSet<PathBuf>,
        incomplete: bool,
    ) {
        self.opaque_includes |= incomplete;
        for path in resources {
            if let Some(text) = files.get(path) {
                record_names(&mut self.resident_names, text);
            } else {
                self.opaque_includes = true;
            }
        }
    }

    fn fresh(&self, name: &str) -> bool {
        !self.resident_names.contains(name.trim_start_matches("r#"))
    }

    /// Keep newly added helpers in the revision rather than allocating
    /// new slots in a running host.
    pub fn candidate(&self, entry: &Path, files: &Sources) -> Result<Program> {
        parse::parse(entry, files, false, Some(self), None)
    }

    /// Reuse untouched out-of-line modules when preparing a change from
    /// the supplied active revision. The index owns the original bytes.
    pub fn candidate_reusing(
        &self,
        entry: &Path,
        active: &Self,
        files: &Sources,
    ) -> Result<Program> {
        self.candidate_since(entry, &self.applied(active), files)
    }

    /// Prepare a candidate against a saved set of changes to this host.
    pub fn candidate_since(
        &self,
        entry: &Path,
        active: &Applied,
        files: &Sources,
    ) -> Result<Program> {
        parse::parse(entry, files, false, Some(self), Some(active))
    }

    fn applied(&self, index: &Self) -> Applied {
        Applied {
            bodies: index
                .bodies
                .iter()
                .zip(&self.bodies)
                .enumerate()
                .filter(|(_, (now, original))| now != original)
                .map(|(i, (body, _))| (i, body.clone()))
                .collect(),
            extra: index.extra.clone(),
            documented_extras: index.documented_extras.clone(),
        }
    }

    /// Produce one loadable revision. Returning to the host version clears its slot.
    pub fn changes(&self, accepted: &Self, next: &Program) -> Result<Revision> {
        self.compatible(accepted)?;
        self.changes_since(&self.applied(accepted), next)
            .map(|(patch, _)| patch)
    }

    /// Return the revision and its complete set of overrides. Publish the
    /// latter only after the application acknowledges the revision.
    pub fn changes_since(&self, accepted: &Applied, next: &Program) -> Result<(Revision, Applied)> {
        self.compatible(&next.index)?;
        let helpers: BTreeSet<_> = accepted
            .extra
            .keys()
            .chain(next.index.extra.keys())
            .filter(|&name| {
                accepted.extra.get(name) != next.index.extra.get(name)
                    || ((self.strict_docs || next.index.strict_docs)
                        && accepted.documented_extras.contains(name)
                        && !next.index.documented_extras.contains(name))
            })
            .cloned()
            .collect();
        // New helper functions live in a revision. Regenerate previously
        // replaced bodies when a helper changes, including indirect calls.
        let mut edits = Vec::with_capacity(next.slots.len());
        for (i, slot) in next.slots.iter().enumerate() {
            let body = &next.index.bodies[i];
            let previous = accepted.bodies.get(&i).unwrap_or(&self.bodies[i]);
            let changed = body != previous || (!helpers.is_empty() && body != &self.bodies[i]);
            ensure!(
                !changed || slot.is_some(),
                "revision prepared against a different active snapshot"
            );
            edits.push(if changed { slot.as_deref() } else { None });
        }
        let mut patch = generate::revision(&next.root, &self.bodies, &edits, &next.extensions);
        patch.changed.extend(helpers);
        Ok((patch, self.applied(&next.index)))
    }

    fn compatible(&self, other: &Self) -> Result<()> {
        self.check_imports(other)?;
        for (path, shape) in &self.shape {
            if other
                .shape
                .get(path)
                .is_some_and(|current| Arc::ptr_eq(shape, current))
            {
                continue;
            }
            let current = other.shape.get(path).map(|d| d.as_slice()).unwrap_or(&[]);
            if self.strict_docs || other.strict_docs {
                for (old, new) in shape.iter().zip(current) {
                    if old.syntax == new.syntax
                        && let Some(name) =
                            old.documented.iter().find(|n| !new.documented.contains(n))
                    {
                        anyhow::bail!(
                            "{}:{}: rebuild required. Restore a doc comment on {name} while missing_docs is enforced",
                            path.display(),
                            new.line
                        );
                    }
                }
            }
            let mismatch = shape
                .iter()
                .zip(current)
                .position(|(a, b)| a.syntax != b.syntax)
                .unwrap_or(shape.len().min(current.len()));
            if let Some(item) = current.get(mismatch).or_else(|| shape.get(mismatch)) {
                anyhow::bail!(
                    "{}:{}: rebuild required. {} changed. Keep the host interface stable or save and relaunch explicitly.",
                    path.display(),
                    item.line,
                    item.label
                );
            }
        }
        ensure!(
            self.functions == other.functions && self.shape.len() == other.shape.len(),
            "rebuild required. The set of modules or functions changed"
        );
        Ok(())
    }
}

fn record_names(names: &mut BTreeSet<String>, text: &str) {
    // Include macro invocations and captures in format strings.
    names.extend(
        text.split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
    );
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reuse_tests;
