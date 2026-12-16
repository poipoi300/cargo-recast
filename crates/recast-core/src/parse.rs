use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote};
use syn::{Block, Ident, ImplItem, Item, Signature, Type, spanned::Spanned};

use crate::{
    Definition, Index, Program, Sources, generate,
    model::{Member, Module, Slot, Source, conditional, ordinary},
    visibility,
};

struct Builder<'a> {
    host: bool,
    files: &'a Sources,
    modules: Sources,
    slots: Vec<Slot>,
    shape: BTreeMap<PathBuf, Vec<Definition>>,
    base: Option<&'a Index>,
    declared: BTreeSet<String>,
    extra: BTreeMap<String, String>,
}

pub(super) fn parse(
    entry: &Path,
    files: &Sources,
    host: bool,
    base: Option<&Index>,
) -> Result<Program> {
    let mut builder = Builder {
        host,
        base,
        declared: BTreeSet::new(),
        extra: BTreeMap::new(),
        files,
        modules: Sources::new(),
        slots: vec![],
        shape: BTreeMap::new(),
    };
    let mut file = builder.file(entry)?;
    let mut root = builder.module(
        &mut file.items,
        entry,
        entry.parent().unwrap_or(Path::new("")),
        &[],
        false,
    )?;
    // The original binary has already passed its own lints. A generated
    // alias can be unused in a partial revision. Keep all other lints,
    // including unsafe_code when grouped with unused_imports.
    filter_generated_lints(&mut file.attrs);
    root.lints = scoped_lints(&file.attrs);
    let code = if host {
        let runtime = generate::runtime();
        quote!(#file #runtime).to_string()
    } else {
        String::new()
    };
    for (path, text) in files {
        builder.shape.entry(path.clone()).or_insert_with(|| {
            vec![Definition {
                line: 1,
                label: "A build input or another target".into(),
                syntax: text.clone(),
            }]
        });
    }
    Ok(Program {
        host: code,
        modules: builder.modules,
        index: crate::Index {
            functions: builder.slots.iter().map(|s| s.name.clone()).collect(),
            bodies: builder.slots.iter().map(|s| s.normal.clone()).collect(),
            shape: builder.shape,
            declared: builder.declared,
            extra: builder.extra,
        },
        root,
        slots: builder.slots,
    })
}

impl Builder<'_> {
    fn file(&mut self, path: &Path) -> Result<syn::File> {
        let text = self.files.get(path).with_context(|| {
            format!(
                "{}: rebuild required. A new or missing module is outside the frozen target",
                path.display()
            )
        })?;
        let file = syn::parse_file(text).map_err(|e| {
            let pos = e.span().start();
            anyhow::anyhow!("{}:{}:{}: {e}", path.display(), pos.line, pos.column + 1)
        })?;
        let attrs = &file.attrs;
        self.shape.insert(
            path.to_owned(),
            vec![Definition {
                line: 1,
                label: "Crate or module attributes".into(),
                syntax: quote!(#(#attrs)*).to_string(),
            }],
        );
        Ok(file)
    }

    fn module(
        &mut self,
        items: &mut Vec<Item>,
        file: &Path,
        dir: &Path,
        path: &[Ident],
        glob: bool,
    ) -> Result<Module> {
        ensure!(
            path.len() < 96,
            "too many nested modules in {}",
            file.display()
        );
        let mut module = Module::default();
        let filters = visibility::local_globs(items, path.is_empty());
        let mut hidden = BTreeSet::new();
        let mut loaded_modules = BTreeMap::<String, usize>::new();
        for item in items.iter_mut() {
            if test_only(item) {
                continue;
            }
            if let Item::Fn(f) = item {
                let mut parts: Vec<_> = path.iter().map(ToString::to_string).collect();
                parts.push(f.sig.ident.to_string());
                let key = parts.join("::");
                if let Some(base) = self.base
                    && !base.declared.contains(&key)
                    && ordinary(&f.attrs)
                    && f.sig.ident != "main"
                    && Slot::new(0, &f.sig, &f.block, None).is_some()
                {
                    if glob && matches!(f.vis, syn::Visibility::Inherited) {
                        hidden.insert(f.sig.ident.clone());
                    }
                    module
                        .members
                        .push(Member::Helper(self.source(file, f.span())?));
                    self.extra.insert(key, f.to_token_stream().to_string());
                    continue;
                }
                self.declared.insert(key);
            }
            let mut shape = item.clone();
            match (&mut *item, &mut shape) {
                (Item::Fn(f), Item::Fn(s))
                    if ordinary(&f.attrs) && (!path.is_empty() || f.sig.ident != "main") =>
                {
                    if self.register(&mut module, file, path, &f.sig, &mut f.block, None)? {
                        self.slots.last_mut().unwrap().lints = scoped_lints(&f.attrs);
                        s.block.stmts.clear();
                    }
                }
                (Item::Impl(imp), Item::Impl(s))
                    if imp.trait_.is_none()
                        && imp.generics.params.is_empty()
                        && imp.generics.where_clause.is_none()
                        && ordinary(&imp.attrs) =>
                {
                    for (method, copy) in imp.items.iter_mut().zip(&mut s.items) {
                        if let (ImplItem::Fn(f), ImplItem::Fn(m)) = (method, copy)
                            && ordinary(&f.attrs)
                            && self.register(
                                &mut module,
                                file,
                                path,
                                &f.sig,
                                &mut f.block,
                                Some(&imp.self_ty),
                            )?
                        {
                            let mut lints = scoped_lints(&imp.attrs);
                            lints.extend(scoped_lints(&f.attrs));
                            self.slots.last_mut().unwrap().lints = lints;
                            m.block.stmts.clear();
                        }
                    }
                }
                (Item::Mod(child), Item::Mod(copy)) => {
                    let name = child.ident.clone();
                    let stem = name.to_string();
                    let subdir = dir.join(stem.trim_start_matches("r#"));
                    if child.attrs.iter().any(|a| a.path().is_ident("path")) {
                        bail!(
                            "{}: #[path] modules require a normal Cargo build",
                            file.display()
                        );
                    }
                    let mut child_path = path.to_vec();
                    child_path.push(name.clone());
                    let filter = filters.contains(&name);
                    filter_generated_lints(&mut child.attrs);
                    let macro_use = child.attrs.iter().any(|a| a.path().is_ident("macro_use"));
                    let mut lints = scoped_lints(&child.attrs);
                    if let Some((_, contents)) = &mut child.content {
                        if !conditional(&child.attrs) {
                            let mut data =
                                self.module(contents, file, &subdir, &child_path, filter)?;
                            data.macro_use = macro_use;
                            data.lints = lints;
                            module.members.push(Member::Child(name, data));
                            copy.content = None;
                            copy.semi = Some(Default::default());
                        }
                    } else if let Some(&position) = loaded_modules.get(&stem) {
                        // Keep every declaration and gate in the original file.
                        // Both declarations refer to one file and one slot table.
                        if let Member::Child(_, previous) = &mut module.members[position] {
                            previous.macro_use |= macro_use;
                            previous.lints.extend(lints);
                        }
                    } else if let Some(source) =
                        self.module_path(&subdir, conditional(&child.attrs))?
                    {
                        let mut loaded = self.file(&source)?;
                        let mut data =
                            self.module(&mut loaded.items, &source, &subdir, &child_path, filter)?;
                        filter_generated_lints(&mut loaded.attrs);
                        lints.extend(scoped_lints(&loaded.attrs));
                        data.lints = lints;
                        data.macro_use = macro_use;
                        data.file = Some(source.clone());
                        if self.host {
                            self.modules
                                .insert(source, loaded.to_token_stream().to_string());
                        }
                        loaded_modules.insert(stem, module.members.len());
                        module.members.push(Member::Child(name, data));
                    }
                }
                (Item::Macro(m), _) if m.mac.path.is_ident("include") => {
                    if let Some(input) = crate::includes::item_path(file, &shape)
                        && let Some(contents) = self.files.get(&input)
                    {
                        // Freeze included definitions in the host. An edit needs
                        // their imports and lexical macros, never a second static.
                        let mut inner = syn::parse_file(contents)?;
                        for item in &mut inner.items {
                            if matches!(item, Item::Use(_) | Item::ExternCrate(_))
                                || matches!(item, Item::Macro(m) if m.mac.path.is_ident("macro_rules"))
                            {
                                module.members.push(Member::Use(item.to_token_stream()));
                            }
                            visibility::expose(item, &mut hidden);
                        }
                        if self.host {
                            self.modules
                                .insert(input, inner.to_token_stream().to_string());
                        }
                    }
                }
                (Item::Macro(m), _) if m.mac.path.is_ident("macro_rules") => {
                    module.members.push(Member::Use(quote!(#m)))
                }
                (Item::Use(u), _) => {
                    module.restricted_exports |= matches!(u.vis, syn::Visibility::Restricted(_));
                    module.members.push(Member::Use(quote!(#u)));
                }
                (Item::ExternCrate(e), _) => {
                    module.restricted_exports |= matches!(e.vis, syn::Visibility::Restricted(_));
                    module.members.push(Member::Use(quote!(#e)));
                }
                _ => {}
            }
            self.shape.get_mut(file).unwrap().push(Definition {
                line: item.span().start().line,
                label: label(&shape),
                syntax: shape.to_token_stream().to_string(),
            });
            if self.host || glob {
                visibility::expose(item, &mut hidden);
            }
        }
        if glob {
            module.exports = visibility::exports(&hidden);
            if self.host {
                items.push(Item::Verbatim(module.exports.clone()));
            }
        }
        if self.host {
            items.push(generate::fields(&module, &self.slots));
        }
        Ok(module)
    }

    fn module_path(&self, dir: &Path, gated: bool) -> Result<Option<PathBuf>> {
        let direct = dir.with_extension("rs");
        let nested = dir.join("mod.rs");
        match (
            self.files.contains_key(&direct),
            self.files.contains_key(&nested),
        ) {
            (true, true) => bail!(
                "both {} and {} define the module",
                direct.display(),
                nested.display()
            ),
            (false, true) => Ok(Some(nested)),
            (false, false) if gated => Ok(None),
            _ => Ok(Some(direct)),
        }
    }

    fn source(&self, file: &Path, span: Span) -> Result<Source> {
        let text = self.files[file]
            .get(span.byte_range())
            .context("could not locate source")?;
        Ok(Source {
            source: text.to_owned(),
            file: file.to_owned(),
            line: span.start().line,
            column: span.start().column,
        })
    }

    fn register(
        &mut self,
        module: &mut Module,
        file: &Path,
        path: &[Ident],
        sig: &Signature,
        block: &mut Block,
        owner: Option<&Type>,
    ) -> Result<bool> {
        let index = self.slots.len();
        let Some(mut slot) = Slot::new(index, sig, block, owner) else {
            return Ok(false);
        };
        let mut name: Vec<_> = path.iter().map(ToString::to_string).collect();
        if let Some(ty) = owner {
            name.push(ty.to_token_stream().to_string());
        }
        name.push(sig.ident.to_string());
        slot.name = name.join("::");
        slot.body = self.source(file, block.brace_token.span.join())?;
        ensure!(
            slot.body.source.starts_with('{') && slot.body.source.ends_with('}'),
            "unsupported source offsets in {}",
            file.display()
        );
        if self.host {
            block.stmts.insert(0, generate::dispatch(path, &slot));
        }
        module.members.push(Member::Function(index));
        self.slots.push(slot);
        Ok(true)
    }
}

fn filter_generated_lints(attrs: &mut Vec<syn::Attribute>) {
    attrs.retain_mut(|attr| {
        if !(attr.path().is_ident("forbid") || attr.path().is_ident("deny")) {
            return true;
        }
        let syn::Meta::List(list) = &mut attr.meta else {
            return true;
        };
        let Ok(options) = list.parse_args_with(
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        ) else {
            return true;
        };
        let keep: Vec<_> = options
            .into_iter()
            .filter(|m| {
                !crate::GENERATED_LINTS
                    .iter()
                    .any(|name| m.path().is_ident(name))
            })
            .collect();
        list.tokens = quote!(#(#keep),*);
        !keep.is_empty()
    });
}

// The registration symbol is generated separately from the user's scopes.
// Carry lint levels onto edits at their original module and function boundaries.
fn scoped_lints(attrs: &[syn::Attribute]) -> TokenStream {
    let mut lints = TokenStream::new();
    for attr in attrs {
        if ["allow", "deny", "forbid", "warn"]
            .iter()
            .any(|name| attr.path().is_ident(name))
        {
            let mut outer = attr.clone();
            outer.style = syn::AttrStyle::Outer;
            outer.to_tokens(&mut lints);
        }
    }
    lints
}

fn test_only(item: &Item) -> bool {
    let attrs = match item {
        Item::Fn(f) => &f.attrs,
        Item::Mod(m) => &m.attrs,
        Item::Use(u) => &u.attrs,
        _ => return false,
    };
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg") && a.parse_args::<Ident>().is_ok_and(|id| id == "test"))
    })
}

fn label(item: &Item) -> String {
    match item {
        Item::Struct(s) => format!("The layout or declaration of struct {}", s.ident),
        Item::Enum(s) => format!("The layout or declaration of enum {}", s.ident),
        Item::Fn(f) if f.sig.ident == "main" => {
            "The entry point main (put recurring work in a named function)".into()
        }
        Item::Fn(f) => format!("The signature or non-reloadable body of {}", f.sig.ident),
        Item::Mod(m) => format!("Module {}", m.ident),
        Item::Impl(imp) => format!(
            "The method set or a frozen signature on {}",
            imp.self_ty.to_token_stream()
        ),
        Item::Use(_) => "A module import (add local imports inside the edited function)".into(),
        Item::Const(c) => format!("Constant {}", c.ident),
        _ => "A non-reloadable item".into(),
    }
}
