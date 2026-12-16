//! Locate literal item includes for access to their frozen definitions.
//! Rustc resolves all paths itself in the mirrored source tree.
use proc_macro2::{TokenStream, TokenTree};
use std::path::{Component, Path, PathBuf};
use syn::{LitStr, Token, parse::Parser, punctuated::Punctuated, visit::Visit};

// An include can contain a call in *another* module which a new method
// would shadow. Collect literal inputs at all syntax positions. A path
// produced by macro expansion has no reliable directory until rustc runs.
pub struct Inputs<'a> {
    pub source: &'a Path,
    pub paths: Vec<PathBuf>,
    pub opaque: bool,
}

impl<'ast> Visit<'ast> for Inputs<'_> {
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "include")
        {
            match literal_path(self.source, mac.tokens.clone()) {
                Some(path) => self.paths.push(path),
                None => self.opaque = true,
            }
        } else {
            self.opaque |= contains_include(mac.tokens.clone());
        }
    }
}

pub fn contains_include(tokens: TokenStream) -> bool {
    let mut previous = false;
    for token in tokens {
        match token {
            TokenTree::Group(group) if contains_include(group.stream()) => return true,
            TokenTree::Punct(punct) if previous && punct.as_char() == '!' => return true,
            TokenTree::Ident(id) => {
                previous = id == "include";
                continue;
            }
            _ => {}
        }
        previous = false;
    }
    false
}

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
    literal_path(path, item.mac.tokens.clone())
}

fn literal_path(path: &Path, tokens: TokenStream) -> Option<PathBuf> {
    let name = literal(tokens)?.value();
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
