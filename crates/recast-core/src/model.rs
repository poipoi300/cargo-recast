use std::path::PathBuf;

use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote};
use syn::{
    Attribute, Block, FnArg, Ident, Pat, Signature, Type,
    visit::{self, Visit},
    visit_mut::{self, VisitMut},
};

#[derive(Default)]
pub(crate) struct Module {
    pub file: Option<PathBuf>,
    pub lints: TokenStream,
    pub restricted_exports: bool,
    pub macro_use: bool,
    pub members: Vec<Member>,
    pub exports: TokenStream,
}

// macro_rules! has textual scope. Flattening imports or moving a child past
// a function can make a valid edit silently call a different macro.
pub(crate) enum Member {
    Use(TokenStream),
    Helper(TokenStream, Source),
    Extension(Box<Extension>),
    Function(usize),
    Child(Ident, Module),
}

pub(crate) struct Extension {
    pub id: Ident,
    pub deprecated: bool,
    pub visibility: syn::Visibility,
    pub owner: Type,
    pub method: Signature,
    pub lints: TokenStream,
    pub declaration_attrs: TokenStream,
    pub body_attrs: TokenStream,
    pub body: Source,
}

// An edit crate cannot add inherent methods directly to a resident type.
// Make its extension trait visible only where the method would be visible.
pub(crate) struct ExtensionImport {
    pub module: Vec<Ident>,
    pub visible_from: usize,
    pub id: Ident,
}

impl ExtensionImport {
    pub fn new(path: &[Ident], vis: &syn::Visibility, index: usize) -> Option<Self> {
        let visible_from = crate::visibility::scope_depth(path, vis)?;
        Some(Self {
            module: path.to_vec(),
            visible_from,
            id: format_ident!("__RecastExtra{index}"),
        })
    }
}

pub(crate) struct Slot {
    pub lints: TokenStream,
    pub field: Ident,
    pub name: String,
    pub signature: Signature,
    pub owner: Option<Type>,
    pub trait_path: Option<syn::Path>,
    pub associated: Vec<Ident>,
    pub pointer: TokenStream,
    pub args: Vec<Ident>,
    pub normal: String,
    pub body: Source,
}
#[derive(Default)]
pub(crate) struct Source {
    pub source: String,
    pub file: PathBuf,
    pub line: usize,
    pub column: usize,
}

/// Only register call signatures that can be named outside the original impl.
struct Unsupported(bool);

impl<'ast> Visit<'ast> for Unsupported {
    fn visit_qself(&mut self, q: &'ast syn::QSelf) {
        if unqualified_self(q) {
            self.0 = true;
        }
        visit::visit_qself(self, q);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        // Self::Item depends on the enclosing trait. A generated function
        // pointer outside the impl has no such implicit trait context.
        if path.segments.len() > 1 && path.segments[0].ident == "Self" {
            self.0 = true;
        }
        visit::visit_path(self, path);
    }

    fn visit_type(&mut self, ty: &'ast Type) {
        if matches!(ty, Type::ImplTrait(_) | Type::Infer(_) | Type::Macro(_)) {
            self.0 = true;
        }
        visit::visit_type(self, ty);
    }
}

fn unqualified_self(q: &syn::QSelf) -> bool {
    let mut ty = &*q.ty;
    while let Type::Paren(paren) = ty {
        ty = &paren.elem;
    }
    q.position == 0 && matches!(ty, Type::Path(ty) if ty.path.is_ident("Self"))
}

struct HasStatic(bool);
impl<'ast> Visit<'ast> for HasStatic {
    fn visit_item_static(&mut self, _: &'ast syn::ItemStatic) {
        self.0 = true;
    }
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "thread_local")
        {
            self.0 = true;
        }
    }
}

// Methods elide a borrowed result against &self. Plain function pointers
// lack receivers, so carry that relationship explicitly into the slot type.
#[derive(Default)]
struct BorrowSelf {
    used: bool,
}
impl VisitMut for BorrowSelf {
    fn visit_type_reference_mut(&mut self, ty: &mut syn::TypeReference) {
        if ty.lifetime.is_none() {
            self.used = true;
            ty.lifetime = Some(syn::parse_quote!('__recast));
        }
        visit_mut::visit_type_reference_mut(self, ty);
    }
    fn visit_lifetime_mut(&mut self, lifetime: &mut syn::Lifetime) {
        if lifetime.ident == "_" {
            self.used = true;
            *lifetime = syn::parse_quote!('__recast);
        }
    }
    fn visit_type_fn_ptr_mut(&mut self, _: &mut syn::TypeFnPtr) {}
    fn visit_parenthesized_generic_arguments_mut(
        &mut self,
        _: &mut syn::ParenthesizedGenericArguments,
    ) {
    }
}

struct ResolveSelf<'a>(&'a Type);

impl VisitMut for ResolveSelf<'_> {
    fn visit_type_mut(&mut self, ty: &mut Type) {
        if let Type::Path(path) = ty
            && path.path.is_ident("Self")
        {
            *ty = self.0.clone();
        } else {
            visit_mut::visit_type_mut(self, ty);
        }
    }
}

pub(crate) fn conditional(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
}

pub(crate) fn ordinary(attrs: &[Attribute]) -> bool {
    attrs.iter().all(|attr| {
        [
            "doc",
            "allow",
            "warn",
            "expect",
            "deny",
            "inline",
            "must_use",
            "deprecated",
            "cold",
        ]
        .iter()
        .any(|name| attr.path().is_ident(name))
    })
}

// A helper introduced after startup is compiled with its callers. Unlike a
// host slot, it needs no single, nameable function-pointer type.
pub(crate) fn stateless(sig: &Signature, body: &Block) -> bool {
    let mut statics = HasStatic(false);
    statics.visit_block(body);
    !statics.0
        && sig.abi.is_none()
        && sig.asyncness.is_none()
        && sig.constness.is_none()
        && matches!(sig.safety, syn::Safety::Default)
        && sig.variadic.is_none()
}

impl Slot {
    pub fn new(index: usize, sig: &Signature, body: &Block, owner: Option<&Type>) -> Option<Self> {
        if !stateless(sig, body)
            || !sig.generics.params.is_empty()
            || sig.generics.where_clause.is_some()
        {
            return None;
        }
        let mut check = Unsupported(false);
        check.visit_signature(sig);
        if check.0 {
            return None;
        }
        let mut types = Vec::new();
        let mut args = Vec::new();
        for param in &sig.inputs {
            let (name, ty) = match param {
                FnArg::Receiver(r) if r.attrs.is_empty() => {
                    let ty = match &r.kind {
                        syn::ReceiverKind::Value => syn::parse_quote!(Self),
                        syn::ReceiverKind::Reference(_, lt, mutability) => {
                            syn::parse_quote!(&#lt #mutability Self)
                        }
                        // Wrapped receivers (e.g. Pin<&Self>) can carry
                        // their own lifetime elision rules. Leave them in place.
                        syn::ReceiverKind::Typed(_, _) => return None,
                        _ => return None,
                    };
                    (format_ident!("self"), ty)
                }
                FnArg::Typed(a) if a.attrs.is_empty() => {
                    let Pat::Ident(id) = &*a.pat else { return None };
                    if id.by_ref.is_some() || id.subpat.is_some() {
                        return None;
                    }
                    (id.ident.clone(), *a.ty.clone())
                }
                _ => return None,
            };
            args.push(name);
            types.push(ty);
        }
        let mut output = sig.output.clone();
        if let Some(ty) = owner {
            let mut resolve = ResolveSelf(ty);
            for ty in &mut types {
                resolve.visit_type_mut(ty);
            }
            resolve.visit_return_type_mut(&mut output);
        }
        let mut bound = TokenStream::new();
        if sig.receiver().is_some()
            && let Some(Type::Reference(receiver)) = types.first_mut()
            && receiver.lifetime.is_none()
        {
            let mut borrow = BorrowSelf::default();
            borrow.visit_return_type_mut(&mut output);
            if borrow.used {
                receiver.lifetime = Some(syn::parse_quote!('__recast));
                bound = quote!(for<'__recast>);
            }
        }
        let mut signature = sig.clone();
        if let Some(ty) = owner {
            let mut resolve = ResolveSelf(ty);
            for arg in &mut signature.inputs {
                if let FnArg::Typed(a) = arg {
                    resolve.visit_type_mut(&mut a.ty);
                }
            }
            resolve.visit_return_type_mut(&mut signature.output);
        }
        signature.ident = format_ident!("__recast_body_{}", index);
        Some(Self {
            lints: TokenStream::new(),
            field: format_ident!("f{}", index),
            name: sig.ident.to_string(),
            signature,
            owner: owner.cloned(),
            trait_path: None,
            associated: vec![],
            pointer: quote!(#bound fn(#(#types),*) #output),
            args,
            normal: body.to_token_stream().to_string(),
            body: Source::default(),
        })
    }
}
