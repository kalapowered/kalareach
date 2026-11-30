//! How the scripts that run a deployment of the web repository's local driver, and the push run's
//! control files, behave.
//!
//! The backup checkpoint runs here from a copy of the tree against a stand-in `node` that is the driver
//! in each form it takes (one that prints one `origin` line and exits 0, and one that holds for the
//! deployment's life and prints a last line), and a stand-in `cargo` that passes every leg. The push
//! script's control files (`done-*`, `act-<k>`, `want`, `test-status`, `tap-order`) are run through the
//! script's own functions, cut out of the script, with a stand-in `mv` that holds each move of a
//! temporary file until the case lets it go, so a reader that waits for the name is shown to find the
//! whole text at its first sight. The same script's closing functions (`start_gateway`,
//! `end_processes` and `finish`) are run at an exit status of 0 over a run folder of the case's own, with
//! a stand-in gateway launcher, to show when the folder is removed and when it is kept. Every case works
//! in a folder it made.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// How long a script or a hold is given before the case says it did not happen.
const BOUND: Duration = Duration::from_secs(120);

fn place(directory: &Path, name: &str, text: &str) {
    fs::create_dir_all(directory).expect("a directory");
    let source = directory.join(format!("{name}.text"));
    fs::write(&source, text).expect("a program");
    kr_ipc::testing::place_program(&source, &directory.join(name));
}

fn copy_into(root: &Path, relative: &str) {
    let target = root.join(relative);
    fs::create_dir_all(target.parent().expect("a parent")).expect("a directory");
    fs::copy(repository().join(relative), target).expect("the file copies");
}

fn copy_libraries(root: &Path) {
    for entry in fs::read_dir(repository().join("scripts/lib")).expect("the libraries") {
        let entry = entry.expect("an entry");
        if entry.path().is_file() {
            copy_into(
                root,
                &format!("scripts/lib/{}", entry.file_name().to_string_lossy()),
            );
        }
    }
}

/// Runs `command` to its end within `BOUND`, ending it itself when it does not end, and gives its
/// status and what it printed. The output goes to files, so what a stand-in left running cannot hold
/// the case's read of it.
fn to_its_end(mut command: Command, folder: &Path) -> (Option<i32>, String) {
    let out = folder.join("script.out");
    let file = fs::File::create(&out).expect("an output file");
    let mut child = command
        .stdin(Stdio::null())
        .stdout(file.try_clone().expect("a handle"))
        .stderr(file)
        .spawn()
        .expect("the script starts");
    let begun = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("its state") {
            break status;
        }
        if begun.elapsed() > BOUND {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{command:?} did not end within {BOUND:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    (
        status.code(),
        fs::read_to_string(out).expect("what it printed"),
    )
}

fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    let begun = Instant::now();
    while !condition() {
        if begun.elapsed() > BOUND {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

// ---- The backup checkpoint and the driver's two forms ------------------------------------------

/// `node`: the driver's JSON reader for the script's `member`, and otherwise the case's driver.
const NODE: &str = r#"#!/bin/bash
echo "node $*" >>"$RIG/calls.log"
if [ "$1" = -e ]; then
  exec /usr/bin/python3 -I -c 'import json, sys
try:
    value = json.loads(sys.argv[1])[sys.argv[2]]
except Exception:
    value = None
sys.stdout.write("" if value is None else str(value))' "$3" "$4"
fi
exec /bin/bash "$RIG/driver.sh" "$@"
"#;

/// `cargo`: every build and every leg passes and says what it proved at each origin it was given,
/// unless the case says the legs fail.
const CARGO: &str = r#"#!/bin/bash
echo "cargo $*" >>"$RIG/calls.log"
case "$*" in *--no-run*) exit 0 ;; esac
if [ -n "${KR_BACKUP_RUN_DIR:-}" ]; then
  mkdir -p "$KR_BACKUP_RUN_DIR"
  printf 'settings=a\n' >"$KR_BACKUP_RUN_DIR/expected-objects.txt"
fi
if [ -f "$RIG/legs-fail" ]; then
  echo "thread 'x' panicked at x.rs:1:1:"
  echo "a stand-in leg failed"
  exit 101
fi
for each in KR_DEPLOYED_ORIGIN KR_BACKUP_SECOND_ORIGIN KR_BACKUP_SOURCE_ORIGIN KR_BACKUP_TARGET_ORIGIN; do
  value="${!each:-}"
  [ -z "$value" ] || echo "leg: proved something ($value)"
done
echo "test result: ok. 1 passed; 0 failed"
"#;

/// The driver. Its form is in `$RIG/form`: `old` prints one `origin` line and exits 0; `slow` is the
/// same after 0.3 s; `held` prints an `origin` line with `holder`, holds until its `stop`, prints its
/// `ended` line and exits; `linger` is `held` that stays after its last line while the script that
/// started it lives (at most 60 s: half of `BOUND`, so that a script that waits for it is seen to
/// have waited before the case gives up); `noisy` is `old` that first writes a line of JSON to its error
/// stream; `ended-first` and `error-first` print that one line and exit 1.
const DRIVER: &str = r#"#!/bin/bash
shift
step=$1
shift
name=""; state=""; port=""; tokens=""
while [ $# -gt 0 ]; do
  case "$1" in
    --name) name=$2; shift ;;
    --state) state=$2; shift ;;
    --port) port=$2; shift ;;
    --tokens) tokens=$2; shift ;;
    --from | --export | --days | --expect) shift ;;
  esac
  shift
done
form="$(cat "$RIG/form")"
ENDED='"ended":true,"clean":true,"reason":"stop","strays":[],"left":[]'
case "$step" in
  start | prepare)
    [ -n "$port" ] || port=$((21000 + $(printf '%s' "$name" | cksum | cut -d' ' -f1) % 1000))
    mkdir -p "$state/$name"
    line="{\"step\":\"$step\",\"name\":\"$name\",\"origin\":\"http://127.0.0.1:$port\",\"migrated\":0"
    case "$form" in
      old) echo "$line}"; exit 0 ;;
      slow) sleep 0.3; echo "$line}"; exit 0 ;;
      noisy) echo '{"warning":"a stand-in warning"}' >&2; echo "$line}"; exit 0 ;;
      ended-first) echo "{\"step\":\"$step\",$ENDED}"; exit 1 ;;
      error-first) echo "{\"step\":\"$step\",\"error\":\"a stand-in failure\"}"; exit 1 ;;
    esac
    echo "$line,\"holder\":true}"
    n=0
    while [ ! -e "$state/$name.stop" ] && [ "$n" -lt 150 ]; do sleep 0.1; n=$((n + 1)); done
    echo "{\"step\":\"$step\",$ENDED}"
    if [ "$form" = linger ] && [ "$name" = first ]; then
      n=0
      while kill -0 "$PPID" 2>/dev/null && [ "$n" -lt 600 ]; do sleep 0.1; n=$((n + 1)); done
      if kill -0 "$PPID" 2>/dev/null; then echo cap >"$RIG/gone-$name"; else echo parent-gone >"$RIG/gone-$name"; fi
    elif [ -e "$state/$name.stop" ]; then
      : >"$RIG/ended-$name"
    else
      : >"$RIG/cap-$name"
    fi
    exit 0
    ;;
  stop)
    if [ -n "$name" ]; then
      [ ! -d "$state/$name" ] || : >"$state/$name.stop"
    else
      for each in "$state"/*/; do [ ! -d "$each" ] || : >"${each%/}.stop"; done
    fi
    echo '{"step":"stop","stopped":[]}'
    # The stop of the whole state folder, which the script's cleanup asks for last, can fail alone.
    if [ -z "$name" ] && [ -f "$RIG/stop-all-fails" ]; then exit 1; fi
    exit 0
    ;;
  sign-in)
    if [ -f "$RIG/swap" ]; then
      rm -f "$RIG/swap"
      folder="$(dirname "$tokens")"
      mv "$folder" "$folder.moved"
      mkdir "$folder"
    fi
    : >>"$tokens"
    echo '{"step":"sign-in"}'
    ;;
  export) echo '{"step":"export","export_id":"e1"}' ;;
  sweep) echo '{"step":"sweep","objects":3}' ;;
  age) echo '{"step":"age","aged":2}' ;;
  restore) echo '{"step":"restore","recovery_id":"r1"}' ;;
esac
exit 0
"#;

/// What a run of the backup checkpoint did.
struct Backup {
    directory: TempDir,
    status: Option<i32>,
    output: String,
    calls: Vec<String>,
}

impl Backup {
    /// The folders the script made for its run under the case's temporary folder.
    fn run_folders(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(self.directory.path().join("scratch"))
            .expect("the temporary folder")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("kr-e2e-backup-"))
            })
            .collect();
        found.sort();
        found
    }

    fn driver_calls(&self) -> Vec<&String> {
        self.calls
            .iter()
            .filter(|call| call.contains("local-restore.mjs"))
            .collect()
    }

    fn rig(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.directory.path().join("rig").join(name)).ok()
    }

    /// The folder the run made for its evidence, which its output names.
    fn evidence(&self) -> PathBuf {
        PathBuf::from(
            self.output
                .lines()
                .find_map(|line| line.strip_prefix("  evidence: "))
                .expect("the run names its evidence folder"),
        )
    }

    /// What the script kept of the driver's own words.
    fn driver_log(&self) -> String {
        fs::read_to_string(self.evidence().join("driver.log")).unwrap_or_default()
    }
}

/// Runs the checkpoint against a loopback origin with the driver in `form` and the case's flags
/// (`legs-fail`, `swap`, `stop-all-fails`) set in the rig.
fn backup(form: &str, flags: &[&str], extra: &[(&str, &str)]) -> Backup {
    let directory = TempDir::new().expect("a directory");
    let root = directory.path();
    let tree = root.join("tree");
    let tools = root.join("tools");
    let rig = root.join("rig");
    let web = root.join("web");
    fs::create_dir_all(&rig).expect("a directory");
    fs::write(rig.join("form"), form).expect("a form");
    fs::write(rig.join("calls.log"), "").expect("a record");
    for flag in flags {
        fs::write(rig.join(flag), "").expect("a flag");
    }
    copy_into(&tree, "scripts/e2e-backup.sh");
    copy_libraries(&tree);
    fs::write(rig.join("driver.sh"), DRIVER).expect("the driver");
    place(&tools, "node", NODE);
    place(&tools, "cargo", CARGO);
    for file in [
        "infra/scripts/testing/local-restore.mjs",
        "apps/site/dist/index.html",
    ] {
        fs::create_dir_all(web.join(file).parent().expect("a parent")).expect("a directory");
        fs::write(web.join(file), "").expect("a file");
    }
    place(
        &web.join("node_modules/.bin"),
        "wrangler",
        "#!/bin/sh\nexit 0\n",
    );
    fs::create_dir_all(root.join("scratch")).expect("a directory");
    fs::create_dir_all(root.join("home")).expect("a directory");
    let mut command = Command::new("/bin/bash");
    command
        .arg(tree.join("scripts/e2e-backup.sh"))
        .arg("http://127.0.0.1:8805")
        .current_dir(&tree)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("scratch"))
        .env("KR_TEST_ARTIFACTS_DIR", root.join("scratch/artefacts"))
        .env("KR_WEB_TREE", &web)
        .env("RIG", &rig);
    for (name, value) in extra {
        command.env(name, value);
    }
    let (status, output) = to_its_end(command, root);
    let calls = fs::read_to_string(rig.join("calls.log"))
        .expect("the record")
        .lines()
        .map(str::to_string)
        .collect();
    Backup {
        directory,
        status,
        output,
        calls,
    }
}

const NAMES: [&str; 7] = [
    "first",
    "second",
    "retention",
    "history",
    "sync",
    "source",
    "target",
];

#[test]
fn a_driver_that_prints_one_origin_line_and_exits_is_accepted_and_the_run_folder_goes() {
    let run = backup("old", &[], &[]);
    assert_eq!(run.status, Some(0), "{}", run.output);
    let calls = run.driver_calls();
    for name in NAMES {
        assert!(
            calls.iter().any(|call| {
                (call.contains(" start ") || call.contains(" prepare "))
                    && call.contains(&format!("--name {name} "))
            }),
            "{name} was started: {calls:?}"
        );
    }
    assert!(
        calls
            .iter()
            .all(|call| !call.contains("--held") && !call.contains("--remove")),
        "the script passes neither --held nor --remove: {calls:?}"
    );
    assert!(
        run.run_folders().is_empty(),
        "the run's folder is removed after a run that passed: {:?}\n{}",
        run.run_folders(),
        run.output
    );
}

#[test]
fn a_holding_driver_is_stopped_and_every_launcher_has_ended_before_the_run_folder_goes() {
    let run = backup("held", &[], &[]);
    assert_eq!(run.status, Some(0), "{}", run.output);
    for name in NAMES {
        assert!(
            run.rig(&format!("ended-{name}")).is_some()
                && run.rig(&format!("cap-{name}")).is_none(),
            "the launcher of {name} was not ended by the script's stop before the script ended\n{}",
            run.output
        );
    }
    assert!(
        run.driver_calls()
            .iter()
            .all(|call| !call.contains("--held") && !call.contains("--remove")),
        "the script passes neither --held nor --remove: {:?}",
        run.driver_calls()
    );
    assert!(
        run.run_folders().is_empty(),
        "{:?}\n{}",
        run.run_folders(),
        run.output
    );
}

#[test]
fn a_first_line_that_is_not_an_origin_is_not_readiness() {
    for form in ["ended-first", "error-first"] {
        let run = backup(form, &[], &[]);
        assert_eq!(run.status, Some(1), "{form}: {}", run.output);
        assert!(
            run.output.contains("no local deployment served on"),
            "{form}: {}",
            run.output
        );
        assert!(
            run.driver_calls()
                .iter()
                .all(|call| !call.contains(" sign-in ")),
            "{form}: nothing was signed in to a deployment that did not serve: {:?}",
            run.driver_calls()
        );
        assert_eq!(run.run_folders().len(), 1, "{form}: the folder stays");
    }
}

#[test]
fn a_launcher_that_prints_its_line_after_a_moment_and_exits_is_read_once_more_and_accepted() {
    let run = backup("slow", &[], &[]);
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert!(
        run.run_folders().is_empty(),
        "{:?}\n{}",
        run.run_folders(),
        run.output
    );
}

#[test]
fn a_launcher_that_prints_its_last_line_and_stays_is_failed_at_its_deadline_and_not_waited_for() {
    let run = backup("linger", &[], &[("KR_LAUNCHER_END_SECONDS", "1")]);
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains(
            "a local deployment did not stop: its record and the run directory were kept"
        ),
        "{}",
        run.output
    );
    assert_eq!(run.run_folders().len(), 1, "the folder stays");
    let directory = run.directory.path().join("rig/gone-first");
    assert!(
        wait_until(|| directory.exists()),
        "the launcher that stayed never saw its script end"
    );
    assert_eq!(
        run.rig("gone-first").as_deref(),
        Some("parent-gone\n"),
        "the script ended while the launcher was still there, and did not wait for it"
    );
}

#[test]
fn a_launcher_that_stays_is_named_with_its_output_file_and_the_reason_is_kept_to_the_end_of_the_run()
 {
    let run = backup("linger", &[], &[("KR_LAUNCHER_END_SECONDS", "1")]);
    assert_eq!(run.status, Some(1), "{}", run.output);
    let log = run.driver_log();
    // The reason of the launcher that stayed is the last thing the cleanup says, though the launchers
    // it ended after it ended without a word.
    let said = format!(
        "at the end of the run: the launcher of first was still running at its deadline (its output is in {}/launcher-first.log)",
        run.evidence().display()
    );
    assert!(
        log.lines().any(|line| line == said),
        "the driver log does not hold {said:?}:\n{log}"
    );
    let gone = run.directory.path().join("rig/gone-first");
    assert!(
        wait_until(|| gone.exists()),
        "the launcher that stayed never saw its script end"
    );
}

#[test]
fn a_launcher_that_writes_json_to_its_error_stream_first_is_accepted_and_its_words_are_kept() {
    let run = backup("noisy", &[], &[]);
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert!(
        run.driver_log().contains("a stand-in warning"),
        "the launcher's error stream is kept in the driver log:\n{}",
        run.driver_log()
    );
}

#[test]
fn a_last_stop_that_failed_after_every_leg_passed_keeps_the_run_folder_and_says_where_it_is() {
    let run = backup("old", &["stop-all-fails"], &[]);
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains(" 0 failed, 0 did not run"),
        "every leg passed before the last stop: {}",
        run.output
    );
    let kept = run.run_folders();
    assert_eq!(kept.len(), 1, "the folder stays: {}", run.output);
    assert!(
        run.output.contains(&kept[0].display().to_string()),
        "the folder's path is said:\n{}",
        run.output
    );
}

#[test]
fn a_leg_that_failed_keeps_the_run_folder() {
    let run = backup("old", &["legs-fail"], &[]);
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert_eq!(
        run.run_folders().len(),
        1,
        "the folder stays: {}",
        run.output
    );
}

#[test]
fn a_run_folder_that_another_folder_took_the_place_of_is_kept_and_not_removed() {
    let run = backup("old", &["swap"], &[]);
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains("is not the folder this run made"),
        "{}",
        run.output
    );
    let kept = run.run_folders();
    assert_eq!(kept.len(), 2, "the folder and its replacement: {kept:?}");
    assert!(
        kept.iter()
            .any(|path| path.to_string_lossy().ends_with(".moved") && path.join("web").is_dir()),
        "the folder the run made was not removed: {kept:?}"
    );
}

// ---- The push run's control files -------------------------------------------------------------

/// `mv`: a move of a temporary file onto its name is held until the case lets it go, so that what
/// the case sees at the hold is what a reader that waits for the name could see.
const HOLDING_MV: &str = r#"#!/bin/bash
case "$1" in
  *.tmp)
    base="$(basename "$2")"
    : >"$RIG/held-$base"
    n=0
    while [ ! -e "$RIG/go-$base" ] && [ "$n" -lt 2400 ]; do /bin/sleep 0.05; n=$((n + 1)); done
    ;;
esac
exec /bin/mv "$@"
"#;

/// `sleep`: with `$RIG/hold-sleep` it says that a pass of a wait loop came round (a line more in
/// `$RIG/sleeps`) and waits for the case to say go; without it, it sleeps.
const HOLDING_SLEEP: &str = r#"#!/bin/bash
if [ -f "$RIG/hold-sleep" ]; then
  : >"$RIG/slept"
  echo >>"$RIG/sleeps"
  n=0
  while [ ! -e "$RIG/go-sleep" ] && [ "$n" -lt 2400 ]; do /bin/sleep 0.05; n=$((n + 1)); done
  rm -f "$RIG/go-sleep" "$RIG/slept"
  exit 0
fi
exec /bin/sleep "$@"
"#;

/// The text of the shell function `name` in `script`: from its `name() {` line to the `}` that
/// closes it.
fn function_text(script: &str, name: &str) -> String {
    let mut found = Vec::new();
    let mut inside = false;
    for line in script.lines() {
        if !inside && line.starts_with(&format!("{name}() {{")) {
            inside = true;
        }
        if inside {
            found.push(line);
            if line == "}" {
                break;
            }
        }
    }
    assert!(!found.is_empty(), "{name} is not a function of the script");
    found.join("\n")
}

/// The lines of `script` from the one that holds `from` to the next that ends with `until`.
fn lines_between(script: &str, from: &str, until: &str) -> String {
    let mut found = Vec::new();
    let mut inside = false;
    for line in script.lines() {
        if !inside && line.contains(from) {
            inside = true;
        }
        if inside {
            found.push(line);
            if line.ends_with(until) {
                break;
            }
        }
    }
    assert!(!found.is_empty(), "{from} is not in the script");
    found.join("\n")
}

fn push_script_text() -> String {
    fs::read_to_string(repository().join("scripts/e2e-push-device.sh")).expect("the script")
}

/// A piece of the push script run on its own: a driver that holds the script's own text for the
/// functions it names, with stand-ins for what they call, over a harness folder of the case's own.
struct Site {
    directory: TempDir,
    harness: PathBuf,
    rig: PathBuf,
    child: Option<std::process::Child>,
}

impl Site {
    /// `parts` is the shell text of the script that the piece needs, `call` what the driver runs.
    fn new(parts: &[String], call: &str) -> Site {
        let directory = TempDir::new().expect("a directory");
        let root = directory.path();
        let harness = root.join("harness");
        let rig = root.join("rig");
        let tools = rig.join("tools");
        fs::create_dir_all(harness.join("raw")).expect("a directory");
        fs::create_dir_all(&tools).expect("a directory");
        place(&tools, "mv", HOLDING_MV);
        place(&tools, "sleep", HOLDING_SLEEP);
        place(
            &tools,
            "adb",
            "#!/bin/bash\ncase \"$*\" in *pidof*) cat \"$RIG/pidof\" 2>/dev/null ;; esac\nexit 0\n",
        );
        place(&tools, "xcrun", "#!/bin/bash\nexit 0\n");
        let driver = format!(
            "#!/bin/bash\nset -u\nharness=\"$1\"\nraw=\"$harness/raw\"\nPATH=\"$RIG/tools:/usr/bin:/bin\"\n\
             say() {{ :; }}\napp_id=to.kala.reach\ntoken=t\nadb=\"$RIG/tools/adb\"\nserial=emulator-1\nudid=u\n\
             android_launch() {{ :; }}\nios_launch() {{ :; }}\n{}\n{call}\n",
            parts.join("\n")
        );
        fs::write(rig.join("driver.sh"), driver).expect("the driver");
        Site {
            directory,
            harness,
            rig,
            child: None,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.harness.join(name)
    }

    fn put(&self, name: &str, text: &str) {
        fs::write(self.file(name), text).expect("a file");
    }

    fn start(&mut self) {
        let out = fs::File::create(self.directory.path().join("driver.out")).expect("a file");
        let child = Command::new("/bin/bash")
            .arg(self.rig.join("driver.sh"))
            .arg(&self.harness)
            .current_dir(self.directory.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("RIG", &self.rig)
            .stdin(Stdio::null())
            .stdout(out.try_clone().expect("a handle"))
            .stderr(out)
            .spawn()
            .expect("the driver starts");
        self.child = Some(child);
    }

    /// Whether the move onto `name` has been reached and is held. A name that exists first was not
    /// moved onto: it was written where it stands.
    fn held(&self, name: &str) -> bool {
        let marker = self.rig.join(format!("held-{name}"));
        wait_until(|| marker.exists() || self.file(name).exists()) && marker.exists()
    }

    fn release(&self, name: &str) {
        fs::write(self.rig.join(format!("go-{name}")), "").expect("a go");
    }

    /// Says the run is over and waits for the driver to end.
    fn end(&mut self) -> bool {
        self.put("finish", "");
        let mut child = self.child.take().expect("started");
        let ended = wait_until(|| child.try_wait().expect("its state").is_some());
        if !ended {
            let _ = child.kill();
            let _ = child.wait();
        }
        ended
    }
}

/// A file the phone leaves in the run's raw folder: its name and its text, or none.
type PhoneAnswer = Option<(&'static str, &'static str)>;

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn the_androids_done_files_are_whole_at_the_first_moment_their_name_exists() {
    let script = push_script_text();
    let parts = [function_text(&script, "steps_android")];
    // The step that asks for it, what the phone left, what the application's process is, the file
    // the script writes and its text.
    let sites: [(&str, PhoneAnswer, &str, &str, &str); 6] = [
        ("step-reissue.json", None, "", "done-reissue", "ended\n"),
        (
            "step-reissue.json",
            None,
            "4242\n",
            "done-reissue",
            "running 4242\n",
        ),
        (
            "step-newtoken.json",
            Some(("phone-newtoken.txt", "ok=1\nok=1\n")),
            "",
            "done-newtoken",
            "2\n",
        ),
        (
            "step-newtoken.json",
            Some(("phone-newtoken.txt", "ok=0\n")),
            "",
            "done-newtoken",
            "0\n",
        ),
        (
            "step-previews-off.json",
            Some(("phone-previews-off.txt", "ok=1\n")),
            "",
            "done-previews-off",
            "1\n",
        ),
        (
            "step-previews-on.json",
            Some(("phone-previews-on.txt", "ok=0\n")),
            "",
            "done-previews-on",
            "0\n",
        ),
    ];
    for (step, phone, pid, done, text) in sites {
        let mut site = Site::new(&parts, "steps_android \"$adb\" \"$serial\"");
        fs::write(site.rig.join("pidof"), pid).expect("a process list");
        if let Some((name, text)) = phone {
            fs::write(site.harness.join("raw").join(name), text).expect("the phone's answer");
        }
        site.put(step, "{}");
        site.start();
        assert!(
            site.held(done),
            "{done} is not written to a temporary file and moved onto its name"
        );
        assert!(
            !site.file(done).exists(),
            "{done} exists before its text is whole"
        );
        assert_eq!(
            read(&site.file(&format!("{done}.tmp"))),
            text,
            "the temporary file of {done} does not hold its whole text"
        );
        site.release(done);
        assert!(
            wait_until(|| site.file(done).exists()),
            "{done} never appeared after the move"
        );
        assert_eq!(
            read(&site.file(done)),
            text,
            "{done} does not hold its whole text at its first sight"
        );
        assert!(site.end(), "the steps of the phone did not end");
    }
}

#[test]
fn the_simulators_done_files_are_whole_at_the_first_moment_their_name_exists() {
    let script = push_script_text();
    let parts = [function_text(&script, "steps_ios")];
    let sites: [(&str, PhoneAnswer, &str, &str); 5] = [
        ("step-reissue.json", None, "done-reissue", "ended\n"),
        (
            "step-newtoken.json",
            Some(("phone-newtoken.txt", "ok=1\nok=1\nok=1\n")),
            "done-newtoken",
            "3\n",
        ),
        // A count of nothing still publishes its file: the move does not wait on the count's status.
        (
            "step-newtoken.json",
            Some(("phone-newtoken.txt", "ok=0\n")),
            "done-newtoken",
            "0\n",
        ),
        (
            "step-previews-off.json",
            Some(("phone-previews-off.txt", "ok=0\n")),
            "done-previews-off",
            "0\n",
        ),
        (
            "step-previews-on.json",
            Some(("phone-previews-on.txt", "ok=1\n")),
            "done-previews-on",
            "1\n",
        ),
    ];
    for (step, phone, done, text) in sites {
        let mut site = Site::new(&parts, "steps_ios \"$udid\"");
        if let Some((name, text)) = phone {
            fs::write(site.harness.join("raw").join(name), text).expect("the phone's answer");
        }
        site.put(step, "{}");
        site.start();
        assert!(
            site.held(done),
            "{done} is not written to a temporary file and moved onto its name"
        );
        assert!(
            !site.file(done).exists(),
            "{done} exists before its text is whole"
        );
        assert_eq!(
            read(&site.file(&format!("{done}.tmp"))),
            text,
            "the temporary file of {done} does not hold its whole text"
        );
        site.release(done);
        assert!(
            wait_until(|| site.file(done).exists()),
            "{done} never appeared after the move"
        );
        assert_eq!(
            read(&site.file(done)),
            text,
            "{done} does not hold its whole text at its first sight"
        );
        assert!(site.end(), "the steps of the simulator did not end");
    }
}

#[test]
fn an_act_the_script_asks_of_the_test_is_whole_at_the_first_moment_its_name_exists() {
    let script = push_script_text();
    let parts = [function_text(&script, "act_ios")];
    let mut site = Site::new(&parts, "act_ios choose");
    site.start();
    assert!(
        site.held("act-1"),
        "act-1 is not written to a temporary file and moved onto its name"
    );
    assert!(
        !site.file("act-1").exists(),
        "act-1 exists before its text is whole"
    );
    assert_eq!(
        read(&site.file("act-1.tmp")),
        "choose\n",
        "the temporary file of act-1 does not hold the verb"
    );
    site.release("act-1");
    assert!(
        wait_until(|| site.file("act-1").exists()),
        "act-1 never appeared after the move"
    );
    assert_eq!(
        read(&site.file("act-1")),
        "choose\n",
        "act-1 does not hold the verb at its first sight"
    );
    site.put("acted-1", "chose\n");
    assert!(site.end(), "the act did not end");
}

#[test]
fn the_place_the_test_is_asked_for_is_always_a_whole_old_value_or_a_whole_new_one() {
    let script = push_script_text();
    let parts = [function_text(&script, "want_ios")];
    let mut site = Site::new(&parts, "want_ios foreground\nwant_ios background");
    site.start();
    assert!(
        site.held("want"),
        "want is not written to a temporary file and moved onto its name"
    );
    assert!(
        !site.file("want").exists(),
        "want exists before its text is whole"
    );
    assert_eq!(
        read(&site.file("want.tmp")),
        "foreground\n",
        "the temporary file of want does not hold the place"
    );
    site.release("want");
    assert!(
        wait_until(|| site.file("want").exists()),
        "want never appeared after the move"
    );
    assert_eq!(read(&site.file("want")), "foreground\n");
    // The next place is written beside the old one and moved onto it: the old one is whole until then.
    // The test's answer is given again and again, since the script takes `is` away once after it moved
    // `want` and waits for it to be there again.
    fs::remove_file(site.rig.join("held-want")).expect("the first hold");
    fs::remove_file(site.rig.join("go-want")).expect("the first go");
    let held = site.rig.join("held-want");
    assert!(
        wait_until(|| {
            site.put("is", "foreground");
            held.exists()
        }),
        "the second place is not written to a temporary file and moved onto want"
    );
    assert_eq!(
        read(&site.file("want")),
        "foreground\n",
        "the old place is not whole while the new one is written"
    );
    assert_eq!(
        read(&site.file("want.tmp")),
        "background\n",
        "the temporary file of want does not hold the new place"
    );
    site.release("want");
    assert!(
        wait_until(|| read(&site.file("want")) == "background\n"),
        "want does not hold the new place after the move"
    );
    let mut child = site.child.take().expect("started");
    assert!(
        wait_until(|| {
            site.put("is", "background");
            child.try_wait().expect("its state").is_some()
        }),
        "the places did not end"
    );
}

#[test]
fn the_driving_tests_status_is_whole_at_the_first_moment_its_name_exists() {
    let script = push_script_text();
    let snippet = lines_between(&script, "( TEST_RUNNER_KR_PUSH_DIR=", ") &");
    for status in ["0", "3"] {
        let call = format!(
            "plan=p\nout=\"$RIG/xcodebuild.out\"\nresult_bundle=\"$RIG/bundle\"\nxcodebuild() {{ return {status}; }}\n{snippet}\nwait"
        );
        let mut site = Site::new(&[], &call);
        site.start();
        assert!(
            site.held("test-status"),
            "test-status is not written to a temporary file and moved onto its name"
        );
        assert!(
            !site.file("test-status").exists(),
            "test-status exists before its text is whole"
        );
        assert_eq!(
            read(&site.file("test-status.tmp")),
            format!("{status}\n"),
            "the temporary file of test-status does not hold the status"
        );
        site.release("test-status");
        assert!(
            wait_until(|| site.file("test-status").exists()),
            "test-status never appeared after the move"
        );
        assert_eq!(
            read(&site.file("test-status")),
            format!("{status}\n"),
            "test-status does not hold the status at its first sight"
        );
        assert!(site.end(), "the driving test's subshell did not end");
    }
}

/// How many passes of its wait loop a script's `sleep` has reported (`HOLDING_SLEEP`).
fn passes(site: &Site) -> usize {
    read(&site.rig.join("sleeps")).lines().count()
}

#[test]
fn the_order_of_the_taps_is_read_only_as_far_as_the_file_holds_whole_lines() {
    let script = push_script_text();
    let parts = [function_text(&script, "tapped_ios")];
    let mut site = Site::new(&parts, "tapped_ios 2");
    fs::write(site.rig.join("hold-sleep"), "").expect("a flag");
    // The file is not there yet: a pass of the loop reads nothing and says nothing.
    site.start();
    let mut child = site.child.take().expect("started");
    assert!(
        wait_until(|| passes(&site) >= 1 || child.try_wait().expect("its state").is_some())
            && passes(&site) >= 1,
        "the loop never came round"
    );
    assert_eq!(
        read(&site.directory.path().join("driver.out")),
        "",
        "the reader says something while the file is not there"
    );
    // Line 2 has no newline yet, and the banner it names has been tapped.
    site.put("tap-order", "1\n2");
    site.put("tapped-2", "second\n");
    fs::write(site.rig.join("go-sleep"), "").expect("a go");
    assert!(
        wait_until(|| passes(&site) >= 2 || child.try_wait().expect("its state").is_some())
            && passes(&site) >= 2,
        "the last line of the file, which has no newline, was read as a whole line"
    );
    site.put("tap-order", "1\n2\n");
    fs::write(site.rig.join("go-sleep"), "").expect("a go");
    assert!(
        wait_until(|| child.try_wait().expect("its state").is_some()),
        "the line was not read once its newline was there"
    );
    assert_eq!(
        read(&site.directory.path().join("driver.out")),
        "second\n",
        "the second banner's result is what was read"
    );
}

/// The lines of the Swift function `name` in `source`: its own line, and, when that does not end the
/// function, the lines down to the one that closes it.
fn swift_function(source: &str, name: &str) -> String {
    let mut found = Vec::new();
    let mut inside = false;
    for line in source.lines() {
        if !inside
            && line
                .trim_start()
                .starts_with(&format!("private func {name}("))
        {
            inside = true;
            found.push(line);
            if line.trim_end().ends_with('}') {
                break;
            }
            continue;
        }
        if inside {
            found.push(line);
            if line == "    }" {
                break;
            }
        }
    }
    assert!(!found.is_empty(), "{name} is not a function of the test");
    found.join("\n")
}

#[test]
fn the_simulator_test_writes_each_file_the_script_reads_whole() {
    let source = fs::read_to_string(
        repository().join("apps/companion/native/ios/UITests/PushDeviceTests.swift"),
    )
    .expect("the test's source");
    let put = swift_function(&source, "put");
    assert!(
        put.contains("options: .atomic"),
        "the one writer of the script's files writes no file beside its name and moves it:\n{put}"
    );
    for name in ["touch", "write"] {
        let function = swift_function(&source, name);
        assert!(
            function.contains("put("),
            "{name} writes a file the script reads, and does not go through the atomic writer:\n{function}"
        );
    }
    let rest = source.replace(&put, "");
    for line in rest.lines() {
        assert!(
            !line.contains("createFile") && !(line.contains("write(to") && line.contains("path(")),
            "a file the script reads is written in place, where the script can read it half written: {line}"
        );
    }
}

// ---- The push run's folder at its end ------------------------------------------------------------

/// `node`: the gateway's launcher, in the form the script runs it. `start` names its origin and holds
/// until its state folder holds `stopped` (or the script that started it is gone, or `BOUND` has
/// passed), then prints its last line and goes; `stop` makes that file, and fails with the case's
/// flag `stop-fails`.
const GATEWAY: &str = r#"#!/bin/bash
shift
step=$1
shift
state=""
while [ $# -gt 0 ]; do
  case "$1" in --state) state=$2; shift ;; esac
  shift
done
case "$step" in
  start)
    mkdir -p "$state"
    echo '{"step":"start","name":"push","origin":"http://127.0.0.1:1","migrated":0,"holder":true}'
    n=0
    while [ ! -e "$state/stopped" ] && kill -0 "$PPID" 2>/dev/null && [ "$n" -lt 1200 ]; do /bin/sleep 0.1; n=$((n + 1)); done
    echo '{"step":"start","ended":true,"clean":true,"reason":"stop","strays":[],"left":[]}'
    exit 0
    ;;
  stop)
    [ ! -d "$state" ] || : >"$state/stopped"
    if [ -f "$RIG/stop-fails" ]; then
      echo '{"step":"stop","running":[{"name":"push","group":4242,"why":"members-remain"}]}'
      exit 1
    fi
    echo '{"step":"stop","stopped":["push"]}'
    ;;
esac
exit 0
"#;

/// The push script's closing functions over a run folder of the case's own. What they call but the
/// case is not about (the scan, the judge's lines, the device) is a stand-in that says it went well,
/// and the case's `stand_ins` change that for one of them.
const CLOSING: &str = r#"#!/bin/bash
set -u
harness="$1"
PATH="$RIG/tools:/usr/bin:/bin"
raw="$harness/raw"
web="$RIG/web"
artefacts="$RIG/artefacts"
gateway_state="$harness/gateway"
gateway_port=1
fcm_port=2
gateway_origin=http://127.0.0.1:1
gateway_launched=""
processes_ended=""
processes_gone=1
simulator_ok=1
stop_ok=""
scan_ok=""
pump_pid=""
steps_pid=""
harness_pid=""
log_pid=""
xcode_pid=""
emulator_pid=""
simulator_made=""
xcconfig="$RIG/Local.xcconfig"
xcconfig_saved=""
xcconfig_made=""
plist="$RIG/Info.plist"
plist_saved=""
. "$REPO/scripts/lib/launcher-holder.sh"
say() { printf '%s\n' "$*"; }
scan_run() { scan_ok=1; }
show_judged() { :; }
end_device() { return 0; }
@FUNCTIONS@
@STAND_INS@
harness_identity="$(launcher_identity "$harness")"
trap finish EXIT
@BODY@
"#;

/// What the script's closing functions did to a run folder, and what they said.
struct Closing {
    directory: TempDir,
    status: Option<i32>,
    output: String,
}

impl Closing {
    fn harness(&self) -> PathBuf {
        self.directory.path().join("harness")
    }

    fn moved(&self) -> PathBuf {
        self.directory.path().join("harness.moved")
    }

    /// A folder beside the run's, which nothing of the run may touch.
    fn other(&self) -> PathBuf {
        self.directory.path().join("other/keep.txt")
    }
}

/// Runs `body` as the push script's main shell with the closing functions of the script (`finish` at
/// its exit) over a run folder of the case's own; `flags` are set in the rig and `stand_ins` come
/// after the script's functions.
fn closing(flags: &[&str], stand_ins: &str, body: &str) -> Closing {
    let directory = TempDir::new().expect("a directory");
    let root = directory.path();
    let rig = root.join("rig");
    let harness = root.join("harness");
    fs::create_dir_all(harness.join("raw")).expect("a directory");
    fs::create_dir_all(root.join("other")).expect("a directory");
    fs::write(root.join("other/keep.txt"), "keep").expect("a file");
    place(&rig.join("tools"), "node", GATEWAY);
    for flag in flags {
        fs::write(rig.join(flag), "").expect("a flag");
    }
    let script = push_script_text();
    let functions = ["stop_reasons", "start_gateway", "end_processes", "finish"]
        .map(|name| function_text(&script, name))
        .join("\n");
    fs::write(
        rig.join("driver.sh"),
        CLOSING
            .replace("@FUNCTIONS@", &functions)
            .replace("@STAND_INS@", stand_ins)
            .replace("@BODY@", body),
    )
    .expect("the driver");
    let mut command = Command::new("/bin/bash");
    command
        .arg(rig.join("driver.sh"))
        .arg(&harness)
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("RIG", &rig)
        .env("REPO", repository());
    let (status, output) = to_its_end(command, root);
    Closing {
        directory,
        status,
        output,
    }
}

const STARTS_THEN: &str = "start_gateway || exit 3\n";

#[test]
fn a_run_that_passed_removes_its_own_folder_after_its_launcher_ended_and_nothing_else() {
    let run = closing(&[], "", &format!("{STARTS_THEN}exit 0"));
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert!(
        !run.harness().exists(),
        "the folder of a run that passed stays: {}",
        run.output
    );
    assert_eq!(
        fs::read_to_string(run.other()).expect("the folder beside it"),
        "keep"
    );
}

#[test]
fn a_run_that_failed_keeps_its_folder_and_says_where_it_is_and_why() {
    let run = closing(&[], "", &format!("{STARTS_THEN}exit 3"));
    assert_eq!(run.status, Some(3), "{}", run.output);
    assert!(
        run.harness().join("raw").is_dir(),
        "the folder of a run that failed is removed: {}",
        run.output
    );
    assert!(
        run.output.contains(&run.harness().display().to_string())
            && run.output.contains("exit status: 3"),
        "{}",
        run.output
    );
}

#[test]
fn a_launcher_whose_end_was_never_waited_for_keeps_the_folder_of_a_run_that_passed() {
    // The end phase is bypassed: the launcher is stopped and ends by itself, and nothing looks for it.
    // Everything else the removal asks for holds, so only the launcher is what keeps the folder.
    let run = closing(
        &[],
        r#"end_processes() { processes_ended=1; stop_ok=1; : >"$gateway_state/stopped"; }"#,
        &format!("{STARTS_THEN}exit 0"),
    );
    assert_eq!(run.status, Some(2), "{}", run.output);
    assert!(
        run.harness().join("raw").is_dir(),
        "the folder stays: {}",
        run.output
    );
    assert!(
        run.output.contains("exit status: 0") && run.output.contains("launcher ended: no"),
        "{}",
        run.output
    );
}

#[test]
fn a_run_folder_that_another_folder_replaced_is_kept_and_named_and_not_removed() {
    let run = closing(
        &[],
        r#"end_device() { mv "$harness" "$harness.moved"; mkdir "$harness"; return 0; }"#,
        &format!("emulator_pid=1\n{STARTS_THEN}exit 0"),
    );
    assert_eq!(run.status, Some(2), "{}", run.output);
    assert!(
        run.output.contains("is not the folder this run made"),
        "{}",
        run.output
    );
    assert!(
        run.moved().join("raw").is_dir() && run.harness().is_dir(),
        "the folder the run made, and the one that took its place, both stay: {}",
        run.output
    );
}

#[test]
fn a_run_that_passed_keeps_its_folder_while_any_other_condition_of_its_removal_fails() {
    let cases: [(&str, &[&str], &str, &str); 5] = [
        (
            "a process of the run did not end",
            &[],
            "",
            "processes_gone=\"\"\n",
        ),
        ("the gateway's stop failed", &["stop-fails"], "", ""),
        ("the scan did not pass", &[], "scan_run() { :; }", ""),
        (
            "the device did not end",
            &[],
            "end_device() { return 1; }",
            "emulator_pid=1\n",
        ),
        (
            "the simulator was not deleted",
            &[],
            "xcrun() { return 1; }",
            "simulator_made=u\n",
        ),
    ];
    for (why, flags, stand_ins, before) in cases {
        let run = closing(flags, stand_ins, &format!("{before}{STARTS_THEN}exit 0"));
        assert_eq!(run.status, Some(2), "{why}: {}", run.output);
        assert!(
            run.harness().join("raw").is_dir(),
            "{why}: the folder is removed: {}",
            run.output
        );
    }
}
