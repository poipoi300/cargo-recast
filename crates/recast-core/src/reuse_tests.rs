use super::*;

fn source_files() -> Sources {
    Sources::from([
        (
            "main.rs".into(),
            "mod controls; mod panel; fn tail() -> u8 { 3 } fn main() {}".into(),
        ),
        (
            "controls.rs".into(),
            "mod keys; pub fn key() -> u8 { keys::read() }".into(),
        ),
        (
            "controls/keys.rs".into(),
            "pub fn read() -> u8 { 1 }".into(),
        ),
        ("panel.rs".into(), "pub fn draw() -> u8 { 2 }".into()),
    ])
}

fn cached(base: &Index, previous: &Index, files: &Sources) -> Program {
    base.candidate_reusing(Path::new("main.rs"), previous, files)
        .unwrap()
}

#[test]
fn skip_untouched_subtrees_and_keep_the_original_slot_positions() {
    let source = source_files();
    let mut next = source.clone();
    let entry = Path::new("main.rs");
    let base = Program::parse(entry, &source).unwrap().index;
    next.insert("panel.rs".into(), "pub fn draw() -> u8 { 9 }".into());
    let edit = cached(&base, &base, &next);
    assert_eq!(edit.slots.len(), 4);
    assert!(edit.slots[0].is_none() && edit.slots[1].is_none());
    for file in ["controls.rs", "controls/keys.rs"] {
        let path = Path::new(file);
        assert!(Arc::ptr_eq(&base.shape[path], &edit.index.shape[path]));
    }
    let full = base.candidate(entry, &next).unwrap();
    let compact = base.changes(&base, &edit).unwrap();
    let ordinary = base.changes(&base, &full).unwrap();
    assert_eq!(compact.code, ordinary.code);
    assert_eq!(compact.modules, ordinary.modules);
    assert_eq!(compact.changed, ["panel::draw"]);
    let reverted = cached(&base, &edit.index, &source);
    let reset = base.changes(&edit.index, &reverted).unwrap();
    assert_eq!(reset.changed, ["panel::draw"]);
    assert!(reset.modules[Path::new("panel.rs")].contains("None"));
}

#[test]
fn a_leaf_edit_reaches_the_host_and_a_shape_edit_is_never_reused() {
    let source = source_files();
    let mut next = source.clone();
    let entry = Path::new("main.rs");
    let base = Program::parse(entry, &source).unwrap().index;
    next.insert(
        "controls/keys.rs".into(),
        "pub fn read() -> u8 { 8 }".into(),
    );
    let edit = cached(&base, &base, &next);
    assert!(edit.slots[2].is_none());
    let patch = base.changes(&base, &edit).unwrap();
    assert_eq!(patch.changed, ["controls::keys::read"]);
    next.insert(
        "controls/keys.rs".into(),
        "pub fn read() -> u32 { 8 }".into(),
    );
    let incompatible = cached(&base, &edit.index, &next);
    assert!(base.changes(&edit.index, &incompatible).is_err());
    next.insert("main.rs".into(), "fn extra(x:u8) -> u8 { x } mod controls; mod panel; fn tail() -> u8 { extra(7) } fn main(){}".into());
    next.insert(
        "controls/keys.rs".into(),
        "pub fn read() -> u8 { 8 }".into(),
    );
    let helper = cached(&base, &edit.index, &next);
    assert_eq!(
        base.changes(&edit.index, &helper).unwrap().changed,
        ["controls::keys::read", "tail", "extra"]
    );
}

#[test]
fn macro_use_and_restricted_exports_prevent_subtree_reuse() {
    let mut source = source_files();
    source.insert(
        "controls.rs".into(),
        "#[macro_use] mod keys; pub fn key() -> u8 { value!() }".into(),
    );
    source.insert(
        "controls/keys.rs".into(),
        "macro_rules! value { () => {3} }".into(),
    );
    source.insert(
        "panel.rs".into(),
        "pub(crate) use crate::controls::key; pub fn draw() -> u8 { key() }".into(),
    );
    let base = Program::parse(Path::new("main.rs"), &source).unwrap().index;
    let mut next = source.clone();
    next.insert(
        "main.rs".into(),
        source[Path::new("main.rs")].replace("{ 3 }", "{ panel::key() }"),
    );
    let edit = cached(&base, &base, &next);
    let patch = base.changes(&base, &edit).unwrap();
    assert_eq!(patch.modules.len(), 3);
    assert_eq!(patch.changed, ["tail"]);
}

#[test]
fn restore_import_visibility_and_preserve_included_resources() {
    let mut source = source_files();
    source.insert("controls.rs".into(), "mod keys; use crate::controls::keys::read; pub fn key() -> u8 { read() } const DATA: &str = include_str!(\"data.txt\");".into());
    source.insert("data.txt".into(), "hello".into());
    let base = Program::parse(Path::new("main.rs"), &source).unwrap().index;
    let mut next = source.clone();
    next.insert(
        "panel.rs".into(),
        "use crate::controls::key as current; pub fn draw() -> u8 { current() }".into(),
    );
    let edit = cached(&base, &base, &next);
    assert!(edit.slots[0].is_none());
    assert_eq!(base.changes(&base, &edit).unwrap().changed.len(), 2);
    next.insert("data.txt".into(), "updated".into());
    let resource = cached(&base, &edit.index, &next);
    assert!(base.changes(&edit.index, &resource).is_err());
    next.insert("data.txt".into(), "hello".into());
    next.insert(
        "panel.rs".into(),
        "use crate::controls::keys::read as current; pub fn draw() -> u8 { current() }".into(),
    );
    let private = cached(&base, &edit.index, &next);
    assert!(base.changes(&edit.index, &private).is_err());
}

#[test]
fn a_removed_function_cannot_shift_the_next_modules_slots() {
    let mut source = source_files();
    let entry = Path::new("main.rs");
    let base = Program::parse(entry, &source).unwrap().index;
    source.insert("controls.rs".into(), "mod keys;".into());
    let edit = cached(&base, &base, &source);
    let full = base.candidate(entry, &source).unwrap();
    assert_eq!(edit.index.functions, full.index.functions);
    assert_eq!(edit.index.bodies, full.index.bodies);
    assert!(base.changes(&base, &edit).is_err());
}

#[test]
fn a_parent_edit_controls_visibility_of_a_reused_child() {
    let entry = Path::new("main.rs");
    for (before, after) in [("", "pub "), ("pub ", "")] {
        let mut original = source_files();
        original.insert("controls.rs".into(), format!("{before}mod keys;"));
        let base = Program::parse(entry, &original).unwrap().index;
        let mut next = original;
        next.insert("controls.rs".into(), format!("{after}mod keys;"));
        next.insert(
            "panel.rs".into(),
            "use crate::controls::keys::read as key_value; pub fn draw() -> u8 { key_value() }"
                .into(),
        );
        let full = base.candidate(entry, &next).unwrap();
        let reused = cached(&base, &base, &next);
        assert!(reused.slots[0].is_none());
        let message = |edit| base.changes(&base, edit).err().unwrap().to_string();
        assert_eq!(message(&reused), message(&full));
    }
}

#[test]
fn a_skipped_module_cannot_mask_a_revert_from_another_active_revision() {
    let source = source_files();
    let base = Program::parse(Path::new("main.rs"), &source).unwrap().index;
    let skipped = cached(&base, &base, &source);
    let mut changed = source.clone();
    changed.insert("panel.rs".into(), "pub fn draw() -> u8 { 9 }".into());
    let active = cached(&base, &base, &changed);
    assert!(base.changes(&active.index, &skipped).is_err());
}
