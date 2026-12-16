use crate::{
    Location, Revision,
    model::{Member, Module, Slot, Source},
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Ident, Item, parse_quote};

pub(crate) fn fields(module: &Module, slots: &[Slot]) -> Item {
    let members = module.members.iter().filter_map(|item| match item {
        Member::Function(index) => {
            let slot = &slots[*index];
            let (id, ty) = (&slot.field, &slot.pointer);
            Some(quote!(pub #id: ::std::option::Option<#ty>,))
        }
        Member::Child(id, _) => {
            let field = module_field(id);
            Some(quote!(pub #field: #id::__RecastSlots,))
        }
        _ => None,
    });
    parse_quote! {
        #[doc(hidden)]
        #[derive(::std::default::Default, ::std::clone::Clone)]
        #[allow(dead_code, private_interfaces, non_snake_case)]
        pub struct __RecastSlots { #(#members)* }
    }
}

fn module_field(name: &Ident) -> Ident {
    format_ident!("m_{}", name)
}

pub(crate) fn dispatch(path: &[Ident], slot: &Slot) -> syn::Stmt {
    let scope = path.iter().map(module_field);
    let field = &slot.field;
    let args = &slot.args;
    parse_quote! {
        if let ::std::option::Option::Some(__recast_next) =
            crate::__recast_read(|slots| slots.#(#scope.)*#field) {
            return __recast_next(#(#args),*);
        }
    }
}

pub(crate) fn runtime() -> TokenStream {
    let capacity = crate::CAPACITY as usize;
    quote! {
        type __RecastTable = ::std::boxed::Box<__RecastSlots>;
        static __RECAST_TABLES: [::std::sync::OnceLock<__RecastTable>; #capacity] =
            [const { ::std::sync::OnceLock::new() }; #capacity];
        static __RECAST_CURRENT: ::std::sync::atomic::AtomicUsize =
            ::std::sync::atomic::AtomicUsize::new(0);
        #[inline]
        fn __recast_table(version: usize) -> ::std::option::Option<&'static __RecastTable> {
            __RECAST_TABLES[version.checked_sub(1)?].get()
        }
        #[inline]
        #[doc(hidden)]
        pub fn __recast_read<T>(f: impl FnOnce(&__RecastSlots) -> ::std::option::Option<T>) -> ::std::option::Option<T> {
            let version = __RECAST_CURRENT.load(::std::sync::atomic::Ordering::Acquire);
            f(__recast_table(version)?)
        }
        #[doc(hidden)]
        #[inline(never)]
        pub fn __recast_write(f: fn(&mut __RecastSlots)) {
            // The listener serializes installs. Readers never acquire a
            // shared lock or wait for the new table to be populated.
            let version = __RECAST_CURRENT.load(::std::sync::atomic::Ordering::Acquire);
            let mut next = __recast_table(version).cloned().unwrap_or_default();
            f(&mut next);
            assert!(__RECAST_TABLES[version].set(next).is_ok());
            __RECAST_CURRENT.store(version + 1, ::std::sync::atomic::Ordering::Release);
        }
        #[doc(hidden)]
        pub fn __recast_entry() -> bool {
            ::std::process::Termination::report(main()) == ::std::process::ExitCode::SUCCESS
        }
    }
}

pub(crate) fn revision(root: &Module, baseline: &[String], edits: &[Option<&Slot>]) -> Revision {
    let mut result = Revision::default();
    render(&mut result, root, baseline, edits, &[]);
    result.code.push_str(
        r#"
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn recast_commit() {
    ::recast_resident::__recast_write(__recast_register);
}
"#,
    );
    result
}

// Untouched subtrees are already visible through the resident glob. Keep
// restricted re-exports here since they are not public across crate boundaries.
fn needs_source(module: &Module, edits: &[Option<&Slot>]) -> bool {
    module.restricted_exports
        || module.macro_use
        || module.members.iter().any(|item| match item {
            Member::Use(_) => false,
            Member::Helper(_) => true,
            Member::Function(i) => edits[*i].is_some(),
            Member::Child(_, child) => needs_source(child, edits),
        })
}

fn render(
    output: &mut Revision,
    module: &Module,
    base: &[String],
    edits: &[Option<&Slot>],
    path: &[Ident],
) {
    let scope = quote!(::recast_resident #( :: #path )*);
    output
        .code
        .push_str(&quote!(pub use #scope::*;).to_string());
    output.code.push_str(&module.exports.to_string());
    let lints = module.lints.to_string();
    let mut update = TokenStream::new();
    for member in &module.members {
        let idx = match member {
            Member::Use(tokens) => {
                output.code.push_str(&tokens.to_string());
                continue;
            }
            Member::Helper(helper) => {
                output.code.push_str(&lints);
                append_source(output, helper);
                continue;
            }
            Member::Child(name, child) => {
                if needs_source(child, edits) {
                    let mut nested = path.to_vec();
                    nested.push(name.clone());
                    output.code.push_str(&lints);
                    if child.macro_use {
                        output.code.push_str("#[macro_use]");
                    }
                    if let Some(file) = &child.file {
                        output.code.push_str(&format!("pub mod {name};\n"));
                        let mut source = Revision::default();
                        render(&mut source, child, base, edits, &nested);
                        output.modules.insert(file.clone(), source.code);
                        output.modules.append(&mut source.modules);
                        output.locations.append(&mut source.locations);
                        output.changed.append(&mut source.changed);
                    } else {
                        output.code.push_str(&format!("pub mod {name} {{\n"));
                        render(output, child, base, edits, &nested);
                        output.code.push_str("}\n");
                    }
                    let field = module_field(name);
                    update.extend(quote!(#name::__recast_register(&mut s.#field);));
                }
                continue;
            }
            Member::Function(idx) => *idx,
        };
        let Some(slot) = edits[idx] else { continue };
        output.changed.push(slot.name.clone());
        let field = &slot.field;
        if slot.normal == base[idx] {
            update.extend(quote!(s.#field = ::std::option::Option::None;));
            continue;
        }
        let sig = &slot.signature;
        let name = &sig.ident;
        let (header, target) = if let Some(owner) = &slot.owner {
            let tr = format_ident!("__RecastEdit{}", idx);
            let attrs = &slot.lints;
            let impl_attrs = &module.lints;
            let mut declaration = sig.clone();
            for arg in &mut declaration.inputs {
                match arg {
                    syn::FnArg::Typed(a) => a.pat = syn::parse_quote!(_),
                    syn::FnArg::Receiver(r) => r.mutability = None,
                }
            }
            (
                format!(
                    "{} {{ {}",
                    quote!(trait #tr { #declaration; } #impl_attrs #attrs impl #tr for #owner),
                    quote!(#sig)
                ),
                quote!(<#owner as #tr>::#name),
            )
        } else {
            (quote!(#sig).to_string(), quote!(#name))
        };
        output.code.push_str(&lints);
        output.code.push_str(&slot.lints.to_string());
        output.code.push_str(&header);
        append_source(output, &slot.body);
        if slot.owner.is_some() {
            output.code.push('}');
        }
        output.code.push('\n');
        update.extend(quote!(s.#field = ::std::option::Option::Some(#target);));
    }
    let arg = if update.is_empty() {
        quote!(_)
    } else {
        quote!(s)
    };
    output.code.push_str(
        &quote!(pub fn __recast_register(#arg: &mut #scope::__RecastSlots) { #update }).to_string(),
    );
}

fn append_source(output: &mut Revision, body: &Source) {
    output.code.push('\n');
    let first = output.code.lines().count() + 1;
    output.locations.push(Location {
        first,
        last: first + body.source.lines().count() - 1,
        path: body.file.clone(),
        line: body.line,
    });
    output.code.extend(std::iter::repeat_n(' ', body.column));
    output.code.push_str(&body.source);
    output.code.push('\n');
}
