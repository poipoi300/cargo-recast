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
