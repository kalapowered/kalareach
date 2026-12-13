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
    let saved = installer.recorded(&user).expect("read").expect("record");
    assert!(
        !saved
            .manifest
            .operations
            .iter()
            .any(hooks::is_hook_operation),
        "kept hook claims after undo"
    );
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
    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o000)).expect("block");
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

#[test]
fn removal_never_replaces_a_competing_journal() {
    for migrating in [true, false] {
        let tree = Tree::create();
        let mut installer = tree.installer();
        let user = params(AgentTarget::Codex, InstallScope::User);
        let current = installer.record_path(&user);
        let legacy = installer.records.join("codex-user-aabb.json");
        let skill = installer
            .layout(&user)
            .expect("layout")
            .skills
            .join("SKILL.md");
        installer.install(&user).expect("install");
        const OTHER: &[u8] = b"another writer's record";
        if migrating {
            fs::rename(&current, &legacy).expect("old name");
            installer.before_migration =
                Some(|path| fs::write(path, OTHER).expect("competing record"));
        } else {
            installer.before_journal_write = Some(|path, state| {
                if state == InstallationState::Removed {
                    fs::write(path, OTHER).expect("competing record");
                }
            });
        }
        assert!(
            installer.remove(&user).is_err(),
            "removal overwrote a competing record"
        );
        assert_eq!(fs::read(&current).expect("other writer"), OTHER);
        if migrating {
            assert!(legacy.is_file());
            assert!(skill.is_file());
            if cfg!(unix) {
                assert!(codex_hooks(&tree).is_file());
            }
        } else {
            assert!(!skill.exists());
        }
    }
}

#[test]
fn a_failed_diagnostic_cannot_interrupt_a_committed_reply() {
    struct Full(bool);
    impl std::io::Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            self.0 = true;
            Err(std::io::Error::other("full log"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let tree = Tree::create();
    let mut installer = tree.installer();
    let user = params(AgentTarget::Codex, InstallScope::User);
    installer.remove(&user).expect("remove");
    let prepared = installer
        .prepare(&user, Change::User(InstallIntent::Explicit))
        .expect("explicit");
    let (actor, id, digest) = dispatch(&installer, &user, prepared);
    installer.fault = Some(WriteFault::Before(WriteStage::Promotion));
    let mut log = Full(false);
    let result = installer
        .apply_with_log(&user, prepared, &actor, id, &digest, &mut log)
        .expect("committed");
    assert!(log.0, "no diagnostic");
    let replay = tree
        .installer()
        .retained(&actor, id, &digest)
        .into_answer_for_test();
    assert_eq!(replay.expect("replay"), Some(result));
    assert_eq!(
        installer
            .recorded(&user)
            .expect("read")
            .expect("record")
            .state,
        InstallationState::Reinstalling
    );
}

#[test]
fn status_names_the_complete_remedy_and_warns_when_claims_are_lost() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = params(AgentTarget::Codex, InstallScope::User);
    installer.install(&user).expect("install");
    dispatch(&installer, &user, Prepared::Remove);
    let block = kr_flush::testing::refuse_flushes_of(installer.records.clone());
    assert!(installer.remove(&user).is_err());
    drop(block);
    let drift = installer.status(&user).expect("removing").drift.join(" ");
    assert!(
        drift.contains("kr skill remove --agent codex --scope user"),
        "{drift}"
    );
    fs::remove_file(installer.record_path(&user)).expect("lost journal");
    let lost = installer.status(&user).expect("missing").drift.join(" ");
    assert!(
        lost.contains("files and hooks"),
        "lost claims went unreported"
    );
    assert!(
        installer
            .layout(&user)
            .expect("layout")
            .skills
            .join("SKILL.md")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn an_empty_hook_container_cannot_establish_ownership() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    installer.install(&user).expect("install");
    let new = r#"{"hooks":{}}"#;
    put_codex_hooks(&tree, new);
    installer.remove(&user).expect("remove");
    assert!(
        codex_hooks(&tree).is_file(),
        "removed a document with no owned elements"
    );
    assert_eq!(
        fs::read_to_string(codex_hooks(&tree)).expect("document"),
        new
    );
}

#[cfg(windows)]
#[test]
fn a_competing_record_during_a_held_removal_stops_before_undo() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = params(AgentTarget::Codex, InstallScope::User);
    let (current, legacy) = record_under_its_earlier_name(&installer, &user);
    let original = fs::read(&legacy).expect("original");
    let other = current.clone();
    let skill = installer
        .layout(&user)
        .expect("layout")
        .skills
        .join("SKILL.md");
    let (count, guard) = crate::catalogue::files::tests::at_the_first_refusal(
        crate::catalogue::files::tests::hold(&legacy),
        move |holding| {
            fs::write(other, b"new record").expect("competitor");
            drop(holding);
        },
    );
    let result = installer.remove(&user);
    drop(guard);
    assert_eq!(count.get(), 1);
    assert!(result.is_err());
    assert_eq!(fs::read(current).expect("other writer"), b"new record");
    assert_eq!(fs::read(legacy).expect("preserved"), original);
    assert!(skill.is_file());
}

#[cfg(unix)]
#[test]
fn a_linked_project_directory_preserves_the_files_it_names() {
    let tree = Tree::create();
    let installer = tree.installer();
    let mut project = params(AgentTarget::Codex, InstallScope::Project);
    let directory = tree.root.join("project");
    fs::create_dir(&directory).expect("project");
    project.project_dir = Nullable::some(display(&directory));
    installer.install(&project).expect("install");
    let parent = directory.join(".agents");
    let other = tree.root.join("elsewhere");
    fs::rename(&parent, &other).expect("move");
    std::os::unix::fs::symlink(&other, &parent).expect("link");
    assert!(
        installer.prepare(&project, Change::Remove).is_err(),
        "project link allowed removal"
    );
    assert!(
        installer.prepare(&project, Change::Install).is_err(),
        "project link allowed installation"
    );
    assert!(
        other
            .join("skills")
            .join(SKILL_NAME)
            .join("SKILL.md")
            .is_file()
    );
}

#[cfg(unix)]
#[test]
fn a_replacement_with_identical_contents_survives_the_write_of_the_undo_record() {
    use std::cell::Cell;
    thread_local! {
        static REPLACE: Cell<bool> = const { Cell::new(false) };
    }
    let tree = Tree::create();
    let mut installer = tree.installer();
    let user = codex_params();
    installer.install(&user).expect("install");
    let skill = installer
        .layout(&user)
        .expect("layout")
        .skills
        .join("SKILL.md");
    installer.before_journal_write = Some(|journal, state| {
        if state != InstallationState::Removing {
            return;
        }
        let old = read_record(&fs::read_to_string(journal).expect("old")).expect("record");
        if old.state == InstallationState::Removing
            && !old.manifest.operations.iter().any(hooks::is_hook_operation)
            && !REPLACE.replace(true)
        {
            let path = Path::new(&old.manifest.root).join("SKILL.md");
            fs::rename(&path, path.with_file_name("original")).expect("save original");
            fs::write(path, SKILL_MD).expect("identical replacement");
        }
    });
    installer.remove(&user).expect("remove");
    assert!(REPLACE.replace(false));
    assert!(
        skill.is_file(),
        "deleted a replacement with identical contents"
    );
}

#[test]
fn promotion_covers_only_the_removals_present_at_admission() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = params(AgentTarget::Codex, InstallScope::User);
    installer.remove(&user).expect("remove");
    let (actor, id, _) = dispatch(&installer, &user, Prepared::Remove);
    let first = installer.action_path(&actor, id);
    let saved = fs::read(&first).expect("original");
    let prepared = installer
        .prepare(&user, Change::User(InstallIntent::Explicit))
        .expect("explicit");
    let (owner, action, digest) = dispatch(&installer, &user, prepared);
    let (another, second, _) = dispatch(&installer, &user, Prepared::Remove);
    let answer = installer
        .apply(&user, prepared, &owner, action, &digest)
        .expect("committed");
    let journal = || installer.recorded(&user).expect("read").expect("record");
    assert_eq!(
        journal().state,
        InstallationState::Reinstalling,
        "promotion superseded a new removal"
    );
    assert!(journal().superseded_removals.is_none());
    assert_eq!(
        installer
            .retained(&owner, action, &digest)
            .into_answer_for_test()
            .expect("retained"),
        Some(answer)
    );
    assert_eq!(journal().state, InstallationState::Reinstalling);
    user_change(&installer, &user, InstallIntent::Explicit);
    let confirmed = journal().superseded_removals.expect("digest");
    let second = installer.action_path(&another, second);
    let next = fs::read(&second).expect("second");
    let guided = || {
        tree.installer()
            .prepare(&user, Change::User(InstallIntent::Setup))
            .expect("setup")
    };
    let other = params(AgentTarget::ClaudeCode, InstallScope::User);
    dispatch(&installer, &other, Prepared::Remove);
    assert_eq!(
        guided(),
        Prepared::InstallUser,
        "other agent affected consent"
    );
    fs::remove_file(&first).expect("remove old marker");
    assert!(
        matches!(guided(), Prepared::Skip(_)),
        "lost marker allowed repair"
    );
    fs::write(&first, &saved).expect("restore");
    fs::remove_file(&second).expect("reorder");
    fs::write(&second, next).expect("restore second");
    assert_eq!(guided(), Prepared::InstallUser, "receipt order mattered");
    assert_eq!(journal().superseded_removals, Some(confirmed));
    let mut changed: ActionRecord = serde_json::from_slice(&saved).expect("receipt");
    changed.digest = hex(digest_of(b"other").as_bytes());
    fs::write(&first, serde_json::to_vec(&changed).expect("encode")).expect("change digest");
    assert!(
        matches!(guided(), Prepared::Skip(_)),
        "changed digest allowed repair"
    );
    fs::write(&first, &saved).expect("restore");
    let new_actor = ActorId::new("local:another").expect("principal");
    let renamed = installer.action_path(&new_actor, id);
    fs::rename(&first, &renamed).expect("change actor");
    assert!(
        matches!(guided(), Prepared::Skip(_)),
        "changed actor allowed repair"
    );
    let new_action = installer.action_path(&actor, ActionId::new(kr_ipc::new_uuid()));
    fs::rename(&renamed, &new_action).expect("change action");
    assert!(
        matches!(guided(), Prepared::Skip(_)),
        "changed action allowed repair"
    );
    fs::rename(&new_action, &first).expect("restore");
    assert_eq!(guided(), Prepared::InstallUser);
    fs::write(&first, b"{}").expect("corrupt");
    assert!(
        installer
            .prepare(&user, Change::User(InstallIntent::Setup))
            .is_err(),
        "malformed receipt allowed repair"
    );
}

#[test]
fn an_older_promoted_journal_cannot_supersede_a_completed_removal() {
    for released in [true, false] {
        let tree = Tree::create();
        let installer = tree.installer();
        let user = params(AgentTarget::Codex, InstallScope::User);
        installer.remove(&user).expect("removed");
        user_change(&installer, &user, InstallIntent::Explicit);
        let mut previous = installer.recorded(&user).expect("read").expect("record");
        assert!(
            previous.superseded_removals.is_some(),
            "empty set has no digest"
        );
        let guided = || {
            tree.installer()
                .prepare(&user, Change::User(InstallIntent::Setup))
                .expect("setup")
        };
        assert_eq!(guided(), Prepared::InstallUser);
        previous.superseded_removals = None;
        installer.write(&user, &previous).expect("missing proof");
        assert!(
            matches!(guided(), Prepared::Skip(_)),
            "missing proof allowed repair"
        );
        user_change(&installer, &user, InstallIntent::Explicit);
        let journal = installer.record_path(&user);
        let saved = fs::read(&journal).expect("promoted");
        if released {
            keep_receipt(
                &installer,
                &installer.remove(&user).expect("earlier removal"),
            );
        } else {
            let (actor, id, digest) = dispatch(&installer, &user, Prepared::Remove);
            installer
                .apply(&user, Prepared::Remove, &actor, id, &digest)
                .expect("remove");
        }
        fs::write(&journal, saved).expect("restore stale journal");
        assert!(
            matches!(guided(), Prepared::Skip(_)),
            "applied removal lost after journal restoration"
        );
        assert!(installer.prepare(&user, Change::Install).is_err());
        let skill = Path::new(&previous.manifest.root).join("SKILL.md");
        assert!(!skill.exists());
        user_change(&installer, &user, InstallIntent::Explicit);
        assert!(skill.is_file());
        assert_eq!(guided(), Prepared::InstallUser);
    }
}

#[cfg(unix)]
fn resume_without_claim(
    tree: &Tree,
    target: &Path,
) -> (AgentToolsRemoveResult, AgentToolsStatusResult) {
    use std::cell::Cell;
    thread_local! {
        static TARGET: Cell<Option<PathBuf>> = const { Cell::new(None) };
        static REFUSAL: Cell<Option<kr_flush::testing::RefusedFlushes>> = const { Cell::new(None) };
    }
    let mut installer = tree.installer();
    let user = codex_params();
    let installation = installer.install(&user).expect("install");
    assert!(installation.unresolved.is_empty());
    let before = fs::read(target).expect("installed");
    assert!(
        installation
            .manifest
            .operations
            .iter()
            .any(|op| names_path(op.path(), target))
    );
    let hooks = fs::read_to_string(codex_hooks(tree)).expect("hooks");
    assert_eq!(owned(&hooks).len(), 5);
    let server = fs::read_to_string(tree.home().join(".codex/config.toml")).expect("server");
    assert!(server.contains("[mcp_servers.kalareach]"));

    // Refuse the flush after the journal rename, before the corresponding undo.
    TARGET.set(Some(target.to_owned()));
    installer.before_journal_write = Some(|journal, state| {
        if state != InstallationState::Removing {
            return;
        }
        let old = read_record(&fs::read_to_string(journal).expect("journal")).expect("record");
        if old.state != InstallationState::Removing {
            return;
        }
        let Some(target) = TARGET.take() else { return };
        if removal_order(&old.manifest.operations)
            .first()
            .is_some_and(|op| names_path(op.path(), &target))
        {
            REFUSAL.set(Some(kr_flush::testing::refuse_flushes_of(
                journal.parent().expect("directory"),
            )));
        } else {
            TARGET.set(Some(target));
        }
    });
    let prepared = installer.prepare(&user, Change::Remove).expect("admitted");
    let (actor, id, digest) = dispatch(&installer, &user, prepared);
    let stopped = installer.apply(&user, prepared, &actor, id, &digest);
    drop(REFUSAL.take().expect("the undo journal reached the target"));
    assert!(matches!(stopped, Err(ControllerError::Uncertain { .. })));
    let restarted = tree.installer();
    let remaining = restarted.recorded(&user).expect("read").expect("record");
    assert_eq!(remaining.state, InstallationState::Removing);
    assert!(
        !remaining
            .manifest
            .operations
            .iter()
            .any(|op| names_path(op.path(), target))
    );
    assert_eq!(fs::read(target).expect("not undone"), before);
    assert!(matches!(
        restarted
            .retained(&actor, id, &digest)
            .into_answer_for_test(),
        Err(ControllerError::Uncertain { .. })
    ));

    let fresh = restarted.prepare(&user, Change::Remove).expect("admitted");
    let (actor, id, digest) = dispatch(&restarted, &user, fresh);
    let answer = restarted
        .apply(&user, fresh, &actor, id, &digest)
        .expect("resume");
    let report: AgentToolsRemoveResult = answer.to_typed().expect("removal report");
    assert!(
        !report
            .removed
            .iter()
            .any(|op| names_path(op.path(), target))
    );
    let later = tree.installer();
    assert_eq!(
        later
            .retained(&actor, id, &digest)
            .into_answer_for_test()
            .expect("replay")
            .expect("receipt"),
        answer
    );
    assert!(matches!(
        later.prepare(&user, Change::User(InstallIntent::Setup)),
        Ok(Prepared::Skip(_))
    ));
    assert!(later.prepare(&user, Change::Install).is_err());
    let status = later.status(&user).expect("status");
    assert!(!status.installed && status.removal.is_empty());
    assert_eq!(fs::read(target).expect("unclaimed"), before);
    (report, status)
}

#[cfg(unix)]
#[test]
fn a_resumed_removal_reports_the_hook_it_cannot_undo() {
    let tree = Tree::create();
    let path = codex_hooks(&tree);
    let (report, _) = resume_without_claim(&tree, &path);
    assert!(
        report
            .retained
            .iter()
            .any(|line| line.contains(&display(&path))),
        "the resumed removal omitted the live hook"
    );
}

#[cfg(unix)]
#[test]
fn status_reports_the_hook_left_by_a_resumed_removal() {
    let tree = Tree::create();
    let path = codex_hooks(&tree);
    let (_, status) = resume_without_claim(&tree, &path);
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains(&display(&path))),
        "status omitted the live hook"
    );
}

#[cfg(unix)]
#[test]
fn a_resumed_removal_reports_the_server_it_cannot_undo() {
    let tree = Tree::create();
    let path = tree.home().join(".codex/config.toml");
    let (report, _) = resume_without_claim(&tree, &path);
    assert!(
        report
            .retained
            .iter()
            .any(|line| line.contains(&display(&path))),
        "the resumed removal omitted the live server"
    );
}

#[cfg(unix)]
#[test]
fn status_reports_the_server_left_by_a_resumed_removal() {
    let tree = Tree::create();
    let path = tree.home().join(".codex/config.toml");
    let (_, status) = resume_without_claim(&tree, &path);
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains(&display(&path))),
        "status omitted the live server"
    );
}

#[cfg(unix)]
#[test]
fn a_resumed_removal_reports_the_skill_it_cannot_undo() {
    let tree = Tree::create();
    let path = tree
        .installer()
        .layout(&codex_params())
        .expect("layout")
        .skills
        .join("SKILL.md");
    let (report, _) = resume_without_claim(&tree, &path);
    assert!(
        report
            .retained
            .iter()
            .any(|line| line.contains(&display(&path))),
        "the resumed removal omitted the skill file"
    );
}

#[cfg(unix)]
#[test]
fn status_reports_the_skill_left_by_a_resumed_removal() {
    let tree = Tree::create();
    let path = tree
        .installer()
        .layout(&codex_params())
        .expect("layout")
        .skills
        .join("SKILL.md");
    let (_, status) = resume_without_claim(&tree, &path);
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains(&display(&path))),
        "status omitted the skill file"
    );
}

#[cfg(unix)]
#[test]
fn a_retry_checks_only_the_claims_a_previous_removal_released() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    put_codex_hooks(&tree, HAND_WRITTEN);
    installer.install(&user).expect("install");
    let stopped = kr_flush::testing::refuse_flushes_of(installer.records.clone());
    assert!(installer.remove(&user).is_err());
    drop(stopped);
    let retry = tree.installer().remove(&user).expect("retry");
    assert!(
        retry.retained.is_empty(),
        "reported a claim still awaiting undo"
    );
    assert!(!retry.removed.is_empty());
    let status = tree.installer().status(&user).expect("status");
    assert!(!status.installed && status.removal.is_empty());
    assert!(status.drift.is_empty(), "reported unrelated settings");
    assert_eq!(
        fs::read_to_string(codex_hooks(&tree)).expect("settings"),
        HAND_WRITTEN
    );
}

#[cfg(unix)]
#[test]
fn a_report_cannot_reclaim_matching_files_or_grant_a_reinstall() {
    let tree = Tree::create();
    let user = codex_params();
    let path = tree.home().join(".codex/config.toml");
    let (_, status) = resume_without_claim(&tree, &path);
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains("matching tool server")),
        "missing match"
    );
    let installer = tree.installer();
    let original = fs::read(&path).expect("server");
    let retry = installer.remove(&user).expect("new removal");
    assert!(retry.removed.is_empty());
    assert_eq!(
        retry.retained, status.drift,
        "new request forgot the warning"
    );
    assert!(
        installer
            .prepare(&user, Change::User(InstallIntent::Explicit))
            .is_err(),
        "adopted unclaimed server"
    );
    assert_eq!(fs::read(&path).expect("intact"), original);
    fs::rename(&path, path.with_extension("saved")).expect("owner moves the entry aside");
    assert!(
        installer
            .status(&user)
            .expect("checked again")
            .drift
            .is_empty()
    );
    assert!(matches!(
        user_change(&installer, &user, InstallIntent::Setup),
        AgentToolsInstallUserResult::LeftOff { .. }
    ));
    assert!(
        matches!(user_change(&installer,&user,InstallIntent::Explicit), AgentToolsInstallUserResult::Install{install} if install.unresolved.is_empty())
    );
    let status = tree.installer().status(&user).expect("reinstalled");
    assert!(status.installed && status.drift.is_empty());
    assert_eq!(
        fs::read(path.with_extension("saved")).expect("moved"),
        original
    );
}

#[cfg(unix)]
#[test]
fn unknown_settings_are_reported_without_exposing_their_contents() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    installer.remove(&user).expect("record choice");
    let hooks = codex_hooks(&tree);
    let server = tree.home().join(".codex/config.toml");
    put_codex_hooks(&tree, r#"{"hooks":{},"hooks":{"secret":[]}}"#);
    fs::write(&server, "[mcp_servers\nsecret").expect("ambiguous settings");
    let unknown = || {
        let status = tree.installer().status(&user).expect("status");
        assert_eq!(status.drift.len(), 2, "missed an unreadable document");
        for path in [&hooks, &server] {
            assert!(
                status
                    .drift
                    .iter()
                    .any(|line| line.contains(&display(path)) && line.contains("Could not verify")),
                "missing a private warning"
            );
        }
        assert!(
            !status.drift.join("").contains("secret"),
            "exposed document contents"
        );
        assert_eq!(
            tree.installer().remove(&user).expect("repeat").retained,
            status.drift
        );
    };
    unknown();
    put_codex_hooks(&tree, r#"{"hooks":{"Stop":[{"hooks":"secret"}]}}"#);
    unknown();
    for path in [&hooks, &server] {
        fs::File::create(path)
            .unwrap()
            .set_len(4 * 1024 * 1024 + 1)
            .unwrap();
    }
    unknown();
    use std::os::unix::fs::PermissionsExt as _;
    for path in [&hooks, &server] {
        fs::write(path, "{}").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    }
    unknown();
}

#[cfg(unix)]
#[test]
fn a_link_cannot_redirect_the_report_to_another_directory_or_file() {
    use std::os::unix::fs::symlink;
    let tree = Tree::create();
    let user = codex_params();
    let installer = tree.installer();
    installer.remove(&user).expect("record choice");
    let elsewhere = tree.home().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("other directory");
    let target = elsewhere.join("hooks.json");
    fs::write(&target, "{}").expect("valid settings");
    let parent = tree.home().join(".codex");
    let path = codex_hooks(&tree);
    symlink(&elsewhere, &parent).expect("linked parent");
    let check = || {
        let status = tree.installer().status(&user).expect("status");
        assert!(
            status
                .drift
                .iter()
                .any(|line| line.contains(&display(&path)) && line.contains("Could not verify")),
            "followed a link to an empty document"
        );
        assert!(!status.drift.join("").contains("elsewhere"));
        assert!(installer.remove(&user).expect("repeat").removed.is_empty());
        assert_eq!(fs::read_to_string(&target).expect("private"), "{}");
    };
    check();
    fs::remove_file(&parent).expect("unlink");
    fs::create_dir(&parent).expect("real parent");
    symlink(&target, &path).expect("linked document");
    check();
}

#[test]
fn a_replacement_cannot_acquire_an_undo_claim_from_its_location() {
    let tree = Tree::create();
    let user = params(AgentTarget::ClaudeCode, InstallScope::User);
    let installer = tree.installer();
    installer.remove(&user).expect("record choice");
    let skill = installer.layout(&user).expect("layout").skills;
    fs::create_dir_all(&skill).expect("directory");
    let path = skill.join("SKILL.md");
    let config = tree.home().join(".claude.json");
    let other = r#"{"mcpServers":{"kalareach":{"command":"secret"}}}"#;
    fs::write(&config, other).expect("other server");
    fs::write(&path, "secret").expect("different file");
    let report = tree.installer().remove(&user).expect("no claims");
    let status = tree.installer().status(&user).expect("status");
    assert_eq!(status.drift, report.retained);
    assert_eq!(status.drift.len(), 2);
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains("different tool server")),
        "claimed a different server"
    );
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains("different file")),
        "claimed a different file"
    );
    assert!(!status.drift.join("").contains("secret"));
    assert_eq!(fs::read_to_string(&config).expect("other server"), other);
    assert_eq!(fs::read_to_string(&path).expect("different file"), "secret");
    fs::write(&path, SKILL_MD).expect("matching replacement");
    let status = installer.status(&user).expect("status");
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains("matching skill file")),
        "missing identical replacement"
    );
    assert!(status.removal.is_empty() && !status.installed);
    assert!(
        installer
            .remove(&user)
            .expect("no claim")
            .removed
            .is_empty()
    );
    assert_eq!(fs::read_to_string(path).expect("replacement"), SKILL_MD);
}

#[test]
fn a_second_name_makes_an_unclaimed_file_unverifiable() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = params(AgentTarget::ClaudeCode, InstallScope::User);
    installer.remove(&user).expect("removed");
    let layout = installer.layout(&user).expect("layout");
    fs::create_dir_all(&layout.skills).expect("skills");
    let other = tree.home().join("other");
    let bytes = br#"{"private":"not for the report"}"#;
    fs::write(&other, bytes).expect("unrelated document");
    let server = layout.configuration.expect("configuration").path;
    let skill = layout.skills.join("SKILL.md");
    for path in [&skill, &server] {
        fs::hard_link(&other, path).expect("second name");
        let status = installer.status(&user).expect("status");
        assert_eq!(
            status.drift,
            [format!(
                "Could not verify removal. Check {} by hand.",
                display(path)
            )],
            "a linked file was classified"
        );
        assert!(!status.installed && status.removal.is_empty());
        let answer = installer.remove(&user).expect("report");
        assert!(answer.removed.is_empty());
        assert_eq!(answer.retained, status.drift);
        assert_eq!(fs::read(path).expect("unchanged"), bytes);
        fs::remove_file(path).expect("remove the extra name");
    }
    fs::rename(&other, &server).expect("only one name");
    assert!(
        installer
            .status(&user)
            .expect("check again")
            .drift
            .is_empty()
    );
}

#[test]
fn a_pending_write_does_not_hide_a_released_claim_or_promise_an_undo() {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = params(AgentTarget::ClaudeCode, InstallScope::User);
    installer.install(&user).expect("install");
    let path = installer
        .layout(&user)
        .expect("layout")
        .skills
        .join("SKILL.md");
    let before = fs::read(&path).expect("skill");
    let mut record = installer
        .recorded(&user)
        .expect("record")
        .expect("installed");
    // A repair left a note and a subsequent removal released the old claim before unlink.
    let index = record
        .manifest
        .operations
        .iter()
        .position(|op| names_path(op.path(), &path))
        .expect("owned file");
    record.pending = vec![record.manifest.operations.remove(index)];
    record.state = InstallationState::Removing;
    record.version = InstallationRecord::VERSION;
    installer
        .write(&user, &record)
        .expect("interrupted removal");

    let retry = tree.installer();
    let status = retry.status(&user).expect("read");
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains("matching skill file")),
        "pending note hid a released path"
    );
    let prepared = retry.prepare(&user, Change::Remove).expect("retry");
    let (actor, id, digest) = dispatch(&retry, &user, prepared);
    let result = retry
        .apply(&user, prepared, &actor, id, &digest)
        .expect("report");
    let report: AgentToolsRemoveResult = result.to_typed().expect("removal");
    assert!(
        report
            .retained
            .iter()
            .any(|line| line.contains("may or may not have been written"))
    );
    assert!(
        !report.retained.iter().any(|line| line.contains("undone")),
        "pending note claimed an undo"
    );
    assert!(
        report
            .retained
            .iter()
            .any(|line| line.contains("matching skill file"))
    );
    assert!(!report.removed.is_empty());
    assert!(!report.removed.iter().any(|op| names_path(op.path(), &path)));
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    let later = tree.installer();
    assert_eq!(
        later
            .retained(&actor, id, &digest)
            .into_answer_for_test()
            .expect("read")
            .expect("kept"),
        result
    );
    assert!(matches!(
        later.prepare(&user, Change::User(InstallIntent::Setup)),
        Ok(Prepared::Skip(_))
    ));
    let status = later.status(&user).expect("status");
    assert!(!status.installed && status.removal.is_empty());
    assert!(
        status
            .drift
            .iter()
            .any(|line| line.contains("matching skill file"))
    );
}

#[cfg(unix)]
fn first_removal_with_a_foreign_hook(install: bool) {
    let tree = Tree::create();
    let installer = tree.installer();
    let user = codex_params();
    let path = codex_hooks(&tree);
    put_codex_hooks(&tree, HAND_WRITTEN);
    let command = "/private-fixture/kr agent hook codex";
    if install {
        let installed = installer.install(&user).expect("install");
        assert!(installed.unresolved.is_empty());
        let text = fs::read_to_string(&path).expect("combined hook document");
        assert_eq!(owned(&text).len(), 5);
        assert!(text.contains("echo mine"));
        fs::write(&path, text.replace("echo mine", command)).expect("edit the other hook");
    } else {
        assert!(installer.recorded(&user).expect("read").is_none());
        put_codex_hooks(&tree, &HAND_WRITTEN.replace("echo mine", command));
    }

    let prepared = installer.prepare(&user, Change::Remove).expect("admitted");
    let (actor, id, digest) = dispatch(&installer, &user, prepared);
    let answer = installer
        .apply(&user, prepared, &actor, id, &digest)
        .expect("first removal");
    let report: AgentToolsRemoveResult = answer.to_typed().expect("removal");
    assert_eq!(report.removed.is_empty(), !install);
    assert_eq!(
        fs::read_to_string(&path).expect("unclaimed hook"),
        HAND_WRITTEN.replace("echo mine", command)
    );

    let later = tree.installer();
    let status = later.status(&user).expect("status");
    assert!(!status.installed && status.removal.is_empty());
    let warning = status
        .drift
        .iter()
        .find(|note| note.contains("may still run"))
        .expect("the hook is visible to status");
    assert!(warning.contains("hooks.json") && !warning.contains("private-fixture"));
    assert!(
        report.retained.contains(warning),
        "first removal omitted the hook visible to status"
    );
    assert_eq!(
        report
            .retained
            .iter()
            .filter(|note| *note == warning)
            .count(),
        1
    );
    assert!(
        !report
            .retained
            .iter()
            .any(|line| line.contains("private-fixture"))
    );
    assert!(
        later
            .recorded(&user)
            .expect("journal")
            .expect("removed")
            .manifest
            .operations
            .is_empty()
    );

    // Replaying the action must return the saved answer even if the hook has since changed.
    put_codex_hooks(&tree, HAND_WRITTEN);
    assert!(later.status(&user).expect("status").drift.is_empty());
    assert_eq!(
        tree.installer()
            .retained(&actor, id, &digest)
            .into_answer_for_test()
            .expect("replay")
            .expect("receipt"),
        answer
    );
    assert_eq!(fs::read_to_string(&path).expect("untouched"), HAND_WRITTEN);
}

#[cfg(unix)]
#[test]
fn the_first_removal_reports_a_hook_without_any_installation_journal() {
    first_removal_with_a_foreign_hook(false);
}

#[cfg(unix)]
#[test]
fn the_first_removal_reports_an_edited_extra_hook_after_undoing_its_own() {
    first_removal_with_a_foreign_hook(true);
}
