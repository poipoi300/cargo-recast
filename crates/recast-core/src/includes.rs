//! Locate literal item includes for access to their frozen definitions.
//! Rustc resolves all paths itself in the mirrored source tree.
use proc_macro2::TokenStream;
use std::path::{Component, Path, PathBuf};
use syn::{LitStr, Token, parse::Parser, punctuated::Punctuated};

fn literal(tokens: TokenStream) -> Option<LitStr> {
    let values = Punctuated::<LitStr, Token![,]>::parse_terminated
        .parse2(tokens)
        .ok()?;
    (values.len() == 1).then(|| values[0].clone())
}

pub fn item_path(path: &Path, item: &syn::Item) -> Option<PathBuf> {
    let syn::Item::Macro(item) = item else {
        return None;
    };
    if !item.mac.path.is_ident("include") || !item.attrs.is_empty() {
        return None;
    }
    let name = literal(item.mac.tokens.clone())?.value();
    let mut input = PathBuf::new();
    for part in path.parent()?.join(name).components() {
        match part {
            Component::Normal(part) => input.push(part),
            Component::CurDir => {}
            Component::ParentDir if input.pop() => {}
            _ => return None,
        }
    }
    Some(input)
}
