//! Compare revisions with how an ordinary Rust binary resolves new names.
use super::*;

fn start(source: &str) -> (TempDir, Live) {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/view.rs"), source).unwrap();
    (temp, Live::start(&root, false))
}

fn normal_run(root: &Path) -> Output {
    command("cargo", root)
        .args(["run", "--offline", "--locked", "--quiet", "--", "--once"])
        .output()
        .unwrap()
}

#[test]
fn an_added_import_must_not_change_trait_lookup_in_a_resident_caller() {
    for name in ["both", "r#both"] {
        check_import(name);
    }
}

fn check_import(name: &str) {
    let original = r#"
    pub mod source {
        pub fn both() -> &'static str { "value" }
        #[allow(non_camel_case_types)]
        pub trait both { fn tag(&self) -> &'static str { "direct" } }
    }
    struct Inner;
    struct Outer(Inner);
    impl std::ops::Deref for Outer {
        type Target = Inner;
        fn deref(&self) -> &Inner { &self.0 }
    }
    trait Base { fn tag(&self) -> &'static str { "via deref" } }
    impl Base for Inner {}
    impl source::both for Outer {}
    fn untouched() -> &'static str { Outer(Inner).tag() }
    fn edited() -> &'static str { "start" }
    pub fn draw(_world: &mut crate::World) -> String { format!("{}:{}", untouched(), edited()) }
    "#;
    let original = original.replace("fn both()", &format!("fn {name}()"));
    let (_temp, live) = start(&original);
    assert_eq!(live.frame(), "via deref:start");
    let edit = format!(
        "use crate::view::source::{name} as fresh_value;\n{}",
        original.replace("\"start\"", "fresh_value()")
    );
    live.save(&edit);
    let result = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(output(normal_run(&live.root)), "direct:value");
    assert_eq!(result["status"], "rebuild_required", "{result}");
    assert!(result["error"].as_str().unwrap().contains("fresh_value"));
    live.save(&original.replace("\"start\"", "\"recovered\""));
    assert_eq!(live.frame(), "via deref:recovered");
}

#[test]
fn previously_used_helpers_survive_an_unrelated_partial_revision() {
    let source = r#"
    mod model {
        #![deny(dead_code)]
        pub struct Panel;
    }
    fn label() -> u32 { 1 }
    fn counter() -> u32 { 20 }
    pub fn draw(_world: &mut crate::World) -> String { format!("{}:{}", label(), counter()) }
    "#;
    let (_temp, live) =
        start(&source.replace("pub struct Panel;", "#[allow(dead_code)] pub struct Panel;"));
    assert_eq!(live.frame(), "1:20");
    let rev = source
        .replace(
            "pub struct Panel;",
            r#"
        #[allow(dead_code)] pub struct Panel;
        impl Panel { pub(super) fn fresh_val(&self) -> u32 { 2 } }
        #[deny(dead_code)] pub(crate) fn fresh_gen<T>(x:T) -> T { x }"#,
        )
        .replace("{ 1 }", "{ model::fresh_gen(model::Panel.fresh_val()) }");
    live.save(&rev);
    let first = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(first["status"], "updated", "{first}");
    assert_eq!(live.frame(), "2:20");
    live.save(&rev.replace("{ 20 }", "{ 30 }"));
    let second =
        live.result(|r| r["status"] != "activating" && r["attempted"] != first["attempted"]);
    assert_eq!(output(normal_run(&live.root)), "2:30");
    assert_eq!(second["status"], "updated", "{second}");
    assert_eq!(second["changed"], 1);
    assert_eq!(live.frame(), "2:30");
}

#[test]
fn extension_lints_and_must_use_apply_to_the_right_parts_of_the_method() {
    let initial = r#"#![deny(unused_variables,unused_must_use)]
    pub struct Pane;
    pub fn draw(_world: &mut crate::World) -> String { "first".into() }
    "#;
    let (_temp, live) = start(initial);
    assert_eq!(live.frame(), "first");
    let good = format!(
        "{}{}",
        initial.replace("\"first\".into()", "Pane.next_value(3)"),
        r#"
        impl Pane {
            #[expect(unused_variables)]
            #[must_use]
            pub fn next_value(&self, n: u32) -> String { "second".into() }
        }
    "#
    );
    live.save(&good);
    let active = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(active["status"], "updated", "{active}");
    assert_eq!(live.frame(), "second");
    live.save(&good.replace(
        "Pane.next_value(3)",
        "Pane.next_value(1); Pane.next_value(3)",
    ));
    let rejected =
        live.result(|r| r["status"] != "activating" && r["attempted"] != active["attempted"]);
    assert_eq!(rejected["status"], "rejected", "{rejected}");
    assert!(
        rejected["error"]
            .as_str()
            .unwrap()
            .contains("unused_must_use")
    );
    assert_eq!(rejected["loaded"], 1);
}

#[test]
fn missing_documentation_does_not_turn_into_an_unchanged_edit() {
    let temp = project(false);
    let root = temp.path().join("main");
    let before = "#![deny(missing_docs)]\n//! UI.\n/// Draw.\npub fn draw(_world: &mut crate::World) -> String { \"ok\".into() }";
    fs::write(root.join("src/view.rs"), before).unwrap();
    fs::write(
        root.join("src/main.rs"),
        MAIN.replace("mod view;", "/// View.\npub mod view;"),
    )
    .unwrap();
    let live = Live::start(&root, false);
    assert_eq!(live.frame(), "ok");
    live.save(&before.replace("/// Draw.", "/// Render."));
    let docs = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(docs["status"], "unchanged", "{docs}");
    live.save(&before.replace("/// Draw.", ""));
    let removed =
        live.result(|r| r["status"] != "activating" && r["attempted"] != docs["attempted"]);
    assert!(!normal_run(&root).status.success());
    assert_eq!(removed["status"], "rebuild_required", "{removed}");
    assert_eq!(removed["running"], docs["running"]);
    assert!(removed["error"].as_str().unwrap().contains("missing_docs"));
}

#[test]
fn private_items_in_a_strict_docs_module_are_not_new_public_api() {
    let original = format!("#![deny(missing_docs)]\n{VIEW}");
    let (_temp, live) = start(&original);
    assert!(live.frame().contains("Sound"));
    live.save(&original.replace("Sound", "Updated"));
    assert!(live.frame().contains("Updated"));
}

#[test]
fn cargo_documentation_rules_apply_to_source_instead_of_generated_symbols() {
    let temp = project(false);
    let root = temp.path().join("main");
    let manifest = root.join("Cargo.toml");
    let contents = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!("{contents}\n[lints.rust]\nmissing_docs = 'forbid'\n"),
    )
    .unwrap();
    fs::write(
        root.join("src/main.rs"),
        MAIN.replace("mod view;", "/// Interface.\npub mod view;"),
    )
    .unwrap();
    let view = VIEW.replace("pub fn draw", "/// Render.\npub fn draw");
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    assert!(live.frame().contains("Sound"));
    live.save(&view.replace("Sound", "Player"));
    let first = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(first["status"], "updated", "{first}");
    assert!(live.frame().contains("Player"));
    live.save(VIEW);
    let report = live.result(|r| r["error"].is_string() || r["loaded"] == 2);
    assert_eq!(report["status"], "rebuild_required", "{report}");
    assert!(report["error"].as_str().unwrap().contains("missing_docs"));
}

#[test]
fn an_included_caller_cannot_keep_using_a_shadowed_trait_method() {
    for (include, contents) in [
        (
            r#"use std::include as inc; inc!("more.rs");"#,
            "fn caption() -> &'static str { view::Caption.prior_label() }",
        ),
        (
            r#"std::r#include!("more.rs");"#,
            "fn caption() -> &'static str { view::Caption.prior_label() }",
        ),
        (
            r#"macro_rules! run_inc { ($m:ident) => { $m!("more.rs"); }; } run_inc!(include);"#,
            "fn caption() -> &'static str { view::Caption.prior_label() }",
        ),
        (
            r#"include!(concat!("more", ".rs"));"#,
            "fn caption() -> &'static str { view::Caption.prior_label() }",
        ),
        (
            r#"std::include!("more.rs");"#,
            "fn caption() -> &'static str { view::Caption.prior_label() }",
        ),
        (
            r#"fn caption() -> &'static str { include!("more.rs") }"#,
            "view::Caption.prior_label()",
        ),
    ] {
        let temp = project(false);
        let root = temp.path().join("main");
        let main = format!("{MAIN}\nuse recast_dashboard::Text;\n{include}");
        let hidden = r#"
            pub trait Text { fn prior_label(&self) -> &'static str { "resident" } }
            impl<T> Text for T {}
        "#;
        let view = r#"
            pub struct Caption;
            pub fn draw(_world: &mut crate::World) -> String { crate::caption().into() }
        "#;
        fs::write(root.join("src/main.rs"), main).unwrap();
        fs::write(root.join("src/lib.rs"), hidden).unwrap();
        fs::write(root.join("src/more.rs"), contents).unwrap();
        fs::write(root.join("src/view.rs"), view).unwrap();
        let live = Live::start(&root, false);
        assert_eq!(live.frame(), "resident");
        live.save(&format!(
            "{view}\nimpl Caption {{ pub fn prior_label(&self) -> &'static str {{ \"new\" }} }}"
        ));
        let result = live.result(|r| r["status"] != "running" && r["status"] != "activating");
        assert_eq!(output(normal_run(&root)), "new");
        assert_eq!(result["status"], "rebuild_required", "{include} {result}");
        assert_eq!(result["loaded"], 0);
    }
}

#[test]
fn extension_declarations_respect_public_docs_and_local_lints() {
    let temp = project(false);
    let root = temp.path().join("main");
    let before = r#"#![deny(missing_docs, non_snake_case)]
    //! Render.
    /// A widget.
    pub struct Pane;
    /// Paint.
    pub fn draw(_world: &mut crate::World) -> String { "start".into() }
    "#;
    fs::write(root.join("src/view.rs"), before).unwrap();
    fs::write(
        root.join("src/main.rs"),
        MAIN.replace("mod view;", "/// View.\npub mod view;"),
    )
    .unwrap();
    let live = Live::start(&root, false);
    assert_eq!(live.frame(), "start");
    let good = format!(
        "{}\nimpl Pane {{\n/// Caption.\n#[allow(non_snake_case)] pub fn freshCaption(&self) -> String {{ \"caption\".into() }} }}",
        before.replace("\"start\".into()", "Pane.freshCaption()")
    );
    let missing = good.replace("/// Caption.", "");
    live.save(&missing);
    let first = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert!(!normal_run(&root).status.success());
    assert!(
        first["error"]
            .as_str()
            .is_some_and(|s| s.contains("missing_docs")),
        "{first}"
    );
    live.save(&good);
    let second =
        live.result(|r| r["status"] != "activating" && r["attempted"] != first["attempted"]);
    assert_eq!(second["status"], "updated", "{second}");
    assert_eq!(live.frame(), output(normal_run(&root)));
    live.save(&missing);
    let third =
        live.result(|r| r["status"] != "activating" && r["attempted"] != second["attempted"]);
    assert!(
        third["error"]
            .as_str()
            .is_some_and(|s| s.contains("missing_docs")),
        "{third}"
    );
    assert_eq!(third["running"], second["running"]);
}

#[test]
fn existing_function_expectations_and_nonstandard_extension_names() {
    let source = r#"#![deny(non_snake_case, unused_variables)]
        pub struct Pane;
        #[expect(unused_variables)]
        fn title(unused: u8) -> String { "start".into() }
        pub fn draw(_world: &mut crate::World) -> String { title(1) }"#;
    let (_temp, live) = start(source);
    assert_eq!(live.frame(), "start");
    let edit = format!(
        "{}\nimpl Pane {{ #[allow(non_snake_case)] pub fn freshCaption(&self) -> String {{ \"new\".into() }} }}",
        source.replace("\"start\".into()", "Pane.freshCaption()")
    );
    live.save(&edit);
    let result = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(result["status"], "updated", "{result}");
    assert_eq!(live.frame(), output(normal_run(&live.root)));
}

#[test]
fn extension_trait_collisions_report_the_rebuild_boundary() {
    for (name, declaration) in [
        ("clone", "#[derive(Clone)] pub struct Pane;"),
        ("clone_into", "#[derive(Clone)] pub struct Pane;"),
        ("into", "pub struct Pane;"),
        (
            "count",
            "pub struct Pane; impl Iterator for Pane { type Item = (); fn next(&mut self) -> Option<()> { None } }",
        ),
    ] {
        let initial = format!(
            "{declaration}\npub fn draw(_world: &mut crate::World) -> String {{ \"first\".into() }}"
        );
        let (_temp, live) = start(&initial);
        assert_eq!(live.frame(), "first");
        let edit = format!(
            "{}\nimpl Pane {{ pub fn {name}(self) -> String {{ \"second\".into() }} }}",
            initial.replace("\"first\".into()", &format!("Pane.{name}()"))
        );
        live.save(&edit);
        let result = live.result(|r| r["status"] != "running" && r["status"] != "activating");
        assert_eq!(output(normal_run(&live.root)), "second");
        assert_eq!(result["status"], "rebuild_required", "{name} {result}");
        assert!(result["error"].as_str().unwrap().contains(name));
    }
}

#[test]
fn generated_slots_need_neither_unused_lifetimes_nor_public_debug_impls() {
    let temp = project(false);
    let root = temp.path().join("main");
    let main = r#"#![forbid(single_use_lifetimes, missing_debug_implementations)]
        mod view;
        fn main() {
            println!("{}", view::label());
            for input in std::io::stdin().lines().map_while(Result::ok) {
                if input == "quit" {break}
                println!("{}", view::label());
            }
        }"#;
    let view = r#"struct Panel;
        impl Panel { fn number(&self) -> u32 { 1 } }
        pub fn label() -> u32 { Panel.number() }"#;
    fs::write(root.join("src/main.rs"), main).unwrap();
    fs::write(root.join("src/view.rs"), view).unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "1");
    live.save(&view.replace("{ 1 }", "{ 2 }"));
    let active = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(active["status"], "updated", "{active}");
    live.input("advance");
    assert_eq!(live.frame(), "2");
}

#[test]
fn an_added_helper_keeps_its_inner_attributes_only_inside_the_body() {
    let original = "pub fn draw(_world: &mut crate::World) -> String { \"start\".into() }";
    let (_temp, live) = start(original);
    assert_eq!(live.frame(), "start");
    let edited = format!(
        "{}\n#[deny(dead_code)] fn fresh_helper() -> String {{ #![allow(unused_variables)] let unused = 1; \"next\".into() }}",
        original.replace("\"start\".into()", "fresh_helper()")
    );
    live.save(&edited);
    let result = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(output(normal_run(&live.root)), "next");
    assert_eq!(result["status"], "updated", "{result}");
    assert_eq!(live.frame(), "next");
}

#[test]
fn naming_expectations_only_apply_to_the_original_declaration() {
    let original = r#"#![deny(non_snake_case, unfulfilled_lint_expectations)]
        pub struct Pane;
        impl Pane {
            #[expect(non_snake_case)]
            fn oldCaption(&self) -> String { "start".into() }
        }
        pub fn draw(_world: &mut crate::World) -> String { Pane.oldCaption() }"#;
    let (_temp, live) = start(original);
    assert_eq!(live.frame(), "start");
    let edited = original.replace("start", "updated");
    live.save(&edited);
    let first = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(output(normal_run(&live.root)), "updated");
    assert_eq!(first["status"], "updated", "{first}");
    assert_eq!(live.frame(), "updated");
    live.save(&format!("{}\nimpl Pane {{ #[expect(non_snake_case)] pub fn freshCaption(&self) -> String {{ \"new\".into() }} }}", edited.replace("Pane.oldCaption()", "Pane.freshCaption()")));
    let second =
        live.result(|r| r["status"] != "activating" && r["attempted"] != first["attempted"]);
    assert_eq!(output(normal_run(&live.root)), "new");
    assert_eq!(second["status"], "updated", "{second}");
    assert_eq!(live.frame(), "new");
}

#[test]
fn deprecated_extension_uses_the_callers_lint_policy() {
    let temp = project(false);
    let root = temp.path().join("main");
    let manifest = root.join("Cargo.toml");
    let old = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!("{old}\n[lints.rust]\ndeprecated = \"deny\"\n"),
    )
    .unwrap();
    let original = r#"pub struct Pane;
        #[allow(deprecated)]
        pub fn draw(_world: &mut crate::World) -> String { "start".into() }"#;
    fs::write(root.join("src/view.rs"), original).unwrap();
    let live = Live::start(&root, false);
    assert_eq!(live.frame(), "start");
    live.save(&format!(
        "{}\nimpl Pane {{ #[deprecated] pub fn fresh_old(&self) -> String {{ \"old\".into() }} }}",
        original.replace("\"start\".into()", "Pane.fresh_old()")
    ));
    let first = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(output(normal_run(&root)), "old");
    assert_eq!(first["status"], "updated", "{first}");
    assert_eq!(live.frame(), "old");
}

#[test]
fn a_trait_imported_by_a_caller_can_conflict_with_an_extension() {
    let original = r#"#[derive(Debug)] pub struct Pane;
        pub fn draw(_world: &mut crate::World) -> String { "start".into() }"#;
    let (_temp, live) = start(original);
    assert_eq!(live.frame(), "start");
    live.save(&format!(
        "{}\nimpl Pane {{ pub fn fmt(&self) -> String {{ \"new\".into() }} }}",
        original.replace("\"start\".into()", "use std::fmt::Debug; Pane.fmt()")
    ));
    let first = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(output(normal_run(&live.root)), "new");
    assert_eq!(first["status"], "rebuild_required", "{first}");
    assert!(first["error"].as_str().unwrap().contains("fmt"), "{first}");
}

#[test]
fn trait_body_on_a_dynamically_sized_struct() {
    let original = r#"#[repr(transparent)] pub struct Text(str);
        pub trait Label { fn width(&self) -> usize; }
        impl Label for Text { fn width(&self) -> usize { self.0.len() } }
        pub fn draw(_world: &mut crate::World) -> String {
            let word: &str = "field";
            // SAFETY: Text is transparent over str with the same lifetime.
            let value = unsafe { &*(word as *const str as *const Text) };
            value.width().to_string()
        }"#;
    let (_temp, live) = start(original);
    assert_eq!(live.frame(), "5");
    live.save(&original.replace("self.0.len()", "self.0.len() + 10"));
    let first = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(output(normal_run(&live.root)), "15");
    assert_eq!(first["status"], "updated", "{first}");
    assert_eq!(live.frame(), "15");
}
