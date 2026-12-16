//! Revisions need access to the resident items, including private ones.
//! Redirect local child globs through a view of their original exports.
//! Neither the item names nor their paths change, including for derives.
use std::collections::BTreeSet;

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::{Ident, ImplItem, Item, UseTree, Visibility, parse_quote};

use crate::model::conditional;

/// Number of path segments shared by every caller in the original scope.
pub fn scope_depth(path: &[Ident], vis: &Visibility) -> Option<usize> {
    match vis {
        Visibility::Inherited => Some(path.len()),
        Visibility::Public(_) => Some(0),
        Visibility::Restricted(r) if r.path.is_ident("crate") => Some(0),
        Visibility::Restricted(r) if r.path.is_ident("self") => Some(path.len()),
        Visibility::Restricted(r) if r.path.is_ident("super") => path.len().checked_sub(1),
        _ => None,
    }
}

pub fn local_globs(items: &mut [Item], root: bool) -> BTreeSet<Ident> {
    let children: BTreeSet<_> = items
        .iter()
        .filter_map(|item| match item {
            Item::Mod(m) => Some(m.ident.clone()),
            _ => None,
        })
        .collect();
    let mut filtered = BTreeSet::new();
    for item in items {
        if let Item::Use(u) = item
            && u.leading_colon.is_none()
        {
            redirect(&mut u.tree, root, &children, &mut filtered);
        }
    }
    filtered
}

fn redirect(
    tree: &mut UseTree,
    root: bool,
    children: &BTreeSet<Ident>,
    filtered: &mut BTreeSet<Ident>,
) {
    match tree {
        UseTree::Group(g) => {
            for tree in &mut g.items {
                redirect(tree, root, children, filtered);
            }
        }
        UseTree::Path(p) if p.ident == "self" || (root && p.ident == "crate") => {
            redirect(&mut p.tree, root, children, filtered)
        }
        UseTree::Path(p) if children.contains(&p.ident) && matches!(*p.tree, UseTree::Glob(_)) => {
            *p.tree = parse_quote!(__recast_exports::*);
            filtered.insert(p.ident.clone());
        }
        _ => {}
    }
}

pub fn exports(hidden: &BTreeSet<Ident>) -> TokenStream {
    // Explicit private imports shadow the corresponding names from the
    // public glob. They do not introduce any aliases into the user's module.
    let hidden = hidden.iter();
    quote! {
        #[doc(hidden)]
        #[allow(hidden_glob_reexports, unused_imports)]
        pub mod __recast_exports {
            pub use super::*;
            #(use super::#hidden;)*
        }
    }
}

pub fn expose(item: &mut Item, hidden: &mut BTreeSet<Ident>) {
    let (attrs, vis, name) = match item {
        Item::Mod(x) => {
            if !matches!(x.vis, Visibility::Public(_)) {
                x.attrs.push(parse_quote!(#[doc(hidden)]));
            }
            (&x.attrs, &mut x.vis, &x.ident)
        }
        Item::Fn(x) => (&x.attrs, &mut x.vis, &x.sig.ident),
        Item::Const(x) => (&x.attrs, &mut x.vis, &x.ident),
        Item::Static(x) => (&x.attrs, &mut x.vis, &x.ident),
        Item::Type(x) => (&x.attrs, &mut x.vis, &x.ident),
        Item::Enum(x) => (&x.attrs, &mut x.vis, &x.ident),
        Item::Trait(x) => (&x.attrs, &mut x.vis, &x.ident),
        Item::Struct(x) => {
            for field in &mut x.fields {
                field.vis = parse_quote!(pub);
            }
            (&x.attrs, &mut x.vis, &x.ident)
        }
        Item::Union(x) => {
            for field in &mut x.fields.named {
                field.vis = parse_quote!(pub);
            }
            (&x.attrs, &mut x.vis, &x.ident)
        }
        Item::Macro(item)
            if item
                .mac
                .path
                .segments
                .last()
                .is_some_and(|s| s.ident == "thread_local") =>
        {
            let tokens = &item.mac.tokens;
            if let Ok(mut body) = syn::parse2::<syn::File>(tokens.clone())
                .or_else(|_| syn::parse2::<syn::File>(quote!(#tokens;)))
            {
                for item in &mut body.items {
                    if matches!(item, Item::Static(_)) {
                        expose(item, hidden);
                    }
                }
                item.mac.tokens = body.to_token_stream();
            }
            return;
        }
        Item::Impl(imp) if imp.trait_.is_none() => {
            for member in &mut imp.items {
                match member {
                    ImplItem::Fn(x) => x.vis = parse_quote!(pub),
                    ImplItem::Const(x) => x.vis = parse_quote!(pub),
                    _ => {}
                }
            }
            return;
        }
        _ => return,
    };
    let private = matches!(vis, Visibility::Inherited)
        || matches!(vis, Visibility::Restricted(v) if v.path.is_ident("self"));
    if private && !conditional(attrs) && *name != "_" {
        hidden.insert(name.clone());
    }
    *vis = parse_quote!(pub);
}
