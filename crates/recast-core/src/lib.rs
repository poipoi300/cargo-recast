//! Typed host and revision sources for a local, trusted Rust binary.
//!
//! Build the host once. Compare each candidate with the *accepted* program,
//! and commit that candidate only after its revision loads successfully.

mod generate;
mod includes;
mod model;
mod parse;
mod visibility;

use anyhow::{Result, ensure};
use model::{Module, Slot};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// Paths are relative to the source snapshot, including the crate root.
pub type Sources = BTreeMap<PathBuf, String>;

/// Each accepted revision retains both its code and an immutable slot table.
pub const CAPACITY: u32 = 512;

/// Generated imports and macros can be unused in a partial revision.
pub const GENERATED_LINTS: &[&str] = &["unused_imports", "unused_macros", "unused", "warnings"];

pub struct Program {
    pub host: String,
    /// Transformed out-of-line modules and item includes, at their original paths.
    pub modules: Sources,
    pub index: Index,
    root: Module,
    slots: Vec<Slot>,
}

pub struct Index {
    pub functions: Vec<String>,
    bodies: Vec<String>,
    shape: BTreeMap<PathBuf, Vec<Definition>>,
    declared: BTreeSet<String>,
    extra: BTreeMap<String, String>,
}

struct Definition {
    line: usize,
    label: String,
    syntax: String,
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
}

impl Revision {
    /// Translate a compiler error in a replacement body back to the editor.
    pub fn original(&self, file: &Path, line: usize) -> Option<(&Path, usize)> {
        let origin = self
            .locations
            .iter()
            .find(|s| s.path == file && (s.first..=s.last).contains(&line))?;
        Some((&origin.path, origin.line + line - origin.first))
    }
}

impl Program {
    /// Apply a Cargo forbid to all user code outside generated linkage.
    pub fn forbid_unsafe_code(&mut self) {
        self.root
            .lints
            .extend(quote::quote!(#[forbid(unsafe_code)]));
    }

    /// Resolve out-of-line modules from the supplied snapshot without reading disk.
    pub fn parse(entry: &Path, files: &Sources) -> Result<Self> {
        parse::parse(entry, files, true, None)
    }

    /// Index candidate files without rebuilding the initial entry point.
    pub fn candidate(entry: &Path, files: &Sources) -> Result<Self> {
        parse::parse(entry, files, false, None)
    }
}

impl Index {
    /// Keep newly added helpers in the revision rather than allocating
    /// new slots in a running host.
    pub fn candidate(&self, entry: &Path, files: &Sources) -> Result<Program> {
        parse::parse(entry, files, false, Some(self))
    }

    /// Produce one loadable revision. Returning to the host version clears its slot.
    pub fn changes(&self, accepted: &Self, next: &Program) -> Result<Revision> {
        self.compatible(accepted)?;
        self.compatible(&next.index)?;
        let helpers: BTreeSet<_> = accepted
            .extra
            .keys()
            .chain(next.index.extra.keys())
            .filter(|&name| accepted.extra.get(name) != next.index.extra.get(name))
            .cloned()
            .collect();
        // New helper functions live in a revision. Regenerate previously
        // replaced bodies when a helper changes, including indirect calls.
        let edits: Vec<_> = accepted
            .bodies
            .iter()
            .zip(&next.slots)
            .enumerate()
            .map(|(i, (old, new))| {
                (old != &new.normal || (!helpers.is_empty() && self.bodies[i] != new.normal))
                    .then_some(new)
            })
            .collect();
        let mut patch = generate::revision(&next.root, &self.bodies, &edits);
        patch.changed.extend(helpers);
        Ok(patch)
    }

    fn compatible(&self, other: &Self) -> Result<()> {
        for (path, shape) in &self.shape {
            let current = other.shape.get(path).map(Vec::as_slice).unwrap_or(&[]);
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

#[cfg(test)]
mod tests;
