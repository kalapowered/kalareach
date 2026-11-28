//! A macOS release tree that the release's own Developer ID signed, read as it stands, and what a
//! shell of it does with the signature. The cases are run by hand on a machine that holds such a
//! tree, and they are `ignore`d everywhere else: a run that skips them shows nothing.
//!
//! Every case reads the tree from `KR_SIGNED_TREE` and nothing else of the machine: no key, no
//! signing script and no path of the person's. The tree is made either by
//! `scripts/sign-macos-release.sh --no-stage`, which needs the Developer ID key, or by unpacking a
//! published archive, which needs none.
//!
//! The first case runs the signature check in the mode the person names. The second verifies a
//! published release under the tester channel's committed root. The third starts a shell of the
//! tree, a fresh process for each load, and shows that the hardened runtime's library validation
//! holds for it: the shell loads its own module and refuses a module that carries no team.
//!
//! What a zsh load shows is the loading configuration of the shell, not what the plugin host does
//! when it runs: that is `scripts/check-plugin-host-entitlement.sh`. Nothing here shows the first
//! launch of a notarised download (the check's `notarized` mode asks the system's assessment of
//! each file, which is not that), the team's key custody, a tree installed by a new controller, or
//! Windows.

#![cfg(target_os = "macos")]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kr_release::terminal::CAPABILITIES;

/// How long a process of a case may run before the case ends it.
const PROCESS_LIMIT: Duration = Duration::from_secs(20);

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The value of a variable the case needs, which fails the case by its name when it is not set.
fn variable(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => value,
        _ => panic!("{name} is not set, and the case reads nothing else of the machine"),
    }
}

/// The tree the person names.
fn signed_tree() -> PathBuf {
    let tree = PathBuf::from(variable("KR_SIGNED_TREE"));
    assert!(
        tree.join("release.json").is_file(),
        "KR_SIGNED_TREE does not name a release tree: {}",
        tree.display()
    );
    tree
}

fn release_json(tree: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(tree.join("release.json")).expect("release.json"))
        .expect("release.json is JSON")
}

/// The Zsh package of a tree as its manifest names it: the package's directory, and the module
/// directory below it as the package's own layout has it (`lib/zsh/<version>`).
fn zsh_package(tree: &Path) -> (PathBuf, String) {
    let document = release_json(tree);
    let zsh = document["signed"]["shells"]
        .as_array()
        .expect("the manifest lists its shell packages")
        .iter()
        .find(|listed| listed["shell"] == "zsh")
        .expect("the tree carries the Zsh package");
    let identity = zsh["identity"].as_str().expect("the package's identity");
    let search_path = zsh["modules"][0]["search_path"]
        .as_str()
        .expect("the package's module directory");
    let modules = search_path
        .strip_prefix(&format!("shells/zsh/{identity}/"))
        .expect("the module directory is below the package");
    (tree.join("shells/zsh").join(identity), modules.to_owned())
}

/// What one run of a program said.
struct Told {
    succeeded: bool,
    stdout: String,
    stderr: String,
}

impl Told {
    /// The value of the line `name=...` the script printed.
    fn value(&self, name: &str) -> Option<&str> {
        self.stdout
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
    }
}

/// Runs `program`, and ends it through the handle this case holds when it outlasts the limit.
fn run(mut command: Command) -> Told {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the program starts");
    // Both streams are read while the program runs, so that a long answer cannot fill a pipe and
    // hold the program until the limit.
    let reading = |stream: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = reading(
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let stderr = reading(
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("the program is read") {
            break status;
        }
        if started.elapsed() > PROCESS_LIMIT {
            child.kill().expect("the program that hung is ended");
            break child.wait().expect("the program that was ended is reaped");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    Told {
        succeeded: status.success(),
        stdout: stdout.join().expect("the output is read"),
        stderr: stderr.join().expect("the error output is read"),
    }
}

/// A fresh Zsh process that runs `script` and reads no startup file: one process for each load,
/// so that no module an earlier load mapped is seen by a later one.
fn fresh_zsh(zsh: &Path, script: &str) -> Told {
    let mut command = Command::new(zsh);
    command
        .args(["-f", "-c", script])
        .env_clear()
        .env("PATH", "/usr/bin:/bin");
    run(command)
}

/// A system tool, by its path, with its arguments.
fn tool(program: &str, arguments: &[&Path], flags: &[&str]) -> Told {
    let mut command = Command::new(program);
    command.args(flags).args(arguments);
    run(command)
}

/// The signature check, in the mode the person names, holds every file of the tree to what a
/// release is signed as.
///
/// KR-REQ-07.86, the part about the code signature on each executable and module of a signed
/// tree. The mode is `developer-id`, or `notarized`, which also asks the system's assessment of
/// each file and needs the network. Not shown here: a tree for any other mode, the plugin host's
/// behaviour under its entitlement, or the manifest's signature.
#[test]
#[ignore = "by hand: it reads a signed release tree that KR_SIGNED_TREE names"]
fn a_signed_tree_passes_the_signature_check() {
    let tree = signed_tree();
    let mode = variable("KR_SIGNED_TREE_MODE");
    assert!(
        matches!(mode.as_str(), "developer-id" | "notarized"),
        "KR_SIGNED_TREE_MODE is developer-id or notarized, not {mode}"
    );
    let mut command = Command::new("bash");
    command
        .arg(checkout().join("scripts/check-macos-signatures.sh"))
        .arg(&tree)
        .arg(&mode);
    let checked = run(command);
    assert!(checked.succeeded, "{}", checked.stderr);
    assert!(
        checked.stdout.contains(&format!("hold to {mode}")),
        "the check says what it held the tree to: {}",
        checked.stdout
    );
}

/// A published release's manifest is signed by the keys of the tester channel's committed root,
/// and the files of the tree are the ones it lists.
///
/// KR-REQ-07.86, 08.11: the signature on `release.json` is verified under the committed root,
/// not a root made for the run, and the manifest lists the terminal capabilities file. The case
/// asks for `KR_SIGNED_TREE_SEALED=1` and fails first without it, since a tree that the release
/// workflow has not sealed would fail the signature, and a run that skipped the verification must
/// never read as a pass. This shows the published release's signature under the tester root. It
/// shows nothing of the production channel's key custody, of the trust an installed production
/// host holds, or of Windows Authenticode.
#[test]
#[ignore = "by hand: it reads a published release tree that KR_SIGNED_TREE names"]
fn a_published_tree_verifies_under_the_tester_root() {
    assert_eq!(
        std::env::var("KR_SIGNED_TREE_SEALED").as_deref(),
        Ok("1"),
        "KR_SIGNED_TREE_SEALED must be 1: the tree is one the release workflow sealed, not a \
         tree whose manifest a run made its own keys for"
    );
    let tree = signed_tree();
    let mut command = Command::new(env!("CARGO_BIN_EXE_kr-release"));
    command
        .args(["verify", "--tree"])
        .arg(&tree)
        .arg("--root")
        .arg(checkout().join("release/tester-channel/root.json"));
    let verified = run(command);
    assert!(verified.succeeded, "{}", verified.stderr);

    let listed = release_json(&tree)["signed"]["files"]
        .as_array()
        .expect("the manifest lists its files")
        .iter()
        .any(|file| file["path"] == CAPABILITIES);
    assert!(listed, "the manifest lists {CAPABILITIES}");
}

/// A hardened Zsh of the tree loads its own signed module and refuses a module that carries no
/// team.
///
/// KR-REQ-07.86, the part about modules a shell loads: the Zsh package of the tree is copied
/// first and the copy is what runs, so that the tree stays as it was signed. A fresh process
/// loads `zsh/zle` from the copy, and its module path is the copy's directory alone, so the
/// refusal below is not a path that is wrong or a file that is missing. The copy's `zle.so` is
/// then replaced by the same file signed ad hoc, which has no team, and a fresh process refuses
/// it with the system's words for library validation. A fresh process loads `zsh/datetime` from
/// the same copy, still as signed, so the refusal is of the one file. Before any of that, the case
/// refuses a machine whose boot arguments name AMFI, a copy that carries a quarantine mark and a
/// Zsh that holds the entitlement that lifts library validation, since a load there would be
/// accepted or refused for another reason. A tree whose Zsh has no hardened runtime fails at the
/// refusal. This shows the shell's loading configuration, and not the plugin host's.
#[test]
#[ignore = "by hand: it reads a signed release tree that KR_SIGNED_TREE names"]
fn a_hardened_zsh_loads_its_own_signed_module_and_refuses_an_ad_hoc_one() {
    let tree = signed_tree();
    let (package, modules) = zsh_package(&tree);

    // The machine does not lift library validation by its boot arguments. `nvram` exits with a
    // failure when the variable is not set, which is the answer "no boot argument".
    let boot = tool("/usr/sbin/nvram", &[], &["boot-args"]);
    assert!(
        !boot.stdout.to_lowercase().contains("amfi"),
        "the boot arguments name AMFI, which changes what a load is allowed: {}",
        boot.stdout
    );

    // The package is copied, never moved, and the copy is what the loads below run.
    let holder = tempfile::Builder::new()
        .prefix("kr-signed-zsh-")
        .tempdir()
        .expect("a directory on the internal disk");
    let copy = holder.path().join("package");
    let copied = tool("/bin/cp", &[package.as_path(), copy.as_path()], &["-R"]);
    assert!(copied.succeeded, "the package copies: {}", copied.stderr);
    let copy = copy.canonicalize().expect("the copy is there");
    let zsh = copy.join("bin/zsh");
    let directory = copy.join(&modules);

    // A copy that carries the mark of a download is refused by the system for that reason.
    let marks = tool("/usr/bin/xattr", &[copy.as_path()], &["-rl"]);
    assert!(
        marks.succeeded,
        "the copy's marks are read: {}",
        marks.stderr
    );
    assert!(
        !marks.stdout.contains("com.apple.quarantine"),
        "the copy carries a quarantine mark, so a refusal could be Gatekeeper's: {}",
        marks.stdout
    );

    // The executable that runs is the copy's, and it is signed with no entitlement that lifts
    // library validation. Its flags are recorded here and held to the hardened runtime after the
    // loads, so that a tree without it fails at the refusal that shows it.
    let verified = tool(
        "/usr/bin/codesign",
        &[zsh.as_path()],
        &["--verify", "--strict"],
    );
    assert!(
        verified.succeeded,
        "the copy's Zsh passes the signature check: {}",
        verified.stderr
    );
    let details = tool(
        "/usr/bin/codesign",
        &[zsh.as_path()],
        &["-d", "--verbose=4"],
    );
    let flags = details
        .stderr
        .lines()
        .find(|line| line.starts_with("CodeDirectory") && line.contains("flags="))
        .unwrap_or_default()
        .to_owned();
    let entitlements = tool(
        "/usr/bin/codesign",
        &[zsh.as_path()],
        &["-d", "--entitlements", ":-"],
    );
    assert!(
        !entitlements
            .stdout
            .contains("com.apple.security.cs.disable-library-validation"),
        "the copy's Zsh lifts library validation, so it would load any module: {}",
        entitlements.stdout
    );

    // The control: a fresh Zsh from the copy loads its editor, and its module path is the copy's
    // directory and no other.
    let loaded = fresh_zsh(
        &zsh,
        "print -r -- \"module_path=${(j: :)module_path}\"; \
         zmodload zsh/zle && print -r -- zle=loaded",
    );
    let expected = directory.to_string_lossy().into_owned();
    assert_eq!(
        loaded.value("module_path"),
        Some(expected.as_str()),
        "the module path is the copy's directory alone: {}",
        loaded.stderr
    );
    assert_eq!(loaded.value("zle"), Some("loaded"), "{}", loaded.stderr);

    // The copy's editor is replaced by the same file signed ad hoc, which has no team. The new
    // file is signed apart and put in place by a rename, so that the system sees a new file and
    // not the one it has read.
    let module = directory.join("zsh/zle.so");
    let replacement = directory.join("zsh/zle.so.ad-hoc");
    std::fs::copy(&module, &replacement).expect("a copy of the editor");
    let signed = tool(
        "/usr/bin/codesign",
        &[replacement.as_path()],
        &["-f", "-s", "-"],
    );
    assert!(
        signed.succeeded,
        "the copy is signed ad hoc: {}",
        signed.stderr
    );
    std::fs::rename(&replacement, &module).expect("the ad hoc file takes the editor's place");
    let refused = fresh_zsh(&zsh, "zmodload zsh/zle && print -r -- zle=loaded");
    assert!(
        !refused.succeeded && refused.value("zle").is_none(),
        "a hardened Zsh loaded a module that carries no team: {}",
        refused.stdout
    );
    assert!(
        refused.stderr.contains("failed to load module `zsh/zle'")
            && refused.stderr.contains("not valid for use in process")
            && refused.stderr.contains("different Team IDs"),
        "the refusal is the system's, for library validation: {}",
        refused.stderr
    );

    // Another module of the same copy, as signed, still loads, so the refusal was of the one file.
    let datetime = fresh_zsh(&zsh, "zmodload zsh/datetime && print -r -- datetime=loaded");
    assert_eq!(
        datetime.value("datetime"),
        Some("loaded"),
        "{}",
        datetime.stderr
    );

    assert!(
        flags.contains("runtime"),
        "the copy's Zsh has no hardened runtime: {flags}"
    );
}
