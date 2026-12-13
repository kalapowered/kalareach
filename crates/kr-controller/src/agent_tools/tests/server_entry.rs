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
