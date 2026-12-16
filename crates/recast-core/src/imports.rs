//! Normalize private, named crate-local imports so rustfmt can regroup them.
//! A new trait import can silently change method lookup in resident code.
//! Only new bindings for known free functions are eligible.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use syn::{Ident, Item, ItemUse, UseTree, Visibility, spanned::Spanned};

use crate::Index;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Binding {
    pub target: String,
    name: String,
    scope: String,
    file: PathBuf,
    line: usize,
}

pub(crate) type Imports = BTreeMap<String, Binding>;

// Rust's raw prefix affects spelling, never the identity of the binding.
fn symbol(id: &Ident) -> String {
    id.to_string().trim_start_matches("r#").to_owned()
}

fn scope(path: &[Ident]) -> String {
    path.iter().map(|id| format!("{}::", symbol(id))).collect()
}

// Collect visibility before the host exposes private definitions. A module
// key ends in ::, keeping it distinct from a function with the same name.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Access(BTreeMap<String, String>);

impl Access {
    pub fn inherit(&mut self, imports: &mut Imports, base: &Index, path: &[Ident]) {
        let prefix = scope(path);
        fn copy<T: Clone>(from: &BTreeMap<String, T>, to: &mut BTreeMap<String, T>, prefix: &str) {
            for (key, value) in from
                .range(prefix.to_owned()..)
                .take_while(|(key, _)| key.starts_with(prefix))
            {
                // The parent records the module's own visibility. Reuse
                // only its contents, even if the declaration just changed.
                if key != prefix {
                    to.insert(key.clone(), value.clone());
                }
            }
        }
        copy(&base.access.0, &mut self.0, &prefix);
        copy(&base.imports, imports, &prefix);
    }

    pub fn record(&mut self, path: &[Ident], items: &[Item]) {
        let prefix = scope(path);
        let mut types = BTreeSet::new();
        let mut functions = vec![];
        let mut opaque = false;
        for item in items {
            let name = match item {
                Item::Mod(m) => {
                    if !crate::model::conditional(&m.attrs)
                        && let Some(depth) = crate::visibility::scope_depth(path, &m.vis)
                    {
                        self.0.insert(
                            format!("{prefix}{}::", symbol(&m.ident)),
                            scope(&path[..depth]),
                        );
                    }
                    &m.ident
                }
                Item::Fn(f) if crate::model::ordinary(&f.attrs) => {
                    functions.push(f);
                    continue;
                }
                Item::Trait(t) => &t.ident,
                Item::TraitAlias(t) => &t.ident,
                Item::Type(t) => &t.ident,
                Item::Enum(t) => &t.ident,
                Item::Struct(t) => &t.ident,
                Item::Union(t) => &t.ident,
                Item::Use(u) => {
                    let mut names = vec![];
                    opaque |= flatten(&u.tree, "", &mut names).is_none();
                    types.extend(names.into_iter().map(|(_, name)| name));
                    continue;
                }
                Item::Macro(m) if m.ident.is_none() => {
                    opaque = true;
                    continue;
                }
                _ => continue,
            };
            types.insert(symbol(name));
        }
        // A glob or item macro can introduce a trait under the same name
        // as the function. A local import in the edited body is still safe.
        if !opaque {
            for f in functions {
                let name = symbol(&f.sig.ident);
                if !types.contains(&name)
                    && let Some(depth) = crate::visibility::scope_depth(path, &f.vis)
                {
                    self.0
                        .insert(format!("{prefix}{name}"), scope(&path[..depth]));
                }
            }
        }
    }

    fn allows(&self, binding: &Binding) -> bool {
        let target = &binding.target;
        let visible = |key: &str| {
            self.0
                .get(key)
                .is_some_and(|scope| binding.scope.starts_with(scope))
        };
        visible(target)
            && target
                .match_indices("::")
                .all(|(i, _)| visible(&target[..i + 2]))
    }
}

pub(crate) fn named(item: &ItemUse, module: &[Ident], file: &Path) -> Option<Imports> {
    if item.leading_colon.is_some()
        || !item.attrs.is_empty()
        || !matches!(item.vis, Visibility::Inherited)
    {
        return None;
    }
    let UseTree::Path(root) = &item.tree else {
        return None;
    };
    if root.ident != "crate" {
        return None;
    }
    let scope = scope(module);
    let mut names = vec![];
    flatten(&root.tree, "", &mut names)?;
    let mut entries = Imports::new();
    for (target, name) in names {
        // Two namespaces can import the same spelling from distinct paths.
        let key = format!("{scope}use {target} as {name}");
        let binding = Binding {
            target,
            name,
            scope: scope.clone(),
            file: file.to_owned(),
            line: item.span().start().line,
        };
        if entries.insert(key, binding).is_some() {
            return None;
        }
    }
    Some(entries)
}

fn flatten(tree: &UseTree, prefix: &str, names: &mut Vec<(String, String)>) -> Option<()> {
    match tree {
        UseTree::Group(group) => {
            for item in &group.items {
                flatten(item, prefix, names)?;
            }
        }
        UseTree::Path(path) => flatten(
            &path.tree,
            &format!("{prefix}{}::", symbol(&path.ident)),
            names,
        )?,
        UseTree::Name(n) if n.ident == "self" => {
            let target = prefix.strip_suffix("::")?;
            names.push((target.to_owned(), target.rsplit("::").next()?.to_owned()));
        }
        UseTree::Name(n) => names.push((format!("{prefix}{}", symbol(&n.ident)), symbol(&n.ident))),
        UseTree::Rename(r) if r.ident != "self" && r.rename != "_" => {
            names.push((format!("{prefix}{}", symbol(&r.ident)), symbol(&r.rename)))
        }
        _ => return None,
    }
    Some(())
}

impl Index {
    pub(super) fn check_imports(&self, other: &Self) -> Result<()> {
        for (key, old) in &self.imports {
            ensure!(
                other.imports.contains_key(key),
                "{}:{}: rebuild required. The original module import {} changed",
                old.file.display(),
                old.line,
                old.name
            );
        }
        for (key, new) in &other.imports {
            if self.imports.contains_key(key) {
                continue;
            }
            ensure!(
                !self.opaque_includes && self.fresh(&new.name) && other.access.allows(new),
                "{}:{}: rebuild required. The module import {} must bind a fresh name to a visible crate-local function with no same-named type or trait",
                new.file.display(),
                new.line,
                new.name
            );
        }
        Ok(())
    }
}
