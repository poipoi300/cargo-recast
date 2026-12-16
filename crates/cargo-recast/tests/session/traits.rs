use super::*;

const APP: &str = r#"#![forbid(unsafe_code)]
mod view;
mod ui {
    pub trait Frame {
        fn update(&mut self, input: &str) -> String;
        fn title(&self) -> &'static str { "Settings" }
    }
    pub trait Other { fn update(&self) -> u32; }
}

fn main() {
    let mut app: Box<dyn ui::Frame> = Box::new(view::Model { x: 41 });
    println!("{}",app.update("start"));
    for input in std::io::stdin().lines().map_while(Result::ok) {
        if input == "quit" { break; }
        println!("{}", app.update(&input));
    }
}
"#;

const PANEL: &str = r#"pub struct Model { pub x: u32 }
impl crate::ui::Frame for Model {
    fn update(&mut self, input: &str) -> String {
        self.x += 1;
        format!("{}:{}:{}:{}", self.title(), self.x, input, crate::ui::Other::update(self))
    }
}
impl crate::ui::Other for Model {
    fn update(&self) -> u32 { 7 }
}
"#;

#[test]
fn an_existing_trait_object_dispatches_to_the_new_frame() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/main.rs"), APP).unwrap();
    fs::write(root.join("src/view.rs"), PANEL).unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "Settings:42:start:7");
    let baseline = json(&root, "status");
    let next = PANEL.replace("+= 1", "+= 2").replace("{ 7 }", "{ 8 }");
    live.save(&next);
    let report = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(report["status"], "updated", "{report}");
    assert_eq!(report["pid"], baseline["pid"]);
    assert_eq!(report["changed"], 2);
    assert_eq!(
        report["functions"][0],
        "view::<Model as crate::ui::Frame>::update"
    );
    assert_eq!(
        report["functions"][1],
        "view::<Model as crate::ui::Other>::update"
    );
    live.input("click");
    assert_eq!(live.frame(), "Settings:44:click:8");
    live.save(&next.replace("self.x += 2", "self.x += missing"));
    let err = live.result(|r| r["error"].is_string());
    assert_eq!(err["status"], "rejected", "{err}");
    assert!(err["error"].as_str().unwrap().contains("view.rs:4"));
    live.input("next");
    assert_eq!(live.frame(), "Settings:46:next:8");
    live.save(PANEL);
    live.result(|r| r["loaded"] == 2);
    live.input("back");
    assert_eq!(live.frame(), "Settings:47:back:7");
}

#[test]
fn trait_signatures_and_associated_types_stay_in_the_host() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/main.rs"), APP).unwrap();
    let view = format!(
        r#"{PANEL}
impl Iterator for Model {{
    type Item = u32;
    fn next(&mut self) -> Option<Self::Item> {{ Some(self.x) }}
}}
impl std::fmt::Display for Model {{
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{
        write!(out, "Frame")
    }}
}}
"#
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "Settings:42:start:7");
    let updated = view
        .replace("self.title()", "self")
        .replace("out, \"Frame\"", "out, \"Panel\"");
    live.save(&updated);
    let report = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(report["status"], "updated", "{report}");
    live.input("move");
    assert_eq!(live.frame(), "Panel:43:move:7");
    live.save(&updated.replace("Some(self.x)", "Some(99)"));
    let frozen = live.result(|r| r["error"].is_string() || r["loaded"] == 2);
    assert_eq!(frozen["status"], "rebuild_required", "{frozen}");
    live.input("stay");
    assert_eq!(live.frame(), "Panel:44:stay:7");
}

#[test]
fn trait_bodies_resolve_associated_types_in_expressions_and_macros() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/main.rs"), APP).unwrap();
    let view = format!(
        "{PANEL}{}",
        r#"
impl Iterator for Model {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        let value: Option<Self::Item> = Some(self.x);
        value
    }
}
mod inner {
    enum Local { Ready }
    impl super::super::ui::Other for Local {
        fn update(&self) -> u32 { Self::NAME }
    }
    impl Local { const NAME: u32 = 12; }
    pub fn label() -> u32 { super::super::ui::Other::update(&Local::Ready) }
}
"#
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "Settings:42:start:7");
    let updated = view
        .replace("Some(self.x)", "Some(99)")
        .replace("{ 7 }", "{ let mut m = Model { x: 2 }; m.next().unwrap() }");
    live.save(&updated);
    let typed = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(typed["status"], "updated", "{typed}");
    live.input("one");
    assert_eq!(live.frame(), "Settings:43:one:99");

    let macros = updated.replace(
        "let value: Option<Self::Item> = Some(99);",
        "let value = vec![Self::Item::default(), self.x].pop();",
    );
    live.save(&macros);
    let using_macro = live.result(|r| r["loaded"] == 2 || r["error"].is_string());
    assert_eq!(using_macro["status"], "updated", "{using_macro}");
    live.input("two");
    assert_eq!(live.frame(), "Settings:44:two:2");

    live.save(
        &view
            .replace("Self::NAME", "Self::NAME + 1")
            .replace("{ 7 }", "{ inner::label() }"),
    );
    let next = live.result(|r| r["loaded"] == 3 || r["error"].is_string());
    assert_eq!(next["status"], "updated", "{next}");
    assert_eq!(next["changed"], 3);
    live.input("click");
    assert_eq!(live.frame(), "Settings:45:click:13");
}

#[test]
fn qualified_self_in_a_signature_does_not_break_host_startup() {
    let temp = project(false);
    let root = temp.path().join("main");
    let contract = "mod fixed { pub trait Array { const LEN: usize; fn data(&self) -> [u8; 4]; } }";
    fs::write(root.join("src/main.rs"), format!("{APP}\n{contract}")).unwrap();
    let view = format!(
        "{PANEL}{}",
        r#"
impl Iterator for Model {
    type Item = u32;
    fn next(&mut self) -> Option<<Self>::Item> { Some(self.x) }
}
impl crate::fixed::Array for Model {
    const LEN: usize = 4;
    fn data(&self) -> [u8; <Self>::LEN] { [1; 4] }
}
"#
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let live = Live::start(&root, false);
    assert_eq!(live.frame(), "Settings:42:start:7");
    let report = json(&root, "status");
    assert_eq!(report["available"], 2, "{report}");
    live.save(&view.replace("[1; 4]", "[9; 4]"));
    assert_eq!(
        live.result(|r| r["status"] != "running" && r["status"] != "activating")["status"],
        "rebuild_required"
    );
}

#[test]
fn generated_trait_scope_keeps_the_original_block_and_lints() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(
        root.join("src/main.rs"),
        format!("#![forbid(unused_braces, non_local_definitions)]\n{APP}"),
    )
    .unwrap();
    let view = PANEL.replace(
        "impl crate::ui::Other",
        "#[deny(unused_imports)] impl crate::ui::Other",
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "Settings:42:start:7");
    live.save(
        &view
            .replace("{ 7 }", "{ 23 }")
            .replace("self.title()", "self.title().to_uppercase()"),
    );
    let active = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(active["status"], "updated", "{active}");
    live.input("click");
    assert_eq!(live.frame(), "SETTINGS:43:click:23");
}

#[test]
fn an_impl_using_default_trait_parameters_can_use_its_own_output_type() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/main.rs"), APP).unwrap();
    let view = format!(
        "{PANEL}{}",
        r#"
impl std::ops::Add for Model {
    type Output = u32;
    fn add(self, other: Self) -> u32 {
        let result = vec![Self::Output::default(), self.x + other.x];
        result[1]
    }
}
"#
    );
    fs::write(root.join("src/view.rs"), &view).unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "Settings:42:start:7");
    live.save(
        &view
            .replace("self.x + other.x", "self.x * other.x")
            .replace("{ 7 }", "{ Model { x: 3 } + Model { x: 4 } }"),
    );
    let next = live.result(|r| r["loaded"] == 1 || r["error"].is_string());
    assert_eq!(next["status"], "updated", "{next}");
    live.input("click");
    assert_eq!(live.frame(), "Settings:43:click:12");
}

#[test]
fn trait_edits_resolve_qself_and_struct_constructors_in_their_own_trait() {
    let temp = project(false);
    let root = temp.path().join("main");
    fs::write(root.join("src/main.rs"), APP).unwrap();
    let before = format!(
        "{PANEL}{}",
        r#"
pub struct Named { x: u32 }
pub trait Maker { type Out; type Rec; fn make(&self) -> u32; }
impl Maker for Model {
    type Out = u32;
    type Rec = Named;
    fn make(&self) -> u32 {
        let value = <Self>::Out::default();
        Self::Rec { x: value + 1 }.x
    }
}"#
    );
    fs::write(root.join("src/view.rs"), &before).unwrap();
    let mut live = Live::start(&root, false);
    assert_eq!(live.frame(), "Settings:42:start:7");
    live.save(
        &before
            .replace("{ 7 }", "{ self.make() }")
            .replace("value + 1", "value + 4"),
    );
    let result = live.result(|r| r["status"] != "running" && r["status"] != "activating");
    assert_eq!(result["status"], "updated", "{result}");
    live.input("step");
    assert_eq!(live.frame(), "Settings:43:step:4");
}
