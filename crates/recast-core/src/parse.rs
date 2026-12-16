use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote};
use syn::{Block, Ident, ImplItem, Item, Signature, Type, spanned::Spanned};

use crate::{
    Applied, Definition, Index, Program, Sources, generate, imports,
    model::{
        Extension, ExtensionImport, Member, Module, Slot, Source, conditional, ordinary, stateless,
    },
    visibility,
};

struct Builder<'a> {
    host: bool,
    files: &'a Sources,
    modules: Sources,
    slots: Vec<Option<Box<Slot>>>,
    shape: BTreeMap<PathBuf, Arc<Vec<Definition>>>,
    base: Option<&'a Index>,
    active: Option<&'a Applied>,
    declared: BTreeSet<String>,
    extra: BTreeMap<String, String>,
    documented_extras: BTreeSet<String>,
    imports: imports::Imports,
    access: imports::Access,
    resident_names: BTreeSet<String>,
    strict_docs: bool,
    extensions: Vec<ExtensionImport>,
}

pub(super) fn parse(
    entry: &Path,
    files: &Sources,
    host: bool,
    base: Option<&Index>,
    active: Option<&Applied>,
) -> Result<Program> {
    let mut builder = Builder {
        host,
        base,
        active,
        declared: BTreeSet::new(),
        extra: BTreeMap::new(),
        documented_extras: BTreeSet::new(),
        imports: imports::Imports::new(),
        access: imports::Access::default(),
        resident_names: BTreeSet::new(),
        strict_docs: false,
        extensions: vec![],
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
        // This private dylib exposes otherwise private items to our edit
        // crates. Only the unmodified app declares the public API.
        quote!(#![doc(hidden)] #file #runtime).to_string()
    } else {
        String::new()
    };
    for (path, text) in files {
        builder.shape.entry(path.clone()).or_insert_with(|| {
            Arc::new(vec![Definition {
                line: 1,
                label: "A build input or another target".into(),
                syntax: text.clone(),
                documented: vec![],
            }])
        });
    }
    let (functions, bodies) = builder
        .slots
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            if let Some(slot) = slot {
                (slot.name.clone(), slot.normal.clone())
            } else {
                let base = base.expect("only a host slot can be reused");
                (base.functions[i].clone(), base.bodies[i].clone())
            }
        })
        .unzip();
    Ok(Program {
        host: code,
        modules: builder.modules,
        index: crate::Index {
            functions,
            bodies,
            regions: if host {
                crate::reuse::regions(&root, files)
            } else {
                BTreeMap::new()
            },
            shape: builder.shape,
            declared: builder.declared,
            extra: builder.extra,
            documented_extras: builder.documented_extras,
            imports: builder.imports,
            access: builder.access,
            resident_names: builder.resident_names,
            opaque_includes: false,
            strict_docs: builder.strict_docs,
        },
        root,
        slots: builder.slots,
        extensions: builder.extensions,
    })
}

impl Builder<'_> {
    fn reuse_module(&mut self, source: &Path, path: &[Ident]) -> bool {
        let (Some(base), Some(active)) = (self.base, self.active) else {
            return false;
        };
        let Some(region) = base.regions.get(source) else {
            return false;
        };
        if !region.reusable(self.slots.len(), base, active, self.files) {
            return false;
        }
        self.slots.resize_with(region.slots.end, || None);
        for file in &region.files {
            self.shape
                .insert(file.clone(), Arc::clone(&base.shape[file]));
        }
        self.access.inherit(&mut self.imports, base, path);
        true
    }

    fn record_names(&mut self, text: &str) {
        if self.base.is_none() {
            crate::record_names(&mut self.resident_names, text);
        }
    }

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
        self.record_names(text);
        self.strict_docs |= denies_docs(&file.attrs);
        let attrs = file.attrs.iter().filter(|a| !literal_doc(a));
        self.shape.insert(
            path.to_owned(),
            Arc::new(vec![Definition {
                line: 1,
                label: "Crate or module attributes".into(),
                syntax: quote!(#(#attrs)*).to_string(),
                documented: file
                    .attrs
                    .iter()
                    .any(literal_doc)
                    .then(|| "the module".into())
                    .into_iter()
                    .collect(),
            }]),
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
        let local_types: BTreeSet<_> = items
            .iter()
            .filter_map(|item| match item {
                Item::Struct(s) if s.generics.params.is_empty() && !conditional(&s.attrs) => {
                    Some(s.ident.clone())
                }
                Item::Enum(e) if e.generics.params.is_empty() && !conditional(&e.attrs) => {
                    Some(e.ident.clone())
                }
                _ => None,
            })
            .collect();
        self.access.record(path, items);
        let filters = visibility::local_globs(items, path.is_empty());
        let mut hidden = BTreeSet::new();
        let mut loaded_modules = BTreeMap::<String, usize>::new();
        for item in items.iter_mut() {
            if test_only(item) {
                continue;
            }
            if let Item::Fn(f) = item {
                let key = qualified(path, None, &f.sig.ident);
                if let Some(base) = self.base
                    && !base.declared.contains(&key)
                    && ordinary(&f.attrs)
                    && f.sig.ident != "main"
                    && stateless(&f.sig, &f.block)
                {
                    if glob && matches!(f.vis, syn::Visibility::Inherited) {
                        hidden.insert(f.sig.ident.clone());
                    }
                    self.strict_docs |= denies_docs(&f.attrs);
                    if matches!(f.vis, syn::Visibility::Public(_))
                        && f.attrs.iter().any(literal_doc)
                    {
                        self.documented_extras.insert(key.clone());
                    }
                    let mut attrs = std::mem::take(&mut f.attrs);
                    let semantic = attrs.iter().filter(|a| !literal_doc(a));
                    self.extra.insert(key, quote!(#(#semantic)* #f).to_string());
                    attrs.retain(|attr| matches!(attr.style, syn::AttrStyle::Outer));
                    filter_generated_lints(&mut attrs);
                    module.members.push(Member::Helper(
                        quote!(#(#attrs)*),
                        self.source(file, f.span())?,
                    ));
                    continue;
                }
                self.declared.insert(key);
            }
            let mut documented = vec![];
            let mut shape = declaration(item, &mut documented, &mut self.strict_docs);
            match (&mut *item, &mut shape) {
                (Item::Fn(f), Item::Fn(s))
                    if ordinary(&f.attrs) && (!path.is_empty() || f.sig.ident != "main") =>
                {
                    if self.register(&mut module, file, path, &f.sig, &mut f.block, None)? {
                        self.last_slot().lints = scoped_lints(&f.attrs);
                        s.block.stmts.clear();
                    }
                }
                (Item::Impl(imp), Item::Impl(s))
                    if imp.unsafety.is_none()
                        && imp.generics.params.is_empty()
                        && imp.generics.where_clause.is_none()
                        && ordinary(&imp.attrs) =>
                {
                    let local = matches!(&*imp.self_ty, Type::Path(p)
                        if p.qself.is_none() && p.path.get_ident().is_some_and(|id| local_types.contains(id)));
                    let simple_trait = imp.trait_.as_ref().is_some_and(|(name, _)| {
                        local && name.segments.iter().all(|s| s.arguments.is_none())
                    });
                    if imp.trait_.is_none() || simple_trait {
                        self.methods(
                            &mut module,
                            file,
                            path,
                            imp,
                            s,
                            local && imp.trait_.is_none(),
                        )?;
                    }
                    if local && imp.trait_.is_none() && s.items.is_empty() && s.attrs.is_empty() {
                        continue;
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
                        let mut data = if self.reuse_module(&source, &child_path) {
                            Module::default()
                        } else {
                            let mut loaded = self.file(&source)?;
                            let data = self.module(
                                &mut loaded.items,
                                &source,
                                &subdir,
                                &child_path,
                                filter,
                            )?;
                            filter_generated_lints(&mut loaded.attrs);
                            lints.extend(scoped_lints(&loaded.attrs));
                            if self.host {
                                self.modules
                                    .insert(source.clone(), loaded.to_token_stream().to_string());
                            }
                            data
                        };
                        data.lints = lints;
                        data.macro_use = macro_use;
                        data.file = Some(source);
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
                        self.record_names(contents);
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
                    if let Some(bindings) = imports::named(u, path, file) {
                        for (key, binding) in bindings {
                            if self
                                .base
                                .is_some_and(|base| !base.imports.contains_key(&key))
                            {
                                self.extra.insert(key.clone(), binding.target.clone());
                                module.restricted_exports = true;
                            }
                            ensure!(
                                self.imports.insert(key, binding).is_none(),
                                "{}:{}: duplicate module import",
                                file.display(),
                                u.span().start().line
                            );
                        }
                        continue;
                    }
                }
                (Item::ExternCrate(e), _) => {
                    module.restricted_exports |= matches!(e.vis, syn::Visibility::Restricted(_));
                    module.members.push(Member::Use(quote!(#e)));
                }
                _ => {}
            }
            Arc::get_mut(self.shape.get_mut(file).unwrap())
                .expect("local definitions")
                .push(Definition {
                    line: item.span().start().line,
                    label: label(&shape),
                    syntax: shape.to_token_stream().to_string(),
                    documented,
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

    fn methods(
        &mut self,
        module: &mut Module,
        file: &Path,
        path: &[Ident],
        imp: &mut syn::ItemImpl,
        shape: &mut syn::ItemImpl,
        allow_extensions: bool,
    ) -> Result<()> {
        let owner = &imp.self_ty;
        let associated: Vec<_> = imp
            .items
            .iter()
            .filter_map(|item| {
                if let ImplItem::Type(t) = item
                    && t.generics.params.is_empty()
                    && !conditional(&t.attrs)
                {
                    Some(t.ident.clone())
                } else {
                    None
                }
            })
            .collect();
        let copies = std::mem::take(&mut shape.items);
        for (method, mut copy) in imp.items.iter_mut().zip(copies) {
            if let (ImplItem::Fn(f), ImplItem::Fn(m)) = (method, &mut copy)
                && ordinary(&f.attrs)
            {
                let mut lints = scoped_lints(&imp.attrs);
                lints.extend(scoped_lints(&f.attrs));
                let key = qualified(path, Some(owner), &f.sig.ident);
                if allow_extensions
                    && let Some(base) = self.base
                    && !base.declared.contains(&key)
                    && !m.attrs.iter().any(|attr| attr.path().is_ident("doc"))
                    && Slot::new(0, &f.sig, &f.block, Some(owner)).is_some()
                    && let Some(import) = ExtensionImport::new(path, &f.vis, self.extensions.len())
                {
                    let line = f.sig.ident.span().start().line;
                    ensure!(
                        !base.opaque_includes,
                        "{}:{line}: rebuild required. Cannot verify method name {key} against generated include! items",
                        file.display()
                    );
                    ensure!(
                        base.fresh(&f.sig.ident.to_string()),
                        "{}:{line}: rebuild required. The method name {} already appears in the original sources",
                        file.display(),
                        f.sig.ident
                    );
                    let syntax = quote!(#lints #m).to_string();
                    ensure!(
                        self.extra.insert(key.clone(), syntax).is_none(),
                        "duplicate method {key}"
                    );
                    if matches!(f.vis, syn::Visibility::Public(_))
                        && f.attrs.iter().any(literal_doc)
                    {
                        self.documented_extras.insert(key.clone());
                    }
                    let mut attrs = f.attrs.clone();
                    attrs.retain(|attr| matches!(attr.style, syn::AttrStyle::Outer));
                    filter_generated_lints(&mut attrs);
                    let declaration_attrs = attrs.iter().filter_map(|a| {
                        if a.path().is_ident("expect") {
                            expectation(a, true)
                        } else {
                            ["must_use", "deprecated", "doc", "allow", "deny", "warn"]
                                .iter()
                                .any(|name| a.path().is_ident(name))
                                .then(|| a.clone())
                        }
                    });
                    let body_attrs = attrs.iter().filter_map(|a| {
                        if a.path().is_ident("expect") {
                            expectation(a, false)
                        } else {
                            (!a.path().is_ident("must_use")
                                && !a.path().is_ident("deprecated")
                                && !literal_doc(a))
                            .then(|| a.clone())
                        }
                    });
                    module.members.push(Member::Extension(Box::new(Extension {
                        id: import.id.clone(),
                        deprecated: attrs.iter().any(|a| a.path().is_ident("deprecated")),
                        visibility: f.vis.clone(),
                        owner: (**owner).clone(),
                        method: f.sig.clone(),
                        lints: scoped_lints(&imp.attrs),
                        declaration_attrs: quote!(#(#declaration_attrs)*),
                        body_attrs: quote!(#(#body_attrs)*),
                        body: self.source(file, f.block.brace_token.span.join())?,
                    })));
                    self.extensions.push(import);
                    continue;
                }
                if allow_extensions {
                    self.declared.insert(key);
                }
                if self.register(module, file, path, &f.sig, &mut f.block, Some(owner))? {
                    let slot = self.last_slot();
                    slot.lints = lints;
                    if let Some((interface, _)) = &imp.trait_ {
                        let method = &f.sig.ident;
                        let prefix = path
                            .iter()
                            .map(|part| format!("{part}::"))
                            .collect::<String>();
                        let trait_name = interface
                            .to_token_stream()
                            .to_string()
                            .replace(" :: ", "::");
                        slot.name = format!(
                            "{prefix}<{} as {trait_name}>::{method}",
                            owner.to_token_stream()
                        );
                        slot.trait_path = Some(interface.clone());
                        slot.associated.clone_from(&associated);
                    }
                    m.block.stmts.clear();
                }
            }
            shape.items.push(copy);
        }
        Ok(())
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
        slot.name = qualified(path, owner, &sig.ident);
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
        self.slots.push(Some(Box::new(slot)));
        Ok(true)
    }

    fn last_slot(&mut self) -> &mut Slot {
        self.slots
            .last_mut()
            .and_then(Option::as_deref_mut)
            .expect("registered slot")
    }
}

fn qualified(path: &[Ident], owner: Option<&Type>, name: &Ident) -> String {
    let mut parts = path.iter().map(ToString::to_string).collect::<Vec<_>>();
    if let Some(ty) = owner {
        parts.push(ty.to_token_stream().to_string());
    }
    parts.push(name.to_string());
    parts.join("::")
}

// `///` and `//!` are literal doc attributes. Never erase doc(hidden),
// include_str! inputs, lint levels or the tokens passed to procedural macros.
fn literal_doc(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("doc")
        && matches!(&attr.meta, syn::Meta::NameValue(pair)
            if matches!(&pair.value, syn::Expr::Lit(lit) if matches!(lit.lit, syn::Lit::Str(_))))
}

fn denies_docs(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        (a.path().is_ident("deny") || a.path().is_ident("forbid"))
            && a.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|items| items.iter().any(|m| m.path().is_ident("missing_docs")))
    })
}

fn declaration(item: &Item, documented: &mut Vec<String>, strict: &mut bool) -> Item {
    let mut shape = item.clone();
    let mut record =
        |attrs: &mut Vec<syn::Attribute>, visibility: &syn::Visibility, name: &Ident| {
            *strict |= denies_docs(attrs);
            if matches!(visibility, syn::Visibility::Public(_)) && attrs.iter().any(literal_doc) {
                documented.push(name.to_string());
            }
            attrs.retain(|a| !literal_doc(a));
        };
    // Keep the actual attributes for rustc. Only the comparison
    // ignores literal prose on ordinary declarations.
    match &mut shape {
        Item::Fn(f) if ordinary(&f.attrs) => record(&mut f.attrs, &f.vis, &f.sig.ident),
        Item::Mod(m) if ordinary(&m.attrs) => record(&mut m.attrs, &m.vis, &m.ident),
        Item::Impl(imp) if ordinary(&imp.attrs) => {
            imp.attrs.retain(|a| !literal_doc(a));
            for method in &mut imp.items {
                if let ImplItem::Fn(f) = method
                    && ordinary(&f.attrs)
                {
                    record(&mut f.attrs, &f.vis, &f.sig.ident);
                }
            }
            *strict |= denies_docs(&imp.attrs);
        }
        _ => {}
    }
    shape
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

// A method's name is checked on the declaration, but parameters and
// statements are checked in the body. Each expectation must occur once.
fn expectation(attr: &syn::Attribute, declaration: bool) -> Option<syn::Attribute> {
    let options = attr
        .parse_args_with(syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        .ok()?;
    let (reason, lints): (Vec<_>, Vec<_>) = options
        .into_iter()
        .partition(|m| m.path().is_ident("reason"));
    let selected: Vec<_> = lints
        .into_iter()
        .filter(|m| {
            let path = m.path();
            declaration == (path.is_ident("non_snake_case") || path.is_ident("missing_docs"))
        })
        .collect();
    (!selected.is_empty()).then(|| syn::parse_quote!(#[expect(#(#selected),* #(, #reason)*)]))
}

// The registration symbol is generated separately from the user's scopes.
// Carry lint levels onto edits at their original module and function boundaries.
fn scoped_lints(attrs: &[syn::Attribute]) -> TokenStream {
    let mut lints = TokenStream::new();
    for attr in attrs {
        if attr.path().is_ident("expect") {
            expectation(attr, false).to_tokens(&mut lints);
        } else if ["allow", "deny", "forbid", "warn"]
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
