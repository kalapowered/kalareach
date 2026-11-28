//! The check of a macOS release tree's signatures, `scripts/check-macos-signatures.sh`, run on
//! stand-ins: a small program, built by the system's compiler, is copied to four places that stand
//! for the Mach-O files of a tree and signed ad hoc with the system's `codesign`, in the shape in
//! which the release signs a tree for the check's `ad-hoc` mode with the pinned `rcodesign`. The
//! control is the tree in that shape, which must pass, and each fault is planted alone in a tree of
//! its own, so that the one message the check prints is the fault's.
//!
//! These cases test the checker, not the release: they show what the script accepts and what it
//! refuses, and not that the files of a release tree are signed the way it expects. The script
//! reads signatures statically, so a machine that does not enforce the hardened runtime runs them
//! the same. They do not show a Developer ID chain, a team, a timestamp or a notarisation.

#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A string of the stand-in program, which lies inside the pages a signature covers.
const MARKER: &str = "kr-signed-marker-0123456789abcdef";

const PROGRAM: &str = "#include <stdio.h>\n\
static const char marker[] = \"kr-signed-marker-0123456789abcdef\";\n\
int main(void) { puts(marker); return 0; }\n";

const ALLOW_UNSIGNED_MEMORY: &str = "com.apple.security.cs.allow-unsigned-executable-memory";

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The small program every tree copies, and the directory the trees are made in.
struct Work {
    directory: tempfile::TempDir,
}

impl Work {
    fn new() -> Self {
        let directory = tempfile::Builder::new()
            .prefix("kr-macos-signatures-")
            .tempdir()
            .expect("a directory");
        let source = directory.path().join("program.c");
        std::fs::write(&source, PROGRAM).expect("the program's text");
        let built = Command::new("/usr/bin/clang")
            .arg("-o")
            .arg(directory.path().join("program"))
            .arg(&source)
            .output()
            .expect("clang runs");
        assert!(built.status.success(), "{}", said(&built));
        Self { directory }
    }

    /// The tree in the shape the release gives it for the `ad-hoc` mode: no entitlement and no hardened
    /// runtime on a file, except the plugin host, which has the hardened runtime and exactly the
    /// entitlement the release gives it.
    fn tree(&self, name: &str) -> PathBuf {
        let tree = self.directory.path().join(name);
        std::fs::create_dir_all(tree.join("bin")).expect("bin");
        std::fs::create_dir_all(tree.join("shells")).expect("shells");
        for file in [
            "bin/kr",
            "bin/kr-worker",
            "bin/kr-plugin-host",
            "shells/module",
        ] {
            std::fs::copy(self.directory.path().join("program"), tree.join(file)).expect("a copy");
            self.sign(&tree.join(file), &[]);
        }
        let entitlements = checkout().join("scripts/macos-entitlements/kr-plugin-host.plist");
        self.sign(
            &tree.join("bin/kr-plugin-host"),
            &[
                "--options",
                "runtime",
                "--entitlements",
                entitlements.to_str().expect("utf-8"),
            ],
        );
        tree
    }

    /// Signs `file` ad hoc again with `options`, from nothing: a signature made with `-f` keeps no
    /// entitlement of the one it replaces.
    fn sign(&self, file: &Path, options: &[&str]) {
        let signed = Command::new("/usr/bin/codesign")
            .args(["-f", "-s", "-"])
            .args(options)
            .arg(file)
            .output()
            .expect("codesign runs");
        assert!(signed.status.success(), "{}", said(&signed));
    }

    /// A file of entitlements, each one set to the value given.
    fn entitlements(&self, name: &str, keys: &[(&str, bool)]) -> PathBuf {
        let entries: String = keys
            .iter()
            .map(|(key, value)| format!("<key>{key}</key><{value}/>"))
            .collect();
        let path = self.directory.path().join(format!("{name}.plist"));
        std::fs::write(
            &path,
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
                 \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>{entries}</dict></plist>\n"
            ),
        )
        .expect("entitlements");
        path
    }

    fn check(&self, tree: &Path, mode: &str) -> Output {
        Command::new("bash")
            .arg(checkout().join("scripts/check-macos-signatures.sh"))
            .arg(tree)
            .arg(mode)
            .output()
            .expect("the script runs")
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The control of a case: the tree in the release's shape passes. A system that accepts an ad hoc
/// file fails it, since then the check could not tell a signed tree from an unsigned one, and what
/// the cases below show would show nothing.
fn control_passes(work: &Work, tree: &Path) {
    let control = work.check(tree, "ad-hoc");
    assert!(
        !said(&control).contains("the system accepts the ad hoc file"),
        "the control failed because the system accepts an ad hoc file: {}",
        said(&control)
    );
    assert!(control.status.success(), "{}", said(&control));
    assert!(
        String::from_utf8_lossy(&control.stdout).contains("4 files hold to ad-hoc"),
        "{}",
        String::from_utf8_lossy(&control.stdout)
    );
}

/// KR-REQ-07.86, the part about code signatures: a tree signed in the release's shape for the
/// `ad-hoc` mode passes the check, and the same tree is refused in the `developer-id` mode,
/// which asks for a Developer ID chain an ad hoc file has none of. A system that accepts an ad hoc
/// file fails every control by name, since the check could not then tell a signed tree from an
/// unsigned one; no case plants such a system, so the script's refusal of one is not shown here.
/// Also not shown here: a tree with a Developer ID signature, which needs an identity this case does
/// not hold.
#[test]
fn an_ad_hoc_tree_passes_the_check_as_ad_hoc_and_is_refused_as_developer_id() {
    let work = Work::new();
    let tree = work.tree("control");
    control_passes(&work, &tree);

    let refused = work.check(&tree, "developer-id");
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    assert!(
        said(&refused).contains("bin/kr has no Developer ID authority"),
        "{}",
        said(&refused)
    );
}

/// KR-REQ-07.86, the part about entitlements: the plugin host has exactly one entitlement, set to
/// true, and no other file has one, so none is sandboxed and none excepts itself from library
/// validation. Each fault is planted alone, with no hardened runtime where the file is not the
/// plugin host, so the entitlement is the only thing the check can refuse: an entitlement on
/// another program, a plugin host without its entitlement, with it set to false, with a second one,
/// an exception to library validation and the App Sandbox.
#[test]
fn an_entitlement_other_than_the_plugin_hosts_one_is_refused() {
    let work = Work::new();
    let control = work.tree("control");
    control_passes(&work, &control);

    let refuses = |what: &str, tree: &Path, message: &str| {
        let refused = work.check(tree, "ad-hoc");
        assert_eq!(
            refused.status.code(),
            Some(1),
            "{what} was not refused: {}",
            said(&refused)
        );
        assert!(
            said(&refused).contains(message),
            "{what}: {}",
            said(&refused)
        );
        assert_eq!(
            said(&refused).lines().count(),
            1,
            "{what} is the one fault of its tree: {}",
            said(&refused)
        );
    };
    let other = "has entitlements, and only bin/kr-plugin-host has one";
    let exactly = "bin/kr-plugin-host must have exactly";

    let tree = work.tree("elsewhere");
    let plist = work.entitlements("jit", &[("com.apple.security.cs.allow-jit", true)]);
    work.sign(
        &tree.join("bin/kr-worker"),
        &["--entitlements", plist.to_str().expect("utf-8")],
    );
    refuses("an entitlement on another program", &tree, other);

    let tree = work.tree("none");
    work.sign(&tree.join("bin/kr-plugin-host"), &["--options", "runtime"]);
    refuses(
        "a plugin host without its entitlement",
        &tree,
        &format!("{exactly} {{\"{ALLOW_UNSIGNED_MEMORY}\": true}}, and has: none"),
    );

    let tree = work.tree("false");
    let plist = work.entitlements("false", &[(ALLOW_UNSIGNED_MEMORY, false)]);
    work.sign(
        &tree.join("bin/kr-plugin-host"),
        &[
            "--options",
            "runtime",
            "--entitlements",
            plist.to_str().expect("utf-8"),
        ],
    );
    refuses(
        "an entitlement set to false",
        &tree,
        &format!("and has: {{\"{ALLOW_UNSIGNED_MEMORY}\": false}}"),
    );

    let tree = work.tree("two");
    let plist = work.entitlements(
        "two",
        &[
            (ALLOW_UNSIGNED_MEMORY, true),
            ("com.apple.security.cs.allow-jit", true),
        ],
    );
    work.sign(
        &tree.join("bin/kr-plugin-host"),
        &[
            "--options",
            "runtime",
            "--entitlements",
            plist.to_str().expect("utf-8"),
        ],
    );
    refuses("a second entitlement on the plugin host", &tree, exactly);

    let tree = work.tree("library-validation");
    let plist = work.entitlements(
        "library-validation",
        &[("com.apple.security.cs.disable-library-validation", true)],
    );
    work.sign(
        &tree.join("shells/module"),
        &["--entitlements", plist.to_str().expect("utf-8")],
    );
    refuses("an exception to library validation", &tree, other);

    let tree = work.tree("sandbox");
    let plist = work.entitlements("sandbox", &[("com.apple.security.app-sandbox", true)]);
    work.sign(
        &tree.join("bin/kr"),
        &["--entitlements", plist.to_str().expect("utf-8")],
    );
    refuses("the App Sandbox", &tree, other);
}

/// KR-REQ-07.86, the part about the hardened runtime: in the `ad-hoc` mode the plugin host has the
/// hardened runtime and no other file has it, and in the `developer-id` mode every file has it.
/// Each fault is planted alone, with the entitlements the release gives, so the runtime flag is the
/// only thing the check can refuse: a plugin host without the flag, and another file with it. The
/// `developer-id` mode names a file that lacks the flag and does not name the plugin host, which
/// has it.
#[test]
fn the_hardened_runtime_is_the_plugin_hosts_alone_in_an_ad_hoc_tree() {
    let work = Work::new();
    let control = work.tree("control");
    control_passes(&work, &control);

    let tree = work.tree("no-runtime");
    let entitlements = checkout().join("scripts/macos-entitlements/kr-plugin-host.plist");
    work.sign(
        &tree.join("bin/kr-plugin-host"),
        &["--entitlements", entitlements.to_str().expect("utf-8")],
    );
    let refused = work.check(&tree, "ad-hoc");
    assert_eq!(
        refused.status.code(),
        Some(1),
        "a plugin host without the hardened runtime was not refused: {}",
        said(&refused)
    );
    assert!(
        said(&refused).contains("bin/kr-plugin-host does not have the hardened runtime"),
        "{}",
        said(&refused)
    );
    assert_eq!(said(&refused).lines().count(), 1, "{}", said(&refused));

    let tree = work.tree("runtime-elsewhere");
    work.sign(&tree.join("shells/module"), &["--options", "runtime"]);
    let refused = work.check(&tree, "ad-hoc");
    assert_eq!(
        refused.status.code(),
        Some(1),
        "the hardened runtime on another file was not refused: {}",
        said(&refused)
    );
    assert!(
        said(&refused).contains(
            "shells/module has the hardened runtime, which an ad hoc file has only when it is the plugin host"
        ),
        "{}",
        said(&refused)
    );
    assert_eq!(said(&refused).lines().count(), 1, "{}", said(&refused));

    let refused = work.check(&control, "developer-id");
    assert!(
        said(&refused).contains("bin/kr does not have the hardened runtime"),
        "{}",
        said(&refused)
    );
    assert!(
        !said(&refused).contains("bin/kr-plugin-host does not have the hardened runtime"),
        "{}",
        said(&refused)
    );
}

/// KR-REQ-07.86, the part about signed files: each Mach-O file of a tree passes
/// `codesign --verify --strict`. Each fault is planted alone, so the signature is the only thing
/// the check can refuse: a file with no signature, and a file with one byte changed inside the
/// pages the signature covers, which is still a Mach-O file that the system's `file` reads as one.
#[test]
fn a_file_without_a_signature_or_changed_after_signing_is_refused() {
    let work = Work::new();
    let control = work.tree("control");
    control_passes(&work, &control);

    let tree = work.tree("unsigned");
    let removed = Command::new("/usr/bin/codesign")
        .arg("--remove-signature")
        .arg(tree.join("bin/kr"))
        .output()
        .expect("codesign runs");
    assert!(removed.status.success(), "{}", said(&removed));
    let refused = work.check(&tree, "ad-hoc");
    assert_eq!(
        refused.status.code(),
        Some(1),
        "a file with no signature was not refused: {}",
        said(&refused)
    );
    assert!(
        said(&refused).contains("bin/kr does not pass codesign --verify --strict"),
        "{}",
        said(&refused)
    );
    assert_eq!(said(&refused).lines().count(), 1, "{}", said(&refused));

    let tree = work.tree("changed");
    let file = tree.join("bin/kr");
    let mut bytes = std::fs::read(&file).expect("a program");
    let at = bytes
        .windows(MARKER.len())
        .position(|window| window == MARKER.as_bytes())
        .expect("the program holds its marker");
    bytes[at] ^= 1;
    std::fs::write(&file, bytes).expect("a changed program");
    let kind = Command::new("/usr/bin/file")
        .arg("-b")
        .arg(&file)
        .output()
        .expect("file runs");
    assert!(
        String::from_utf8_lossy(&kind.stdout).contains("Mach-O"),
        "the changed file is still a Mach-O file: {}",
        String::from_utf8_lossy(&kind.stdout)
    );
    let refused = work.check(&tree, "ad-hoc");
    assert_eq!(
        refused.status.code(),
        Some(1),
        "a file changed after signing was not refused: {}",
        said(&refused)
    );
    assert!(
        said(&refused).contains("bin/kr does not pass codesign --verify --strict"),
        "{}",
        said(&refused)
    );
    assert_eq!(said(&refused).lines().count(), 1, "{}", said(&refused));
}
