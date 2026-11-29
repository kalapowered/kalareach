//! The script that runs the iOS session package's unit tests on a Mac, run against stand-ins for
//! `xcodebuild`, `xcrun`, `sw_vers`, `python3` and `rm`: what it keeps of the tests' results when the
//! tool that reads the result bundle fails, and the status it ends with. The `rm` stand-in only
//! records its arguments, so that no case, and no changed copy of the script, can remove a file of
//! the machine.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use tempfile::TempDir;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// `xcodebuild`: it answers `-version` and otherwise leaves a result bundle at the path that
/// `-resultBundlePath` names, as Xcode does whether the tests pass or fail, and ends with the status
/// the case put in the rig.
const XCODEBUILD: &str = r#"#!/bin/bash
echo "xcodebuild $*" >> "$RIG/calls.log"
if [ "$1" = "-version" ]; then
  echo "Xcode 99.1"
  echo "Build version 99A1"
  exit 0
fi
while [ $# -gt 0 ]; do
  case "$1" in
    -resultBundlePath) bundle="$2"; shift ;;
  esac
  shift
done
mkdir -p "$bundle"
echo "a result bundle" > "$bundle/Info.plist"
exit "$(cat "$RIG/xcodebuild.status")"
"#;

/// `xcrun xcresulttool`: it prints the result tree the rig holds, or says that the bundle cannot
/// be read, by the status the case put in the rig.
const XCRUN: &str = r#"#!/bin/bash
echo "xcrun $*" >> "$RIG/calls.log"
if [ "$(cat "$RIG/xcresulttool.status")" -ne 0 ]; then
  echo "xcresulttool: the result bundle cannot be read" >&2
  exit 1
fi
cat "$RIG/tree.json"
"#;

const SW_VERS: &str = r#"#!/bin/bash
case "$1" in
  -productVersion) echo "99.0" ;;
  -buildVersion) echo "99B1" ;;
esac
"#;

/// The script only looks for `python3` on the path: DEVELOPER_DIR names the Xcode, so it never runs.
const PYTHON3: &str = "#!/bin/bash\nexit 1\n";

/// `rm` that records its arguments and removes nothing.
const RM: &str = r#"#!/bin/bash
echo "$*" >> "$RIG/rm.log"
"#;

const TREE: &str = r#"{"testNodes":[{"name":"a result tree"}]}"#;

/// Held while a stand-in is written and while the script is started, so that no process is forked
/// between the writing of one program and the start of it by another case: a child that inherits
/// the descriptor of a file being written makes that file's start fail as busy.
static SPAWNING: Mutex<()> = Mutex::new(());

fn write_program(path: &Path, text: &str) {
    let _writing = SPAWNING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fs::write(path, text).expect("a stand-in");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("a mode");
}

struct Rig {
    dir: TempDir,
}

struct Outcome {
    status: i32,
    stderr: String,
}

impl Rig {
    /// A rig in which `xcodebuild` ends with `xcodebuild` and the tool that reads the result bundle
    /// with `xcresulttool`.
    fn new(xcodebuild: i32, xcresulttool: i32) -> Self {
        let dir = tempfile::tempdir().expect("a folder for the rig");
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).expect("the stand-ins' folder");
        fs::create_dir_all(dir.path().join("tmp")).expect("the temporary folder");
        for (name, text) in [
            ("xcodebuild", XCODEBUILD),
            ("xcrun", XCRUN),
            ("sw_vers", SW_VERS),
            ("python3", PYTHON3),
            ("rm", RM),
        ] {
            write_program(&bin.join(name), text);
        }
        fs::write(dir.path().join("xcodebuild.status"), xcodebuild.to_string())
            .expect("the status of xcodebuild");
        fs::write(
            dir.path().join("xcresulttool.status"),
            xcresulttool.to_string(),
        )
        .expect("the status of xcresulttool");
        fs::write(dir.path().join("tree.json"), TREE).expect("a result tree");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Where the script is asked to write the result tree. The bundle is kept beside it.
    fn results(&self) -> PathBuf {
        self.path("evidence/ios-session/unit-tests.json")
    }

    fn bundle(&self) -> PathBuf {
        self.path("evidence/ios-session/unit-tests.xcresult")
    }

    fn run(&self) -> Outcome {
        let mut command = Command::new("/bin/bash");
        command
            .arg("scripts/ios-session-tests.sh")
            .arg(format!("--results={}", self.results().display()))
            .current_dir(repository())
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.path("bin").display()
                ),
            )
            .env("RIG", self.dir.path())
            .env("TMPDIR", self.path("tmp"))
            .env("DEVELOPER_DIR", self.path("developer"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = {
            let _spawning = SPAWNING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            command.spawn().expect("bash runs the script")
        };
        let output = child.wait_with_output().expect("the script ends");
        Outcome {
            status: output
                .status
                .code()
                .expect("the script ends by its own status"),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// What the script asked `rm` to remove, one call to a line.
    fn removals(&self) -> Vec<String> {
        fs::read_to_string(self.path("rm.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The script removes the one folder it made in the temporary folder, and nothing else.
    fn assert_only_its_own_folder_was_removed(&self, what: &str) {
        let removals = self.removals();
        let prefix = format!("-rf {}/kr-session-tests.", self.path("tmp").display());
        assert!(
            removals.len() == 1 && removals[0].starts_with(&prefix),
            "{what}: the removals were {removals:?}, not one `{prefix}...`"
        );
    }
}

/// A result bundle that `xcresulttool` cannot read is kept for diagnosis, with no result tree, and
/// the run fails: with `xcodebuild`'s own status when the tests failed, and with 1 when they passed.
#[test]
fn a_result_bundle_that_xcresulttool_cannot_read_is_kept_and_the_run_fails() {
    for (xcodebuild, expected) in [(0, 1), (65, 65)] {
        let rig = Rig::new(xcodebuild, 1);
        let outcome = rig.run();
        let what = format!("xcodebuild ending with {xcodebuild}");
        assert_eq!(outcome.status, expected, "{what}: {}", outcome.stderr);
        assert!(
            outcome
                .stderr
                .contains("xcresulttool could not read the result bundle"),
            "{what}: {}",
            outcome.stderr
        );
        assert_eq!(
            fs::read_to_string(rig.bundle().join("Info.plist")).ok(),
            Some("a result bundle\n".to_owned()),
            "{what}: the result bundle was not kept"
        );
        assert!(
            !rig.results().exists(),
            "{what}: a result tree was written for a bundle that could not be read"
        );
        rig.assert_only_its_own_folder_was_removed(&what);
    }
}

/// A result bundle that `xcresulttool` reads is kept beside the result tree it printed, and the
/// script ends with `xcodebuild`'s status whether the tests passed or failed.
#[test]
fn the_result_tree_and_the_bundle_are_kept_and_the_status_is_xcodebuilds() {
    for xcodebuild in [0, 65] {
        let rig = Rig::new(xcodebuild, 0);
        let outcome = rig.run();
        let what = format!("xcodebuild ending with {xcodebuild}");
        assert_eq!(outcome.status, xcodebuild, "{what}: {}", outcome.stderr);
        assert_eq!(
            fs::read_to_string(rig.results()).ok(),
            Some(TREE.to_owned()),
            "{what}: the result tree was not kept"
        );
        assert_eq!(
            fs::read_to_string(rig.bundle().join("Info.plist")).ok(),
            Some("a result bundle\n".to_owned()),
            "{what}: the result bundle was not kept"
        );
        rig.assert_only_its_own_folder_was_removed(&what);
    }
}
