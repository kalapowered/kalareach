use super::*;
use std::fs;

fn dispatch(
    installer: &Installer,
    user: &AgentToolsParams,
    prepared: Prepared,
) -> (ActorId, ActionId, Digest256) {
    let actor = ActorId::new("local:owner").expect("actor");
    let id = ActionId::new(kr_ipc::new_uuid());
    let digest = digest_of(b"request");
    installer
        .mark_dispatching(&actor, id, &digest, prepared.evidence(user))
        .expect("marker");
    (actor, id, digest)
}

#[test]
fn migration_does_not_cancel_an_earlier_removal() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = params(AgentTarget::Codex, InstallScope::User);
    let current = installer.record_path(&user);
    let legacy = installer.records.join("codex-user-aabb.json");
    let skill = installer
        .layout(&user)
        .expect("layout")
        .skills
        .join("SKILL.md");
    installer.install(&user).expect("install");
    let installed = fs::read(&current).expect("journal");
    keep_receipt(&installer, &installer.remove(&user).expect("remove"));
    fs::remove_file(&current).expect("earlier removal deleted the current record");
    fs::write(&legacy, &installed).expect("legacy journal");
    installer
        .migrate_records(&user)
        .expect("second removal stopped after migration");
    for change in [Change::User(InstallIntent::Setup), Change::Install] {
        let Err(Declined::ByARecord(error)) = tree.installer().prepare(&user, change) else {
            panic!("migration authorised automatic repair");
        };
        let detail = error.into_answer_for_test().to_string();
        for verb in ["install", "remove"] {
            assert!(
                detail.contains(&format!("kr skill {verb} --agent codex --scope user")),
                "{detail}"
            );
        }
    }
    assert_eq!(fs::read(&current).expect("preserved"), installed);
    assert!(!skill.exists());
    installer.remove(&user).expect("keep the removal");
    assert!(matches!(
        user_change(&installer, &user, InstallIntent::Setup),
        AgentToolsInstallUserResult::LeftOff { .. }
    ));
    user_change(&installer, &user, InstallIntent::Explicit);
    assert!(skill.is_file());
}

#[test]
fn a_removal_marker_protects_each_generation_until_explicit_recovery() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = params(AgentTarget::Codex, InstallScope::User);
    let skill = installer
        .layout(&user)
        .expect("layout")
        .skills
        .join("SKILL.md");
    installer.install(&user).expect("install");
    for version in [2, 3, 3] {
        let saved = installer.recorded(&user).expect("read").expect("record");
        assert_eq!(saved.version, version);
        let prepared = installer.prepare(&user, Change::Remove).expect("remove");
        let (actor, id, digest) = dispatch(&installer, &user, prepared);
        let marker = installer.action_path(&actor, id);
        let original = fs::read(&marker).expect("dispatch");
        fs::remove_file(&skill).expect("drift");
        let restarted = tree.installer();
        assert!(matches!(
            restarted
                .retained(&actor, id, &digest)
                .into_answer_for_test(),
            Err(ControllerError::Uncertain { .. })
        ));
        assert!(
            restarted.prepare(&user, Change::Install).is_err(),
            "a marker permitted an unmarked repair"
        );
        assert!(
            matches!(
                user_change(&restarted, &user, InstallIntent::Setup),
                AgentToolsInstallUserResult::Unfinished {
                    change: UnfinishedInstallation::Removal,
                    ..
                }
            ),
            "a marker permitted setup"
        );
        assert!(!skill.exists());
        assert_eq!(
            fs::read(installer.record_path(&user)).expect("journal"),
            saved.bytes().expect("bytes")
        );
        user_change(&restarted, &user, InstallIntent::Explicit);
        assert!(skill.exists());
        assert_eq!(fs::read(&marker).expect("retained marker"), original);
        for _ in 0..2 {
            fs::remove_file(&skill).expect("fresh drift");
            user_change(&tree.installer(), &user, InstallIntent::Setup);
            assert!(skill.is_file(), "an old marker blocked a later repair");
        }
    }
}

#[test]
fn replay_waits_for_a_durable_receipt_without_promoting() {
    for fault in [
        WriteFault::Flush(WriteStage::Receipt),
        WriteFault::Before(WriteStage::Receipt),
    ] {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let user = params(AgentTarget::Codex, InstallScope::User);
        installer.remove(&user).expect("remove");
        let prepared = installer
            .prepare(&user, Change::User(InstallIntent::Explicit))
            .expect("reinstall");
        let (actor, id, digest) = dispatch(&installer, &user, prepared);
        installer.fault = Some(fault);
        assert!(matches!(
            installer.apply(&user, prepared, &actor, id, &digest),
            Err(ControllerError::Uncertain { .. })
        ));
        let action = installer.action_path(&actor, id);
        let journal = installer.record_path(&user);
        let marker = fs::read(&action).expect("receipt");
        let saved = fs::read(&journal).expect("journal");
        let restarted = tree.installer();
        let replay = || {
            restarted
                .retained(&actor, id, &digest)
                .into_answer_for_test()
        };
        let block = kr_flush::testing::refuse_flushes_of(installer.records.join("actions"));
        assert!(
            matches!(replay(), Err(ControllerError::Uncertain { .. })),
            "unflushed receipt reported success"
        );
        drop(block);
        if matches!(fault, WriteFault::Flush(_)) {
            assert!(replay().expect("durable").is_some());
        } else {
            assert!(matches!(replay(), Err(ControllerError::Uncertain { .. })));
        }
        assert_eq!(fs::read(&journal).expect("no promotion"), saved);
        assert_eq!(fs::read(&action).expect("no redispatch"), marker);
    }
}

#[cfg(unix)]
#[test]
fn recovery_keeps_a_recreated_hook_document() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    installer.install(&user).expect("install");
    let root = installer.layout(&user).expect("layout").skills;
    let block = kr_flush::testing::refuse_flushes_of(root);
    assert!(installer.remove(&user).is_err());
    drop(block);
    assert!(!codex_hooks(&tree).exists());
    let new = r#"{"hooks":{}}"#;
    put_codex_hooks(&tree, new);
    tree.installer().remove(&user).expect("resume");
    assert!(
        codex_hooks(&tree).is_file(),
        "removed a recreated hook document"
    );
    assert_eq!(
        fs::read_to_string(codex_hooks(&tree)).expect("document"),
        new
    );
}

#[cfg(unix)]
#[test]
fn recovery_keeps_a_recreated_directory() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    installer.install(&user).expect("install");
    let root = installer.layout(&user).expect("layout").skills;
    let block = kr_flush::testing::refuse_flushes_of(root.parent().expect("skills").to_owned());
    assert!(installer.remove(&user).is_err());
    drop(block);
    assert!(!root.exists());
    fs::create_dir(&root).expect("replacement");
    tree.installer().remove(&user).expect("resume");
    assert!(root.is_dir(), "removed a recreated directory");
}

#[cfg(unix)]
#[test]
fn removal_refuses_a_linked_parent_before_any_undo() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    installer.install(&user).expect("install");
    let root = installer.layout(&user).expect("layout").skills;
    let parent = root.parent().expect("parent");
    let other = tree.home().join("other");
    fs::rename(parent, &other).expect("move");
    std::os::unix::fs::symlink(&other, parent).expect("link");
    assert!(
        installer.remove(&user).is_err(),
        "removed through a linked parent"
    );
    assert!(root.join("SKILL.md").is_file());
    assert!(codex_hooks(&tree).is_file());
    assert!(installer.prepare(&user, Change::Remove).is_err());
    assert!(
        installer
            .prepare(&user, Change::User(InstallIntent::Setup))
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_receipt_names_its_path() {
    use std::os::unix::fs::PermissionsExt as _;
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    let (actor, id, _) = dispatch(&installer, &user, Prepared::Remove);
    let receipt = installer.action_path(&actor, id);
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0)).expect("block");
    let outcome = installer.prepare(&user, Change::User(InstallIntent::Setup));
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).expect("restore");
    let Err(Declined::ByARecord(error)) = outcome else {
        panic!("receipt must be unreadable");
    };
    assert!(
        error
            .into_answer_for_test()
            .to_string()
            .contains(&display(&receipt)),
        "missing path for receipt read error"
    );
}
