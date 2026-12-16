use super::*;

fn parse(main: &str, child: &str) -> Result<Program> {
    Program::parse(
        Path::new("src/main.rs"),
        &Sources::from([
            ("src/main.rs".into(), main.into()),
            ("src/cell.rs".into(), child.into()),
        ]),
    )
}

#[test]
fn included_names_are_reserved_even_when_the_macro_is_aliased() {
    let mut host = parse("fn main(){}", "").unwrap().index;
    let path = PathBuf::from("src/caller.rs");
    let included = Sources::from([(path.clone(), "model.r#caption()".into())]);
    host.reserve_inputs(&included, &BTreeSet::from([path.clone()]), false);
    assert!(!host.fresh("caption"));
    assert!(host.fresh("another_name"));
    assert!(!host.opaque_includes);
    host.reserve_inputs(&Sources::new(), &BTreeSet::from([path]), false);
    assert!(host.opaque_includes);
    let mut generated = parse("fn main(){}", "").unwrap().index;
    generated.reserve_inputs(&Sources::new(), &BTreeSet::new(), true);
    assert!(generated.opaque_includes);
}

#[test]
fn diff_uses_last_accepted_and_reverts_independently() {
    let program = |a, b| {
        parse(
            &format!("mod cell; fn a()->u8{{{a}}} fn main(){{}}"),
            &format!("struct Cell(u8); impl Cell {{fn b(&mut self){{self.0 += {b};}}}}"),
        )
        .unwrap()
    };
    let host = program(1, 2);
    let first = program(3, 4);
    let second = program(3, 5);
    let final_edit = program(1, 5);
    assert_eq!(host.index.functions.len(), 2);
    let both = host.index.changes(&host.index, &first).unwrap();
    assert_eq!(both.changed.len(), 2);
    syn::parse_file(&host.host).unwrap();
    syn::parse_file(&both.code).unwrap();
    let one = host.index.changes(&first.index, &second).unwrap();
    assert_eq!(one.changed, ["cell::Cell::b"]);
    assert!(one.modules[Path::new("src/cell.rs")].contains("self.0 += 5"));
    let revert = host.index.changes(&second.index, &final_edit).unwrap();
    assert_eq!(revert.changed, ["a"]);
    assert!(revert.code.contains("None"));
    assert!(
        host.index
            .changes(&first.index, &first)
            .unwrap()
            .changed
            .is_empty()
    );
}

#[test]
fn shape_changes_are_never_installed() {
    let host = parse("struct S(u8); fn f() {} fn main(){}", "").unwrap();
    for changed in [
        "struct S(u16); fn f() {} fn main(){}",
        "struct S(u8); fn f(n:u8) {} fn main(){}",
        "struct S(u8); fn f() {} fn main(){ f(); }",
    ] {
        let edit = parse(changed, "").unwrap();
        assert!(
            host.index
                .changes(&host.index, &edit)
                .err()
                .unwrap()
                .to_string()
                .contains("rebuild required")
        );
    }
}

#[test]
fn mapping_is_byte_accurate_after_unicode() {
    let text = "fn main(){} /* ¢ */ fn f() {\n    println!(\"é\");\n    missing();\n}";
    let base = parse("fn main(){} fn f(){}", "").unwrap();
    let edit = parse(text, "").unwrap();
    let patch = base.index.changes(&base.index, &edit).unwrap();
    let line = patch
        .code
        .lines()
        .position(|l| l.contains("missing"))
        .unwrap()
        + 1;
    let main = Path::new("src/main.rs");
    assert_eq!(patch.original(main, line), Some((main, 3)));
    assert_eq!(patch.original(main, 1), None);
}

#[test]
fn skips_unsuitable_functions_and_comments() {
    let text = r#"
    fn generic<T>(_:T){} async fn go(){} const fn one()->u8{1}
    unsafe fn low(){} fn hidden()->impl Copy{1}
    fn state(){static ID:u8=2;} fn local((x,y):(u8,u8)){}
    fn simple(flag:bool){assert!(flag);} fn main(){}
    "#;
    let app = parse(text, "").unwrap();
    assert_eq!(app.index.functions, ["simple"]);
    let updated = parse(&text.replace("assert!", "/*test*/ assert !"), "").unwrap();
    assert!(
        app.index
            .changes(&app.index, &updated)
            .unwrap()
            .changed
            .is_empty()
    );
}

#[test]
fn diagnostics_give_the_original_location() {
    let message = parse("mod cell;fn main(){}", "\nfn test() { let x = ; }")
        .err()
        .unwrap()
        .to_string();
    let file = Path::new("src").join("cell.rs");
    assert!(
        message.starts_with(&format!("{}:2:", file.display())),
        "{message}"
    );
    let missing = parse("mod missing; fn main(){}", "")
        .err()
        .unwrap()
        .to_string();
    assert!(missing.contains("missing.rs"));
}

#[test]
fn trait_impl_slots_require_an_ordinary_local_receiver_and_signature() {
    let app = parse(
        r#"
        struct Screen;
        struct Panel<T>(T);
        trait Page { fn redraw(&mut self); }
        impl Page for Screen { fn redraw(&mut self) {} }
        impl<T> Page for Panel<T> { fn redraw(&mut self) {} }
        impl Page for &Screen { fn redraw(&mut self) {} }
        impl From<u32> for Screen { fn from(_:u32) -> Self { Screen } }
        unsafe impl UnsafeScreen for Screen { fn present(&self) {} }
        impl Iterator for Screen {
            type Item = u32;
            fn next(&mut self) -> Option<Self::Item> { Some(1) }
            fn last(self) -> Option<<(Self)>::Item> { None }
        }
        fn main() {}
    "#,
        "",
    )
    .unwrap();
    assert_eq!(app.index.functions, ["<Screen as Page>::redraw"]);
}

#[test]
fn separate_type_and_value_imports_do_not_conflict_in_the_index() {
    let main = r#"
        mod values { pub fn common() -> u32 { 3 } }
        mod types { pub type common = u32; }
        use crate::values::common;
        use crate::types::common;
        fn read() -> common { common() }
        fn main() { println!("{}",read()); }
    "#;
    let base = parse(main, "").unwrap();
    let edit = parse(&main.replace("{ common() }", "{ common() + 1 }"), "").unwrap();
    assert_eq!(
        base.index.changes(&base.index, &edit).unwrap().changed,
        ["read"]
    );
}

#[test]
fn only_new_stateless_helpers_and_literal_docs_are_relaxed() {
    let original = "fn old<T>(t:T)->T{t} fn main(){}";
    let base = parse(original, "").unwrap();
    let check = |code: &str| {
        let edit = base
            .index
            .candidate(
                Path::new("src/main.rs"),
                &Sources::from([
                    ("src/main.rs".into(), code.into()),
                    ("src/cell.rs".into(), String::new()),
                ]),
            )
            .unwrap();
        base.index.changes(&base.index, &edit)
    };
    for extra in [
        "fn extra<T>(t:T)->T where T: Copy { t }",
        "fn extra(f:impl Fn()) { f() }",
        "fn extra((n,_):(usize,usize))->usize { n }",
    ] {
        assert_eq!(
            check(&format!("{original} {extra}")).unwrap().changed,
            ["extra"]
        );
    }
    for extra in [
        "fn extra() { static COUNT:u32=1; }",
        "fn extra<T>() { thread_local! { static NUM:u32=1; } }",
        "async fn extra() {}",
        "unsafe fn extra() {}",
        "#[cfg(unix)] fn extra() {}",
    ] {
        assert!(check(&format!("{original} {extra}")).is_err());
    }
    assert!(check(&original.replace("{t}", "{return t;}")).is_err());
    for attr in [
        "#[doc(hidden)]",
        "#[doc=include_str!(\"info.txt\")]",
        "#[derive_text]",
    ] {
        assert!(check(&format!("{attr} {original}")).is_err());
    }
    assert!(
        check(&format!("//! Intro.\n/// Identity.\n{original}"))
            .unwrap()
            .changed
            .is_empty()
    );
}

#[test]
fn added_helper_edits_rebuild_its_callers_and_report_their_source() {
    let host = parse("fn score()->u32 { 1 } fn main(){}", "").unwrap();
    let candidate = |v: &str| {
        host.index.candidate(Path::new("src/main.rs"),&Sources::from([
        ("src/main.rs".into(),format!("fn extra()->u32 {{ {v} }}\nfn score()->u32 {{ extra() }} fn main(){{}}\n#[cfg(test)] mod tests {{#[test]fn it_works(){{}}}}")),
        ("src/cell.rs".into(),String::new())])).unwrap()
    };
    let next = candidate("2");
    let again = candidate("3");
    let change = host.index.changes(&host.index, &next).unwrap();
    assert_eq!(change.changed, ["score", "extra"]);
    let update = host.index.changes(&next.index, &again).unwrap();
    assert!(update.code.contains("fn extra()->u32 { 3 }"));
    assert!(update.code.contains("__recast_body_0"));
    assert!(
        host.index
            .changes(&again.index, &again)
            .unwrap()
            .changed
            .is_empty()
    );
    assert!(
        host.index
            .changes(&again.index, &host)
            .unwrap()
            .code
            .contains("None")
    );
}

#[test]
fn a_structural_change_names_the_type_and_its_location() {
    let before = parse("fn main(){}\nstruct Player{x:i32}", "").unwrap();
    let after = parse("fn main(){}\nstruct Player{x:i64}", "").unwrap();
    let msg = before
        .index
        .changes(&before.index, &after)
        .err()
        .unwrap()
        .to_string();
    assert!(
        msg.contains("src/main.rs:2") && msg.contains("Player"),
        "{msg}"
    );
}

#[test]
fn revision_reuses_untouched_sibling_modules_from_the_host() {
    let other =
        "fn private_calculation() -> i32 { 8 } pub fn evaluate() -> i32 { private_calculation() }";
    let host = parse(
        "mod cell; fn draw() -> i32 { cell::evaluate() } fn main(){}",
        other,
    )
    .unwrap();
    let next = parse(
        "mod cell; fn draw() -> i32 { cell::evaluate()+1 } fn main(){}",
        other,
    )
    .unwrap();
    let patch = host.index.changes(&host.index, &next).unwrap();
    assert_eq!(patch.changed, ["draw"]);
    assert!(!patch.code.contains("private_calculation"));
    assert!(!patch.code.contains("mod cell"));
}

fn revision(before: &str, after: &str) -> Result<Revision> {
    let path = Path::new("main.rs");
    let snapshot = |code: &str| Sources::from([(path.to_owned(), code.into())]);
    let host = Program::parse(path, &snapshot(before))?;
    let next = host.index.candidate(path, &snapshot(after))?;
    host.index.changes(&host.index, &next)
}

#[test]
fn imports_preserve_source_visibility_even_when_the_host_exposes_an_item() {
    let source = r#"mod parent {
        mod inner { pub fn public() {} }
        fn private() {}
        pub(super) fn through_parent() {}
        mod sibling {}
    }
    mod another {}
    fn main() {}"#;
    for path in ["private", "inner::public", "inner::new_helper"] {
        let next = source
            .replace(
                "pub fn public() {}",
                "pub fn public() {} pub fn new_helper() {}",
            )
            .replace(
                "mod another {}",
                &format!("mod another {{ use crate::parent::{path} as fresh; }}"),
            );
        let error = revision(source, &next).err().expect("out of scope");
        assert!(error.to_string().contains("module import"), "{error}");
    }
    let allowed = source
        .replace(
            "mod another {}",
            "mod another { use crate::parent::through_parent as visible; }",
        )
        .replace(
            "mod sibling {}",
            "mod sibling { use crate::parent::{private as nearby, inner::public as nested}; }",
        );
    assert_eq!(revision(source, &allowed).unwrap().changed.len(), 3);
}

#[test]
fn added_imports_check_both_namespaces_and_grouped_self() {
    for definition in [
        "pub trait both {}",
        "pub type both = u8;",
        "pub use super::Shadow as both;",
        "#[cfg(unix)] pub trait both {}",
        "pub use super::other::*;",
    ] {
        let base = format!(
            "pub trait Shadow {{}} mod other {{pub trait both {{}}}} mod source {{pub fn both() {{}} {definition} }} fn main(){{}}"
        );
        let edit = format!("{base} use crate::source::both as new_binding;");
        assert!(revision(&base, &edit).is_err(), "{definition}");
    }
    let base = "mod source { pub fn paint() {} } mod app { use crate::source; } fn main(){}";
    let grouped = base.replace("source;", "source::{self, paint as new_draw};");
    assert_eq!(revision(base, &grouped).unwrap().changed.len(), 1);
}

#[test]
fn extension_names_are_checked_by_rustc_and_nonliteral_attributes_stay_frozen() {
    let before = "#[derive(Clone)] struct Frame; fn main(){}";
    for name in ["clone", "into", "try_into", "default"] {
        let edit = format!("{before} impl Frame {{ pub fn {name}(&self) -> u8 {{ 1 }} }}");
        let patch = revision(before, &edit).unwrap();
        assert!(patch.code.contains(&format!("let _ = Frame :: {name} ;")));
    }
    for attr in ["#[doc(hidden)]", "#[doc = include_str!(\"missing.txt\")]"] {
        for edit in [
            format!("{before} {attr} impl Frame {{ fn fresh(&self) {{}} }}"),
            format!("{before} impl Frame {{ {attr} fn fresh(&self) {{}} }}"),
        ] {
            assert!(revision(before, &edit).is_err(), "{edit}");
        }
    }
}
