use std::fs;

use super::*;

#[cfg(unix)]
#[test]
fn a_dangling_configuration_link_stops_setup() {
    let tree = Tree::create();
    let path = tree.home().join(".claude.json");
    std::os::unix::fs::symlink("missing", &path).expect("link");
    let installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    assert!(
        installer.check(&params).is_err(),
        "accepted a dangling configuration link"
    );
    assert!(installer.install(&params).is_err());
    assert_eq!(fs::read_link(path).expect("link"), Path::new("missing"));
    assert!(!tree.home().join(".claude").exists());
    assert!(!installer.records.exists());
}

#[cfg(unix)]
#[test]
fn removal_leaves_a_link_to_an_installed_document_in_place() {
    let tree = Tree::create();
    let installer = tree.installer();
    let params = params(AgentTarget::Codex, InstallScope::User);
    installer.install(&params).expect("install");
    let path = tree.home().join(".codex/config.toml");
    let target = tree.home().join("their.toml");
    let expected = fs::read(&path).expect("document");
    fs::rename(&path, &target).expect("move");
    std::os::unix::fs::symlink(&target, &path).expect("link");
    assert!(
        installer.remove(&params).is_err(),
        "removed through a live configuration link"
    );
    assert_eq!(fs::read_link(path).expect("link"), target);
    assert_eq!(fs::read(target).expect("unchanged"), expected);
    assert!(
        installer
            .layout(&params)
            .expect("layout")
            .skills
            .join("SKILL.md")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn a_linked_configuration_directory_stops_setup() {
    let tree = Tree::create();
    let target = tree.home().join("elsewhere");
    fs::create_dir(&target).expect("directory");
    std::os::unix::fs::symlink(&target, tree.home().join(".codex")).expect("link");
    let installer = tree.installer();
    let params = params(AgentTarget::Codex, InstallScope::User);
    assert!(
        installer.check(&params).is_err(),
        "accepted a linked configuration directory"
    );
    assert!(installer.install(&params).is_err());
    assert!(!target.join("config.toml").exists());
}

fn on_first_skill(path: &Path) -> Option<PathBuf> {
    path.ends_with("SKILL.md").then(|| {
        path.ancestors()
            .nth(4)
            .expect("test home")
            .join(".claude.json")
    })
}

#[test]
fn an_identical_server_added_during_installation_is_not_ours() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    let path = tree.home().join(".claude.json");
    let entry = installer.entry_value(Format::JsonCommandArgs, Some(params.agent));
    let expected = json!({"mcpServers": {SERVER_NAME: entry}}).to_string();
    fs::write(path.with_extension("copy"), &expected).expect("copy");
    installer.before_skill_write = Some(|skill| {
        if let Some(path) = on_first_skill(skill) {
            fs::rename(path.with_extension("copy"), path).expect("another writer");
        }
    });
    assert!(
        installer.install(&params).is_err(),
        "adopted an identical server"
    );
    let record = installer.recorded(&params).expect("read").expect("record");
    assert!(
        record
            .manifest
            .operations
            .iter()
            .chain(&record.pending)
            .all(|op| !names_path(op.path(), &path)),
        "left a claim on another installation"
    );
    assert!(
        tree.installer().install(&params).is_err(),
        "claimed on retry"
    );
    installer.remove(&params).expect("remove only our changes");
    assert_eq!(fs::read_to_string(path).expect("document"), expected);
}

#[test]
fn a_new_file_with_the_same_bytes_stops_the_write() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    let path = tree.home().join(".claude.json");
    fs::write(&path, "{}").expect("document");
    installer.before_skill_write = Some(|skill| {
        if let Some(path) = on_first_skill(skill) {
            fs::rename(&path, path.with_extension("old")).expect("move");
            fs::write(path, "{}").expect("new file");
        }
    });
    assert!(
        installer.install(&params).is_err(),
        "replaced a different file"
    );
    assert_eq!(fs::read_to_string(&path).expect("new file"), "{}");
    tree.installer().install(&params).expect("fresh check");
    installer.remove(&params).expect("remove");
    assert!(path.exists());
}

#[cfg(windows)]
#[test]
fn a_save_while_the_rename_waits_survives() {
    use crate::catalogue::files::tests::{at_the_first_refusal, hold};
    let tree = Tree::create();
    let installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    let path = tree.home().join(".claude.json");
    fs::write(&path, "{}").expect("document");
    let saved = path.clone();
    let (refusals, guard) = at_the_first_refusal(hold(&path), move |holding| {
        drop(holding);
        fs::write(saved, "{ }").expect("save");
    });
    let result = installer.install(&params);
    drop(guard);
    assert_eq!(refusals.get(), 1);
    assert!(result.is_err(), "lost a save on retry");
    assert_eq!(fs::read_to_string(path).expect("document"), "{ }");
}

#[test]
fn a_second_name_for_the_configuration_stops_setup() {
    let tree = Tree::create();
    let path = tree.home().join(".claude.json");
    let target = tree.home().join("other");
    fs::write(&target, "{}").expect("document");
    fs::hard_link(&target, &path).expect("hard link");
    let installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    assert!(installer.check(&params).is_err(), "accepted a hard link");
    assert!(installer.install(&params).is_err());
    assert_eq!(fs::read_to_string(path).expect("document"), "{}");
}

#[test]
fn replacing_the_directory_stops_creation_of_a_missing_document() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::Codex, InstallScope::User);
    let parent = tree.home().join(".codex");
    fs::create_dir(&parent).expect("directory");
    installer.before_skill_write = Some(|skill| {
        if let Some(path) = on_first_skill(skill) {
            let parent = path.with_file_name(".codex");
            fs::rename(&parent, parent.with_extension("old")).expect("move");
            fs::create_dir(parent).expect("new directory");
        }
    });
    assert!(
        installer.install(&params).is_err(),
        "wrote in a different directory"
    );
    assert!(!parent.join("config.toml").exists());
}

#[test]
fn a_save_just_before_the_rename_survives() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::Codex, InstallScope::User);
    let path = tree.home().join(".codex/config.toml");
    fs::create_dir(path.parent().expect("parent")).expect("directory");
    fs::write(&path, "mine = 1\n").expect("document");
    installer.before_server_commit = Some(|path| fs::write(path, "mine = 2\n").expect("save"));
    assert!(
        installer.install(&params).is_err(),
        "overwrote an intervening save"
    );
    assert_eq!(fs::read_to_string(&path).expect("document"), "mine = 2\n");
    let retry = tree.installer();
    retry.install(&params).expect("fresh check");
    retry.remove(&params).expect("remove");
    assert!(
        fs::read_to_string(path)
            .expect("document")
            .contains("mine = 2")
    );
}

#[test]
fn a_late_identical_entry_never_uses_the_new_write_note() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    let path = tree.home().join(".claude.json");
    installer.install(&params).expect("first installation");
    let saved = fs::read(&path).expect("server");
    fs::rename(&path, path.with_extension("copy")).expect("move");
    installer.before_server_commit = Some(|path| {
        fs::rename(path.with_extension("copy"), path).expect("another writer");
    });
    assert!(
        installer.install(&params).is_err(),
        "replaced an identical entry"
    );
    let record = installer.recorded(&params).expect("read").expect("record");
    assert!(
        record
            .pending
            .iter()
            .all(|op| !names_path(op.path(), &path)),
        "kept a failed write note"
    );
    assert!(
        record
            .manifest
            .operations
            .iter()
            .all(|op| !names_path(op.path(), &path)),
        "kept an expired claim"
    );
    assert!(
        tree.installer().install(&params).is_err(),
        "claimed on retry"
    );
    tree.installer().remove(&params).expect("remove");
    assert_eq!(fs::read(path).expect("the other file"), saved);
}

#[test]
fn a_server_saved_after_the_rename_is_not_claimed() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    let path = tree.home().join(".claude.json");
    const EDIT: &str = r#"{"mcpServers":{"kalareach":{"command":"another"}}}"#;
    installer.after_server_commit = Some(|path| fs::write(path, EDIT).expect("save"));
    assert!(
        installer.install(&params).is_err(),
        "claimed the intervening entry"
    );
    let record = installer.recorded(&params).expect("read").expect("record");
    assert!(
        record
            .manifest
            .operations
            .iter()
            .chain(&record.pending)
            .all(|op| !names_path(op.path(), &path)),
        "claimed an edited entry"
    );
    assert!(tree.installer().install(&params).is_err());
    installer.remove(&params).expect("remove");
    assert_eq!(fs::read_to_string(path).expect("document"), EDIT);
}

#[test]
fn a_save_before_removal_survives_the_rewrite() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::Codex, InstallScope::User);
    let path = tree.home().join(".codex/config.toml");
    installer.install(&params).expect("install");
    let original = fs::read_to_string(&path).expect("document");
    installer.before_server_commit = Some(|path| {
        let before = fs::read_to_string(path).expect("read");
        fs::write(path, format!("mine = 3\n{before}")).expect("save");
    });
    assert!(
        installer.remove(&params).is_err(),
        "overwrote a save during removal"
    );
    assert_eq!(
        fs::read_to_string(&path).expect("document"),
        format!("mine = 3\n{original}")
    );
    tree.installer().remove(&params).expect("retry");
    let retained = fs::read_to_string(path).expect("document");
    assert!(!retained.contains(SERVER_NAME));
    assert!(retained.contains("mine = 3"));
}

#[test]
fn a_save_before_removal_survives_deletion() {
    let tree = Tree::create();
    let mut installer = tree.installer();
    let params = params(AgentTarget::ClaudeCode, InstallScope::User);
    let path = tree.home().join(".claude.json");
    installer.install(&params).expect("install");
    installer.before_server_commit =
        Some(|path| fs::write(path, r#"{"theme":"new"}"#).expect("save"));
    assert!(
        installer.remove(&params).is_err(),
        "deleted a concurrent save"
    );
    tree.installer().remove(&params).expect("retry");
    assert_eq!(
        fs::read_to_string(path).expect("document"),
        r#"{"theme":"new"}"#
    );
}

#[test]
fn a_second_name_after_open_stops_the_configuration_read() {
    let tree = Tree::create();
    let path = tree.home().join(".claude.json");
    fs::write(&path, "{}").expect("document");
    let mut installer = tree.installer();
    installer.after_server_open = Some(|path| {
        fs::hard_link(path, path.with_file_name("other")).expect("second name");
    });
    let result = installer.server_document(&path);
    assert!(
        matches!(result, Err(ControllerError::PermissionDenied { .. })),
        "accepted a second name after open"
    );
    assert_eq!(fs::read(&path).expect("original"), b"{}");
    assert_eq!(
        fs::read(path.with_file_name("other")).expect("other"),
        b"{}"
    );
    assert!(!installer.records.exists());
}
