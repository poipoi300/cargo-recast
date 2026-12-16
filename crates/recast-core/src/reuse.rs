//! A host module's slots are contiguous in declaration order. Reusing
//! their positions lets the next edit skip parsing unchanged subtrees.
use std::{collections::BTreeMap, ops::Range, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    Index, Sources, generate,
    model::{Member, Module},
};

#[derive(Serialize, Deserialize)]
pub(super) struct Region {
    source: String,
    pub files: Vec<PathBuf>,
    pub slots: Range<usize>,
}

impl Region {
    pub fn reusable(&self, cursor: usize, base: &Index, active: &Index, next: &Sources) -> bool {
        self.slots.start == cursor
            // A revert still has to install a reset for every edited slot.
            && base.bodies.get(self.slots.clone()).is_some_and(|bodies| active.bodies.get(self.slots.clone()) == Some(bodies))
            && self.files.iter().all(|path| next.get(path) == Some(&base.regions[path].source))
    }
}

pub(super) fn regions(root: &Module, files: &Sources) -> BTreeMap<PathBuf, Region> {
    let mut scan = Scan::default();
    scan.visit(root, files);
    scan.regions
}

#[derive(Default)]
struct Scan {
    regions: BTreeMap<PathBuf, Region>,
    files: Vec<PathBuf>,
    cursor: usize,
}

impl Scan {
    fn visit(&mut self, module: &Module, sources: &Sources) {
        let first = self.files.len();
        let start = self.cursor;
        self.files.extend(module.file.iter().cloned());
        for member in &module.members {
            match member {
                Member::Function(slot) => self.cursor = slot + 1,
                Member::Child(_, child) => self.visit(child, sources),
                _ => {}
            }
        }
        // Keep lexical macros and restricted re-exports in every revision.
        if let Some(file) = &module.file
            && !generate::needs_source(module, &[])
        {
            self.regions.insert(
                file.clone(),
                Region {
                    source: sources[file].clone(),
                    files: self.files[first..].to_vec(),
                    slots: start..self.cursor,
                },
            );
        }
    }
}
