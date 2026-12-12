//! `kr setup` through the built program: what the entry refuses before a release is admitted to a
//! store and how it honours a removal after installation.
//!
//! Each admission case works in a host tree of its own, whose home folder, state root and store lie inside the
//! case's own temporary folder, and runs the `kr` of a package manager's prefix, which a first
//! command would admit to the store. The `kr` has one empty folder as its whole search path, so
//! that no program of the machine can be reached from it.

// The host and the releases come from the update suite's harness, which this file uses a part of.
#![allow(dead_code, unused_imports)]
#![cfg(unix)]

#[path = "support/root_namespace.rs"]
mod root_namespace;
mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;

include!("support/update_harness.rs");

/// What a command said, on standard error and on standard output.
fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    )
}

/// A host tree with nothing at the store's place, and the `kr` that a package manager put in its
/// prefix: the program that the entry would admit to the store on its first command. The person's
/// home and working folders stand in the tree from the start, so that a listing taken before a run
/// does not differ from one taken after it by the folders that the run's environment makes.
struct Prefixed {
    host: Host,
    kr: PathBuf,
    search: PathBuf,
    home: PathBuf,
}

impl Prefixed {
    fn new() -> Self {
        let host = Host::bare();
        let home = StartedEnvironment::within(host.tree.root())
            .home()
            .to_path_buf();
        let release = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
        let tree = host
            .scratch("Cellar")
            .join("kalareach")
            .join(release.name().as_str())
            .join("libexec");
        release.write(&tree);
        start_each_once(&tree);
        let kr = tree.join("bin").join(Program::Kr.file_name());
        let search = host.scratch("search");
        Self {
            host,
            kr,
            search,
            home,
        }
    }

    /// Runs `program` with `arguments` as the case's person, with the empty folder as the whole
    /// search path, and ends it at five minutes.
    fn run(&self, program: &Path, arguments: &[&str]) -> Output {
        let child = self
            .host
            .command(program, arguments)
            .env("HOME", &self.home)
            .env("PATH", &self.search)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the program starts");
        finish_within(child, Duration::from_secs(300))
    }
}

/// the order of the refusal: where the account is number 0 (a user namespace that `bwrap` makes,
/// with a process namespace of its own), the built `kr` of a package manager's prefix refuses
/// `setup` with its sentence, no release is admitted and nothing is made under the case's tree. It
/// fails where the namespaces cannot be made, and never passes without a run. The job runs its test
/// program directly, since a namespace made inside another namespace form may be refused.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs `bwrap` and a user namespace that this account may create through it, which some Linux distributions deny an unprivileged account by default; run it with --ignored --exact where one is allowed"]
fn setup_is_refused_as_root_before_a_release_is_admitted_where_the_account_maps_to_root() {
    root_namespace::require();
    let world = Prefixed::new();
    let before = root_namespace::listing(world.host.tree.root());
    let kr = world.kr.display().to_string();
    let arguments = root_namespace::arguments(&kr, &["setup", "--yes"]);
    let refused = world.run(Path::new(root_namespace::BWRAP), &arguments);
    assert_eq!(
        root_namespace::listing(world.host.tree.root()),
        before,
        "nothing was made before the refusal: {}",
        text(&refused)
    );
    assert!(!world.host.store.is_store(), "no release was admitted");
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("does not run as root"),
        "{}",
        text(&refused)
    );
}

/// `setup --json` without `--yes` is refused from its arguments alone, in the form the caller asked
/// for: the built `kr` of a package manager's prefix says so, no release is admitted and nothing is
/// made under the case's tree.
#[test]
fn setup_with_json_and_without_yes_is_refused_before_a_release_is_admitted() {
    let world = Prefixed::new();
    let before = root_namespace::listing(world.host.tree.root());
    let refused = world.run(&world.kr, &["--json", "setup"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("--json needs --yes"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        root_namespace::listing(world.host.tree.root()),
        before,
        "nothing was made before the refusal: {}",
        text(&refused)
    );
    assert!(!world.host.store.is_store(), "no release was admitted");
}

fn agents_only(json: bool) -> Vec<&'static str> {
    use kr_cli::setup::plan::Step;
    let mut args = vec!["setup", "--yes"];
    if json {
        args.push("--json");
    }
    for step in Step::ALL {
        if step != Step::Agents {
            args.extend(["--skip", step.id()]);
        }
    }
    args
}

/// A protected journal can still have every hook, or it can have lost some files.
/// Neither case gives setup permission to repair it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_reports_unfinished_changes_without_touching_the_agent() {
    let mut host = Host::bare();
    let home = StartedEnvironment::within(host.tree.root())
        .home()
        .to_path_buf();
    host.store = Store::at(home.join("store"));
    host.install(&Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1));
    let controller = host.store.stable(Program::Controller);
    host.start_daemon(&controller).await;
    let search = host.scratch("search");
    kr_ipc::testing::place_script(&search.join("codex"), "#!/bin/sh\nexit 1\n");
    let path = [("PATH", search.as_os_str())];
    let (first, report) = host.kr_json_with(&path, &agents_only(true));
    assert!(
        first.status.success() && report["ok"] == true,
        "{}",
        text(&first)
    );
    let hooks = home.join(".codex/hooks.json");
    let original_hooks = std::fs::read(&hooks).expect("installed hooks");
    let skill = home.join(".agents/skills/kalareach-contact/SKILL.md");
    let journal = host
        .tree
        .environment()
        .state_dir()
        .join("agent-tools/codex-user.json");
    let mut record: Value =
        serde_json::from_slice(&std::fs::read(&journal).expect("journal")).expect("record");
    record["version"] = Value::from(3);
    for (state, change, verb, partial) in [
        ("removing", "removal", "remove", false),
        ("removing", "removal", "remove", true),
        ("reinstalling", "reinstallation", "install", true),
    ] {
        assert!(host.stop_the_daemon().await);
        record["state"] = Value::from(state);
        let saved = serde_json::to_vec(&record).expect("record");
        std::fs::write(&journal, &saved).expect("stopped change");
        if state == "removing" && partial {
            std::fs::remove_file(&skill).expect("partial undo");
        }
        host.start_daemon(&controller).await;
        let (child, answer) = host.kr_json(&[
            "skill",
            "install",
            "--from-setup",
            "--agent",
            "codex",
            "--scope",
            "user",
            "--json",
        ]);
        assert!(child.status.success(), "{}", text(&child));
        assert_eq!(
            answer,
            serde_json::json!({"ok":false,"unfinished":"codex","change":change})
        );
        let command = format!("kr skill {verb} --agent codex --scope user");
        for json in [false, true] {
            let (output, report) = host.kr_json_with(&path, &agents_only(json));
            let words = text(&output);
            assert_eq!(output.status.code(), Some(1), "{words}");
            assert!(
                !words.contains("is ready")
                    && !words.contains("left off")
                    && !words.contains("Codex is connected"),
                "{words}"
            );
            assert!(!words.contains("--from-setup"), "{words}");
            if json {
                assert_eq!(report["ok"], false, "{words}");
                let row = report["steps"]
                    .as_array()
                    .expect("steps")
                    .iter()
                    .find(|row| row["step"] == "agents")
                    .expect("agents");
                assert_eq!(row["outcome"], "failed", "{words}");
                let detail = row["detail"].as_str().expect("change and recovery");
                assert!(
                    detail.to_lowercase().contains(change) && detail.contains(&command),
                    "{detail}"
                );
            } else {
                assert!(words.contains("Hooks may still be active"), "{words}");
                assert!(words.lines().any(|line| line == command), "{words}");
            }
        }
        assert_eq!(std::fs::read(&journal).expect("protected"), saved);
        assert_eq!(std::fs::read(&hooks).expect("active hooks"), original_hooks);
        assert_eq!(skill.exists(), !partial);
    }
    // An earlier skip recorded neither the cause nor whether the removal finished.
    let (removed, _) = host.kr_json(&[
        "skill", "remove", "--agent", "codex", "--scope", "user", "--json",
    ]);
    assert!(removed.status.success(), "{}", text(&removed));
    assert!(host.stop_the_daemon().await);
    let receipts = journal.with_file_name("actions");
    std::fs::rename(&receipts, host.tree.root().join("prior-actions"))
        .expect("isolate the next receipt");
    host.start_daemon(&controller).await;
    let guided = [
        "skill",
        "install",
        "--from-setup",
        "--agent",
        "codex",
        "--scope",
        "user",
        "--json",
    ];
    let (sent, skipped) = host.kr_json(&guided);
    assert!(sent.status.success(), "{}", text(&sent));
    assert_eq!(skipped, serde_json::json!({"ok":true,"left_off":"codex"}));
    assert!(host.stop_the_daemon().await);
    let mut paths = std::fs::read_dir(&receipts).expect("receipts");
    let receipt = paths.next().expect("a skip").expect("a file").path();
    assert!(paths.next().is_none());
    let mut old: Value =
        serde_json::from_slice(&std::fs::read(&receipt).expect("skip")).expect("record");
    old.as_object_mut()
        .expect("object")
        .remove("user_protection")
        .expect("protected action");
    std::fs::write(&receipt, old.to_string()).expect("earlier skip");
    std::fs::rename(&journal, host.tree.root().join("prior-journal")).expect("lost journal");
    host.start_daemon(&controller).await;
    let (sent, change) = host.kr_json(&guided);
    assert!(sent.status.success(), "{}", text(&sent));
    assert_eq!(
        change,
        serde_json::json!({"ok":false,"unfinished":"codex","change":"unconfirmed"})
    );
    let (output, _) = host.kr_json_with(&path, &agents_only(false));
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output)
            .lines()
            .any(|line| line == "kr skill status --agent codex --scope user")
    );
    assert!(!skill.exists());
}

/// Setup connects one agent, then the owner removes it.
/// A replacement daemon still sees that choice, even with an unusable setup summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_leaves_removed_codex_off_after_restart_and_connects_new_claude_code() {
    let mut host = Host::bare();
    let home = StartedEnvironment::within(host.tree.root())
        .home()
        .to_path_buf();
    host.store = Store::at(home.join("store"));
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    host.install(&one);
    let controller = host.store.stable(Program::Controller);
    host.start_daemon(&controller).await;
    let search = host.scratch("search");
    kr_ipc::testing::place_script(&search.join("codex"), "#!/bin/sh\nexit 1\n");
    let setup = |host: &Host, json| {
        let (output, report) =
            host.kr_json_with(&[("PATH", search.as_os_str())], &agents_only(json));
        assert!(output.status.success(), "{}", text(&output));
        if json {
            assert_eq!(report["ok"], true, "{report}");
            let row = report["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .find(|step| step["step"] == "agents")
                .expect("agents");
            row["outcome"].as_str().expect("outcome").to_owned()
        } else {
            text(&output)
        }
    };
    let hooks = home.join(".codex/hooks.json");
    let skill = home.join(".agents/skills/kalareach-contact/SKILL.md");
    assert_eq!(setup(&host, true), "done");
    assert!(hooks.is_file() && skill.is_file());
    let user = |verb| {
        [
            "skill", verb, "--agent", "codex", "--scope", "user", "--json",
        ]
    };
    let (end, removed) = host.kr_json(&user("remove"));
    assert!(end.status.success() && removed["ok"] == true, "{removed}");
    assert!(!hooks.exists() && !skill.exists());
    assert!(host.stop_the_daemon().await);
    host.start_daemon(&controller).await;
    let words = setup(&host, false);
    assert!(
        words.contains("left off") && words.contains("kr skill install --agent codex --scope user"),
        "{words}"
    );
    assert!(!words.contains("Codex is connected") && !words.contains("--from-setup"));
    assert!(
        !hooks.exists() && !skill.exists(),
        "setup restored a removal"
    );
    std::fs::write(host.tree.paths().state_root().join("setup.json"), "{")
        .expect("damage the summary");
    kr_ipc::testing::place_script(&search.join("claude"), "#!/bin/sh\nexit 1\n");
    assert_eq!(setup(&host, true), "left off");
    assert!(
        !hooks.exists() && !skill.exists(),
        "a new agent restored Codex"
    );
    assert!(
        home.join(".claude/settings.json").is_file(),
        "missed the new agent"
    );
    let (end, installed) = host.kr_json(&user("install"));
    assert!(
        end.status.success() && installed["install"]["finished"] == true,
        "{installed}"
    );
    assert!(hooks.is_file() && skill.is_file());
    assert_eq!(setup(&host, true), "already done");
}
