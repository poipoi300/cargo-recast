use super::*;

#[test]
fn removals_are_local_and_deterministic() {
    use Resolution::*;
    let mut page = Selection::new("settings/audio/device");
    assert_eq!(
        page.reconcile(&["settings/audio/device", "help"], Some("help")),
        Kept
    );
    assert_eq!(
        page.reconcile(&["settings", "settings/audio"], None),
        Parent
    );
    assert_eq!(page.path(), "settings/audio");
    assert_eq!(
        page.reconcile(&["settings", "help"], Some("help")),
        Fallback
    );
    assert_eq!(page.path(), "help");
    assert_eq!(page.reconcile(&["settings"], Some("retired")), Root);
    assert_eq!(page.path(), "");
    assert_eq!(page.reconcile(&[], None), Kept);
}

#[test]
fn a_new_field_is_lazy_and_a_type_change_only_resets_that_field() {
    let mut fields = Fields::default();
    *fields.field::<i32>("player.x") += 7;
    *fields.with("volume", || 9_u32) += 1;
    assert_eq!(
        *fields.with("volume", || -> u32 { panic!("already set") }),
        10
    );
    assert!(fields.take_reset().is_none());
    assert_eq!(fields.with("volume", || "default".to_owned()), "default");
    let reset = fields.take_reset().unwrap();
    assert_eq!(reset.key, "volume");
    assert_eq!(reset.previous, "u32");
    assert!(reset.current.ends_with("String"));
    assert!(fields.take_reset().is_none());
    assert_eq!(*fields.field::<i32>("player.x"), 7);
    fields.retain(|key| key.starts_with("player."));
    assert!(fields.get::<String>("volume").is_none());
}

#[test]
fn migration_is_idempotent_and_forks_only_clone_changed_values() {
    let mut live = Fields::default();
    *live.field::<u8>("knob") = 75;
    *live.field::<i32>("x") = 20;
    let mut agent = live.clone();
    assert!(std::ptr::eq(
        live.get::<u8>("knob").unwrap(),
        agent.get::<u8>("knob").unwrap()
    ));
    *agent.field::<i32>("x") += 10;
    assert_eq!(live.get("x"), Some(&20));
    assert_eq!(agent.get("x"), Some(&30));
    assert!(agent.migrate("knob", |v: &u8| f32::from(*v) / 100.));
    assert!(!agent.migrate("knob", |_: &u8| 0f32));
    assert_eq!(agent.get("knob"), Some(&0.75_f32));
    assert_eq!(live.get("knob"), Some(&75u8));
    assert!(agent.take_reset().is_none());
    assert!(!agent.migrate("missing", |_: &u8| 0f32));
}

#[test]
fn invalid_preview_roots_never_create_unmanaged_files() {
    let root = std::env::temp_dir().join(format!("recast-missing-{}", std::process::id()));
    for path in [std::path::PathBuf::new(), "relative".into(), root.clone()] {
        let preview = Session {
            live: None,
            preview: Some(path),
        };
        assert!(preview.is_preview());
        assert!(preview.preview_dir().is_err());
        assert!(preview.restore().is_err());
    }
    assert!(!root.exists());
    std::fs::create_dir(&root).unwrap();
    let preview = Session {
        live: None,
        preview: Some(root.clone()),
    };
    std::fs::write(root.join("files"), b"reserved").unwrap();
    assert!(preview.preview_dir().is_err());
    assert_eq!(std::fs::read(root.join("files")).unwrap(), b"reserved");
    #[cfg(unix)]
    {
        std::fs::remove_file(root.join("files")).unwrap();
        std::os::unix::fs::symlink(std::env::temp_dir(), root.join("files")).unwrap();
        assert!(preview.preview_dir().is_err());
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        for dir in [alias.clone(), alias.join("")] {
            let linked = Session {
                live: None,
                preview: Some(dir),
            };
            assert!(linked.restore().is_err());
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn two_previews_get_only_the_exported_bytes() {
    let root = std::env::temp_dir().join(format!("recast-state-{}", std::process::id()));
    let requests = root.join("requests");
    let live = Session {
        live: Some(root.clone()),
        preview: None,
    };
    assert!(live.restore().unwrap().is_none());
    assert_eq!(live.preview_dir().unwrap(), None);
    assert!(!live.is_preview());
    std::fs::create_dir_all(&requests).unwrap();
    let a = requests.join("preview-a");
    let b = requests.join("preview-b");
    assert_eq!(live.offer(|| panic!("lazy")).unwrap(), 0);
    for dir in [&a, &b] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("request"), []).unwrap();
    }
    assert_eq!(live.offer(|| vec![2, 3, 4]).unwrap(), 2);
    assert_eq!(live.offer(|| panic!("once")).unwrap(), 0);
    for dir in [a, b] {
        let preview = Session {
            live: None,
            preview: Some(dir.clone()),
        };
        assert!(preview.is_preview());
        let files = preview.preview_dir().unwrap().unwrap();
        assert!(files.is_dir());
        assert_eq!(files.parent(), Some(dir.as_path()));
        assert_eq!(preview.preview_dir().unwrap().unwrap(), files);
        assert_eq!(preview.restore().unwrap().unwrap(), [2, 3, 4]);
        assert_eq!(preview.offer(Vec::new).unwrap(), 0);
    }
    std::fs::remove_dir_all(root).unwrap();
}
