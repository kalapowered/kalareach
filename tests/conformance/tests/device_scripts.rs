//! The device scripts start KalaReach's own Android virtual device and no other.
//!
//! Every other virtual device on a machine belongs to other work, so a script that takes the first
//! one listed, or defaults to a name that is someone else's, starts, fills and wipes what is not
//! KalaReach's. Each case runs a script as it is committed, from a copy of the tree, with the
//! Android tools replaced by programs that record their arguments and start nothing: the SDK's
//! `adb` and `emulator`, and the build tools, Gradle wrapper, browser and image reader a script
//! calls before it reaches the device. Every script is run to the point where it starts the
//! emulator, so the arguments the emulator was given are what the cases read.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

const KALAREACH: &str = "KalaReach_API_36_Play";
const OTHERS: [&str; 3] = ["Nines_API_36_Play", "Emberdeck_API_37", "Nines20_Tablet"];

/// A script that starts an emulator, and what it takes to get that far.
struct Script {
    path: &'static str,
    args: &'static [&'static str],
    /// Whether the script waits for the device to report that it has booted.
    waits_for_boot: bool,
    /// What the script is told in its environment to get as far as the device.
    env: &'static [(&'static str, &'static str)],
}

const SCRIPTS: [Script; 13] = [
    Script {
        path: "scripts/e2e-mobile.sh",
        args: &["android"],
        waits_for_boot: true,
        env: &[],
    },
    Script {
        path: "scripts/e2e-voice-device.sh",
        args: &["android"],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        path: "scripts/e2e-voice-call-bridge.sh",
        args: &["android"],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        path: "scripts/e2e-voice-call-device.sh",
        args: &["android"],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        path: "apps/companion/e2e/android-stores.sh",
        args: &["application.apk"],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        path: "apps/companion/e2e/standing-emulator.sh",
        args: &[],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        path: "apps/companion/e2e/system-text-size-android.sh",
        args: &["application.apk"],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        path: "scripts/e2e-pairing-device.sh",
        args: &["android"],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        // The package it installs is named, so the script goes no further than the device for it.
        path: "scripts/e2e-pairing-issuer-device.sh",
        args: &["android"],
        waits_for_boot: false,
        env: &[
            ("KR_ISSUER_ANDROID_APK", "application.apk"),
            ("KR_ISSUER_BIND", "0.0.0.0:47311"),
        ],
    },
    Script {
        // The package it installs is named, so the script goes no further than the device for it.
        path: "scripts/e2e-android-release.sh",
        args: &[],
        waits_for_boot: false,
        env: &[("KR_RELEASE_APK", "application.apk")],
    },
    Script {
        // The web checkout the gateway runs from and the package to install are named, so the
        // script goes no further than the device for them.
        path: "scripts/e2e-push-device.sh",
        args: &["android"],
        waits_for_boot: false,
        env: &[
            ("KR_WEB_TREE", "web"),
            ("KR_PUSH_ANDROID_APK", "application.apk"),
        ],
    },
    Script {
        path: "scripts/e2e-push-android-receiver.sh",
        args: &[],
        waits_for_boot: false,
        env: &[],
    },
    Script {
        // The bundle and its record are named, so the script goes no further than the device for
        // them: it makes the package the device installs, and starts the emulator.
        path: "scripts/store-android.sh",
        args: &["--device", "store-output"],
        waits_for_boot: false,
        env: &[],
    },
];

/// What a run of a script said and asked of the tools.
struct Run {
    output: String,
    status: Option<i32>,
    /// Every call to a stand-in, in order, one line each: the program, then its arguments.
    calls: Vec<String>,
    /// The case's directory, which a case reads for what the script left in it.
    directory: TempDir,
}

/// What a push run's output folder holds that is a link to another folder of the case.
#[derive(Clone, Copy, Debug)]
enum LinkedOutput {
    /// The run's output folder is the link.
    Folder,
    /// The run's own log, in a folder that is not a link, is the link.
    Log,
}

/// What a machine has beyond the virtual devices its emulator lists and the one that is running.
#[derive(Default)]
struct Setup<'a> {
    /// The virtual device that answers on whatever serial the script gives its emulator once that
    /// emulator, which stays up until the script that started it has gone or has asked it to stop,
    /// has booted. The device is not listed before the script starts its own.
    boots_as: Option<&'a str>,
    /// Output folders of an earlier run that anyone could read, holding a file anyone could read.
    readable_outputs: bool,
    /// The device refuses every installation, so that a script that goes on to install ends there.
    installs_fail: bool,
    /// The emulator's program runs its first line only after a moment, as it does on a loaded
    /// machine, so that what a script does before the emulator has run is what a case sees.
    emulator_starts_late: bool,
    /// None of the screenshot variables is set, as when a person runs a script by hand.
    default_shots: bool,
    /// How the push script's gateway driver answers its `start` and `stop` steps: the shell that
    /// runs for each, with the state folder it was given in `$state`.
    driver: Option<(&'a str, &'a str)>,
    /// The application is still on the device after it is asked to go.
    package_stays: bool,
    /// The emulator does not end when it is asked to stop.
    emulator_stays: bool,
    /// The device's package manager starts a list of packages and ends in error.
    package_query_fails: bool,
    /// The device's package manager answers a list of packages with nothing at all.
    package_query_empty: bool,
    /// The debug bridge does not list devices.
    devices_fail: bool,
    /// The emulator's process ends once its device has answered the script's check that it is
    /// KalaReach's, and the serial stays listed, as it would if another emulator took it.
    emulator_ends_after_check: bool,
    /// The emulator's process ends while the script removes the application it may have left, the
    /// first call to the device after the check that the device is KalaReach's, and the serial stays
    /// listed.
    emulator_ends_at_uninstall: bool,
    /// The emulator's process ends while the script removes the forwards of its ports, which is the
    /// first thing the script's own end asks of the device, and the serial stays listed.
    emulator_ends_in_cleanup: bool,
    /// The emulator's process does not end when its script does, as one that lost its parent does
    /// not: it ends, and stops listing, only when it is signalled.
    emulator_outlives_parent: bool,
    /// The emulator's process ignores the signal that asks it to end, and ends with its script.
    emulator_ignores_term: bool,
    /// The host the script starts ignores the signal that asks it to end, and ends with its script.
    host_ignores_term: bool,
    /// The push run's output folder, or its log, is a link to a folder that holds a file of the case's
    /// own, `elsewhere/victim.txt`.
    linked_output: Option<LinkedOutput>,
}

impl Run {
    /// The virtual devices the emulator was asked to start.
    fn started(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter_map(|call| {
                let words: Vec<&str> = call.split_whitespace().collect();
                if words.first() != Some(&"emulator") {
                    return None;
                }
                // The emulator takes a device as `-avd <name>` or as `@<name>`.
                if let Some(at) = words.iter().position(|word| *word == "-avd") {
                    return words.get(at + 1).map(|name| (*name).to_string());
                }
                words
                    .iter()
                    .find_map(|word| word.strip_prefix('@'))
                    .map(str::to_string)
            })
            .collect()
    }

    fn called(&self, program_and_start_of_arguments: &str) -> bool {
        self.calls
            .iter()
            .any(|call| call.starts_with(program_and_start_of_arguments))
    }

    fn calling_contains(&self, program: &str, word: &str) -> bool {
        self.calls.iter().any(|call| {
            let mut words = call.split_whitespace();
            words.next() == Some(program) && words.any(|found| found == word)
        })
    }
}

/// A program that appends its own name and arguments to the record, then runs `body`.
///
/// It is placed by a process that starts nothing else, so that no thread of this test binary
/// holds it open for writing when another starts it.
fn stand_in(directory: &Path, name: &str, record: &Path, body: &str) {
    stand_in_after(directory, name, record, "", body);
}

/// [`stand_in`], whose program runs `first` before it appends to the record.
fn stand_in_after(directory: &Path, name: &str, record: &Path, first: &str, body: &str) {
    let path = directory.join(name);
    fs::create_dir_all(directory).expect("a directory");
    let text = directory.join(format!("{name}.text"));
    fs::write(
        &text,
        format!(
            "#!/bin/sh\n{first}echo \"{name} $*\" >>\"{}\"\n{body}\n",
            record.display()
        ),
    )
    .expect("a stand-in");
    kr_ipc::testing::place_program(&text, &path);
}

fn copy_into(root: &Path, relative: &str) {
    let target = root.join(relative);
    fs::create_dir_all(target.parent().expect("a parent")).expect("a directory");
    fs::copy(repository().join(relative), target).expect("the script copies");
}

/// Copies every file directly under `relative`, the libraries the scripts source.
fn copy_directory_into(root: &Path, relative: &str) {
    for entry in fs::read_dir(repository().join(relative)).expect("the libraries") {
        let entry = entry.expect("an entry");
        if entry.path().is_file() {
            copy_into(
                root,
                &format!("{relative}/{}", entry.file_name().to_string_lossy()),
            );
        }
    }
}

/// How long a script's background jobs are given to end once the script has: the emulator's
/// stand-in records its call and ends, and the page server's stand-in ends with the script, so
/// this is only what a loaded machine adds to the moments they need.
const JOBS_END_WITHIN: Duration = Duration::from_secs(60);

/// How long a script is given to end. A script runs to the point where it starts the emulator, and
/// the longest takes seconds; one that waits for a device that is not there waits for good.
const SCRIPT_ENDS_WITHIN: Duration = Duration::from_secs(300);

/// Whether `child`, which has been told to end, is collected within `within`. A child that does not
/// go in that time (one stuck in the kernel) is reported and not waited for.
fn collected_within(child: &mut std::process::Child, within: Duration) -> bool {
    let gone = Instant::now() + within;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < gone => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) | Err(_) => return false,
        }
    }
}

/// Runs `command` to its end within `bound`, ending it when it has not ended, and gives what it
/// printed. A command that outlasts the bound, or that leaves something running which holds its
/// output, fails the case with the command named, where a wait for it would hold the suite.
fn to_its_end(command: Command, bound: Duration) -> std::process::Output {
    to_its_end_with_streams(command, bound, None)
}

/// [`to_its_end`], giving what the command printed `streams_within` to reach its end where it
/// ended, where it is otherwise given what is left of `bound` and at least a second.
fn to_its_end_with_streams(
    mut command: Command,
    bound: Duration,
    streams_within: Option<Duration>,
) -> std::process::Output {
    use std::process::Stdio;

    fn read_aside(
        mut stream: impl std::io::Read + Send + 'static,
    ) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stream.read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
        receiver
    }

    let what = format!("{command:?}");
    let begun = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("{what} could not be started: {error}"));
    let stdout = read_aside(child.stdout.take().expect("its standard output"));
    let stderr = read_aside(child.stderr.take().expect("its standard error"));
    let status = loop {
        match child.try_wait().expect("its state") {
            Some(status) => break status,
            None if begun.elapsed() < bound => std::thread::sleep(Duration::from_millis(5)),
            None => {
                let _ = child.kill();
                // A killed process is collected within a time of its own, and a process that does
                // not go (one stuck in the kernel) is said to still be there.
                let ended = collected_within(&mut child, Duration::from_secs(10));
                panic!(
                    "{what} did not end within {bound:?}{}",
                    if ended {
                        ""
                    } else {
                        ", and was still there 10 s after it was killed"
                    }
                );
            }
        }
    };
    let rest = streams_within.unwrap_or_else(|| {
        bound
            .saturating_sub(begun.elapsed())
            .max(Duration::from_secs(1))
    });
    let collect = |stream: &std::sync::mpsc::Receiver<Vec<u8>>| {
        stream.recv_timeout(rest).unwrap_or_else(|_| {
            panic!("{what} ended and something it started still holds its output after {rest:?}")
        })
    };
    let out = collect(&stdout);
    let err = collect(&stderr);
    std::process::Output {
        status,
        stdout: out,
        stderr: err,
    }
}

/// `path` as an extended regular expression that matches it as it is written and ends at the end
/// of a name: the next character is not one a name is made of, or the line ends.
fn as_a_directory_pattern(path: &Path) -> String {
    let mut pattern = String::new();
    for character in path.to_string_lossy().chars() {
        if r"\.[]{}()*+?|^$".contains(character) {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push_str("([^A-Za-z0-9._-]|$)");
    pattern
}

/// Returns once no process has `root`, the directory the case made, in its command line: the script
/// and every job it started from there (each runs a program of the case's own) are over, and the
/// record holds every call they made.
///
/// A job the script put in the background is not waited for by the script or by the case's read of
/// its output, and a script that fails soon after starting the emulator can end first. A process
/// that is being replaced by another program can show no command line for a moment, so the
/// directory has to be found by no look twice, a moment apart, before the jobs count as over.
fn until_nothing_of_the_case_runs(root: &Path) {
    until_nothing_runs_in(Path::new("pgrep"), root, JOBS_END_WITHIN);
}

/// [`until_nothing_of_the_case_runs`], asking the processes' command lines of `pgrep`, a program
/// that is given `ends_within` for the whole wait and for each look.
fn until_nothing_runs_in(pgrep: &Path, root: &Path, ends_within: Duration) {
    let pattern = as_a_directory_pattern(root);
    let begun = Instant::now();
    let mut unseen = 0;
    while unseen < 2 {
        let mut look = Command::new(pgrep);
        look.arg("-f").arg("--").arg(&pattern);
        let left = ends_within.saturating_sub(begun.elapsed());
        // A look that blocks, on a process whose command line cannot be read, is bounded by what
        // is left of the wait.
        let found = to_its_end(look, left.max(Duration::from_secs(1))).status;
        // 0 when some process matches, 1 when none does; anything else is pgrep's own failure.
        match found.code() {
            Some(1) => unseen += 1,
            Some(0) => {
                unseen = 0;
                assert!(
                    begun.elapsed() < ends_within,
                    "something the script started in {} was still running {ends_within:?} after \
                     it ended",
                    root.display()
                );
            }
            other => panic!("pgrep ended with {other:?} for {pattern}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `script` from a copy of the tree on a machine whose emulator lists `listed`, with the
/// virtual device `running` (an emulator serial and the name of its device) already up, if any.
fn run(
    script: &Script,
    listed: &[&str],
    running: Option<(&str, &str)>,
    extra: &[(&str, &str)],
) -> Run {
    run_with(script, listed, running, extra, &Setup::default())
}

/// [`run`] on a machine that is also as `setup` says.
fn run_with(
    script: &Script,
    listed: &[&str],
    running: Option<(&str, &str)>,
    extra: &[(&str, &str)],
    setup: &Setup,
) -> Run {
    let directory = TempDir::new().expect("a directory");
    let root = directory.path();
    let tree = root.join("tree");
    let tools = root.join("tools");
    let sdk = root.join("sdk");
    let record = root.join("calls.log");
    fs::write(&record, "").expect("a record");

    copy_into(&tree, script.path);
    copy_directory_into(&tree, "scripts/lib");
    // What the scripts that serve or open the harness, and the one that installs an application,
    // look for in the tree before they reach the device.
    let companion = tree.join("apps/companion");
    fs::create_dir_all(companion.join("dist-harness")).expect("a directory");
    fs::write(companion.join("dist-harness/harness.html"), "").expect("a page");
    let package = companion.join(
        "src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk",
    );
    fs::create_dir_all(package.parent().expect("a parent")).expect("a directory");
    fs::write(package, "").expect("a package");
    fs::write(tree.join("application.apk"), "").expect("a package");
    // What the receiver's script builds with and installs from, and the built web checkout the push
    // script starts its gateway from (it refuses a tree that lacks the driver or the built site
    // before it starts anything or builds, which is why the stand-in has both).
    let android = companion.join("src-tauri/gen/android");
    let outputs = android.join("app/build/outputs/apk");
    for package in [
        "arm64/debug/app-arm64-debug.apk",
        "androidTest/arm64/debug/app-arm64-debug-androidTest.apk",
    ] {
        let package = outputs.join(package);
        fs::create_dir_all(package.parent().expect("a parent")).expect("a directory");
        fs::write(package, "").expect("a package");
    }
    let driver = tree.join("web/infra/scripts/testing/local-restore.mjs");
    fs::create_dir_all(driver.parent().expect("a parent")).expect("a directory");
    fs::write(driver, "").expect("a driver");
    fs::create_dir_all(tree.join("web/apps/site/dist")).expect("a built site");

    // What the store script's device run reads before it reaches the device: the record of a bundle
    // that holds and the bundle, the upload key's files with the access they are kept with, and the
    // Java tools and the bundle tool it looks for.
    let output = tree.join("store-output");
    fs::create_dir_all(&output).expect("a directory");
    fs::write(
        output.join("store-build.json"),
        "{\"holds\": true, \"versionCode\": 39850, \"file\": \"KalaReach.aab\"}",
    )
    .expect("a record");
    fs::write(output.join("KalaReach.aab"), "").expect("a bundle");
    let upload = root.join("secrets/android-upload");
    fs::create_dir_all(&upload).expect("a directory");
    for name in ["kalareach-upload.p12", "keystore-password"] {
        fs::write(upload.join(name), "made for the case\n").expect("a key file");
        fs::set_permissions(upload.join(name), fs::Permissions::from_mode(0o600))
            .expect("kept private");
    }
    fs::write(upload.join("upload-certificate.pem"), "").expect("a certificate");
    for tool in ["jarsigner", "keytool"] {
        stand_in(&root.join("java/bin"), tool, &record, "exit 0");
    }

    fs::write(root.join("avds.txt"), format!("{}\n", listed.join("\n"))).expect("a list");
    if let Some((serial, name)) = running {
        fs::write(root.join("running.txt"), format!("{serial}\tdevice\n")).expect("a device");
        fs::write(root.join("running-avd.txt"), format!("{name}\n")).expect("a name");
    }
    if script.waits_for_boot || setup.boots_as.is_some() {
        fs::write(root.join("booted"), "").expect("a flag");
    }
    if let Some(name) = setup.boots_as {
        fs::write(root.join("running-avd.txt"), format!("{name}\n")).expect("a name");
    }
    if setup.installs_fail {
        fs::write(root.join("installs-fail"), "").expect("a flag");
    }
    if setup.package_stays {
        fs::write(root.join("package-stays"), "").expect("a flag");
    }
    if setup.emulator_stays {
        fs::write(root.join("emulator-stays"), "").expect("a flag");
    }
    for (wanted, name) in [
        (setup.package_query_fails, "package-query-fails"),
        (setup.package_query_empty, "package-query-empty"),
        (setup.devices_fail, "devices-fail"),
        (setup.emulator_ends_after_check, "emulator-ends-after-check"),
        (setup.emulator_ends_in_cleanup, "emulator-ends-in-cleanup"),
        (
            setup.emulator_ends_at_uninstall,
            "emulator-ends-at-uninstall",
        ),
    ] {
        if wanted {
            fs::write(root.join(name), "").expect("a flag");
        }
    }
    if let Some(linked) = setup.linked_output {
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("a directory");
        fs::write(elsewhere.join("victim.txt"), "keep").expect("a file");
        let folder = root.join("scratch/artefacts/push-device-android");
        fs::create_dir_all(folder.parent().expect("a parent")).expect("a directory");
        match linked {
            LinkedOutput::Folder => std::os::unix::fs::symlink(&elsewhere, &folder),
            LinkedOutput::Log => {
                fs::create_dir_all(&folder).expect("a directory");
                std::os::unix::fs::symlink(elsewhere.join("victim.txt"), folder.join("run.log"))
            }
        }
        .expect("a link");
    }
    if setup.readable_outputs {
        let folder = root.join("scratch/artefacts/pairing-device-android");
        fs::create_dir_all(&folder).expect("a directory");
        fs::write(folder.join("earlier.log"), "an earlier run\n").expect("a log");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).expect("readable");
        fs::set_permissions(
            folder.join("earlier.log"),
            fs::Permissions::from_mode(0o644),
        )
        .expect("readable");
        let shots = root.join("scratch/shots");
        fs::create_dir_all(&shots).expect("a directory");
        fs::write(shots.join("earlier.png"), "a picture\n").expect("a picture");
        fs::set_permissions(&shots, fs::Permissions::from_mode(0o755)).expect("readable");
        fs::set_permissions(shots.join("earlier.png"), fs::Permissions::from_mode(0o644))
            .expect("readable");
    }

    // The SDK's two programs. The emulator lists what the machine has and, asked to start a
    // device, only records it, and then marks that it has, for the console port it was given. The
    // debug bridge reports the running emulator and its device, and says the boot is complete only
    // where a script waits for that and only for an emulator that is running: one that was already
    // up on the serial the script asks about, or the one the script started on it, as a device
    // cannot finish booting before its emulator has begun, and one emulator never answers for
    // another's serial. It records each boot answer it gives, with the serial. A script that goes on
    // at that answer therefore finds the emulator's start in the record, however late the program
    // ran.
    let stopped = root.join("emulator-stopped");
    stand_in_after(
        &sdk.join("emulator"),
        "emulator",
        &record,
        if setup.emulator_starts_late {
            "sleep 0.5\n"
        } else {
            ""
        },
        &format!(
            "[ \"$1\" = -list-avds ] && cat \"{}\"\n\
             [ \"$1\" = -list-avds ] || {{ port=5554; previous=; for each in \"$@\"; do [ \"$previous\" = -port ] && port=$each; previous=$each; done; : >\"{}-$port\"; }}\n{}exit 0",
            root.join("avds.txt").display(),
            root.join("emulator-started").display(),
            // A device that boots stays up until the script that started it has gone or has asked
            // it to stop, as the real one does.
            if setup.boots_as.is_some() {
                // It is listed by `adb devices` from the moment it is started, on the console port it
                // was given.
                // The process writes its number where the debug bridge's stand-in can read it.
                let (gone, terminated) =
                    (root.join("emulator-gone"), root.join("emulator-terminated"));
                let waits = if setup.emulator_outlives_parent {
                    format!(
                        "trap ': >\"{terminated}\"; : >\"{stopped}\"; exit 0' TERM; n=0; while [ ! -e \"{stopped}\" ] && [ ! -e \"{gone}\" ] && [ \"$n\" -lt 200 ]; do sleep 0.2; n=$((n + 1)); done;",
                        terminated = terminated.display(),
                        stopped = stopped.display(),
                        gone = gone.display()
                    )
                } else {
                    format!(
                        "{}while [ ! -e \"{stopped}\" ] && [ ! -e \"{gone}\" ] && kill -0 \"$PPID\" 2>/dev/null; do sleep 0.2; done;",
                        if setup.emulator_ignores_term {
                            "trap '' TERM; "
                        } else {
                            ""
                        },
                        stopped = stopped.display(),
                        gone = gone.display()
                    )
                };
                format!(
                    "[ \"$1\" = -list-avds ] || {{ echo $$ >\"{}\"; previous=; for each in \"$@\"; do [ \"$previous\" = -port ] && printf 'emulator-%s\\tdevice\\n' \"$each\" >\"{}\"; previous=$each; done; {waits} }}\n",
                    root.join("emulator-pid").display(),
                    root.join("started.txt").display(),
                )
            } else {
                String::new()
            }
        ),
    );
    stand_in(
        &sdk.join("platform-tools"),
        "adb",
        &record,
        &format!(
            "case \"$*\" in\n\
             *'reverse --remove-all'*) [ -f \"{ends_in_cleanup}\" ] && {{ : >\"{gone}\"; n=0; while kill -0 \"$(cat \"{emulator_pid}\" 2>/dev/null)\" 2>/dev/null && [ \"$n\" -lt 100 ]; do sleep 0.05; n=$((n + 1)); done; }}; exit 0 ;;\n\
             *'emu kill'*) [ -f \"{emulator_stays}\" ] || : >\"{stopped}\" ;;\n\
             *uninstall*) [ -f \"{ends_at_uninstall}\" ] && {{ : >\"{gone}\"; n=0; while kill -0 \"$(cat \"{emulator_pid}\" 2>/dev/null)\" 2>/dev/null && [ \"$n\" -lt 100 ]; do sleep 0.05; n=$((n + 1)); done; }}; [ -f \"{installs_fail}\" ] && exit 1 ;;\n\
             *install*) [ -f \"{installs_fail}\" ] && exit 1 ;;\n\
             *get-state*) echo device ;;\n\
             *'pm list packages'*) [ -f \"{query_empty}\" ] && exit 0; echo package:android; [ -f \"{query_fails}\" ] && exit 1; [ -f \"{package_stays}\" ] && echo package:to.kala.reach; exit 0 ;;\n\
             *'emu avd name'*) [ -f \"{running_avd}\" ] && {{ cat \"{running_avd}\"; echo OK; }}; [ -f \"{ends_after_check}\" ] && {{ : >\"{gone}\"; n=0; while kill -0 \"$(cat \"{emulator_pid}\" 2>/dev/null)\" 2>/dev/null && [ \"$n\" -lt 100 ]; do sleep 0.05; n=$((n + 1)); done; }}; exit 0 ;;\n\
             *getprop*sys.boot_completed*) [ -f \"{booted}\" ] || exit 0; serial=; previous=; for each in \"$@\"; do [ \"$previous\" = -s ] && serial=$each; previous=$each; done; up=; if [ -n \"$serial\" ]; then cut -f1 \"{running}\" 2>/dev/null | grep -qx \"$serial\" && up=1; [ -f \"{emulator_started}-${{serial#emulator-}}\" ] && up=1; else [ -f \"{running}\" ] && up=1; for each in \"{emulator_started}\"-*; do [ -e \"$each\" ] && up=1; done; fi; [ -n \"$up\" ] && {{ echo \"boot-answer $serial\" >>\"{record}\"; echo 1; }} ;;\n\
             *getprop*) echo stand-in ;;\n\
             devices*) [ -f \"{devices_fail}\" ] && exit 1; echo 'List of devices attached'; [ -f \"{running}\" ] && cat \"{running}\"; [ -f \"{started}\" ] && [ ! -f \"{stopped}\" ] && cat \"{started}\" ;;\n\
             esac\nexit 0",
            running_avd = root.join("running-avd.txt").display(),
            booted = root.join("booted").display(),
            running = root.join("running.txt").display(),
            emulator_started = root.join("emulator-started").display(),
            record = record.display(),
            started = root.join("started.txt").display(),
            installs_fail = root.join("installs-fail").display(),
            package_stays = root.join("package-stays").display(),
            emulator_stays = root.join("emulator-stays").display(),
            query_fails = root.join("package-query-fails").display(),
            query_empty = root.join("package-query-empty").display(),
            devices_fail = root.join("devices-fail").display(),
            ends_after_check = root.join("emulator-ends-after-check").display(),
            ends_in_cleanup = root.join("emulator-ends-in-cleanup").display(),
            ends_at_uninstall = root.join("emulator-ends-at-uninstall").display(),
            gone = root.join("emulator-gone").display(),
            emulator_pid = root.join("emulator-pid").display(),
            stopped = stopped.display(),
        ),
    );

    // The Gradle wrapper builds nothing and says so in the record.
    stand_in(&android, "gradlew", &record, "exit 0");

    // The signer and the aligner a release run looks for before it builds anything.
    for tool in ["apksigner", "zipalign"] {
        stand_in(&sdk.join("build-tools/36.0.0"), tool, &record, "exit 0");
    }

    // What a script calls on the way to the device. A build succeeds without building, and the
    // host build names an executable as cargo does; the page server stays up until the script that
    // started it has gone, as the real one does; nothing is already serving; the image reader does
    // not compile, so no check of a picture can pass.
    stand_in(&tools, "pnpm", &record, "exit 0");
    // The host the push script starts is this program. One that ignores the signal that asks it to
    // end says it is ready, and stays until its script has gone.
    stand_in(
        &tools,
        "voice_device",
        &record,
        if setup.host_ignores_term {
            "trap '' TERM; echo '{}' >\"$KR_HARNESS_DIR/ready.json\"; while kill -0 \"$PPID\" 2>/dev/null; do sleep 0.2; done; exit 0"
        } else {
            "exit 0"
        },
    );
    stand_in(
        &tools,
        "cargo",
        &record,
        &format!(
            "case \"$*\" in\n\
             *--message-format=json*) for host in voice_device pairing_device release_tls_device push_device kr-controller-held kr; do echo '{{\"reason\":\"compiler-artifact\",\"executable\":\"{path}\",\"target\":{{\"name\":\"'$host'\"}}}}'; done ;;\n\
             *) exit 1 ;;\n\
             esac",
            path = tools.join("voice_device").display()
        ),
    );
    // Python reads what the build said, and the checks of a package and the driver of the emulator
    // run on a device that is not there: they say nothing and succeed.
    stand_in(
        &tools,
        "python3",
        &record,
        // A call of the pairing driver also records the mark that the script left in its run's folder for the
        // driver to read, if it left one.
        &format!(
            "case \"$1\" in\n\
             */android-network-config.py | */pairing-android.py)\n\
             for mark in \"$TMPDIR\"/kr-pairing-device.*/read-only-emulator; do [ -f \"$mark\" ] && echo \"mark $(cat \"$mark\")\" >>\"{}\"; done\n\
             exit 0 ;;\n\
             esac\n\
             exec /usr/bin/python3 \"$@\"",
            record.display()
        ),
    );
    // The store script's checker only filters the text it is given, and its device run reads three
    // fields of the record of a bundle that holds.
    // The push script's driver: what it does for `start` and `stop` is the case's.
    let driver = match setup.driver {
        Some((start, stop)) => format!(
            "case \"$1\" in */local-restore.mjs)\n\
             state=; previous=; for each in \"$@\"; do [ \"$previous\" = --state ] && state=$each; previous=$each; done\n\
             case \"$2\" in start) {start} ;; stop) {stop} ;; esac ;;\n\
             esac\n"
        ),
        None => String::new(),
    };
    stand_in(
        &tools,
        "node",
        &record,
        &format!(
            "{driver}{}",
            "case \"$1\" in\n\
         -e) case \"$2\" in\n\
         *.holds*) printf true; exit 0 ;;\n\
         *.versionCode*) printf 39850; exit 0 ;;\n\
         *.file*) printf KalaReach.aab; exit 0 ;;\n\
         esac ;;\n\
         esac\n\
         case \"$*\" in *--redact*) cat; exit 0 ;; esac\n\
         if [ \"$1\" = scripts/preview-harness.mjs ]; then\n\
         while kill -0 \"$3\" 2>/dev/null; do sleep 0.2; done\nexit 0\nfi\nexit 1"
        ),
    );
    // The bundle tool makes the set of packages that holds the universal one; the access a file is
    // kept with is read the way macOS reads it.
    stand_in(
        &tools,
        "bundletool",
        &record,
        "for argument in \"$@\"; do case \"$argument\" in --output=*) out=\"${argument#--output=}\" ;; esac; done\n\
         [ -z \"${out:-}\" ] || exec /usr/bin/python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1], \"w\").writestr(\"universal.apk\", \"\")' \"$out\"\n\
         exit 0",
    );
    stand_in(
        &tools,
        "stat",
        &record,
        "case \"$*\" in\n\
         *%Lp*) echo 600 ;;\n\
         *) exec /usr/bin/stat \"$@\" ;;\n\
         esac",
    );
    stand_in(
        &tools,
        "curl",
        &record,
        "case \"$*\" in *-fsS*) exit 0 ;; esac\nexit 1",
    );
    stand_in(&tools, "swiftc", &record, "exit 1");
    stand_in(&tools, "nc", &record, "exit 1");
    stand_in(
        &tools,
        "uuidgen",
        &record,
        "echo 6f0c2b1e-3a4d-4c5b-8e7f-0a1b2c3d4e5f",
    );
    stand_in(
        &tools,
        "timeout",
        &record,
        "while :; do case \"$1\" in --foreground) shift ;; -k) shift 2 ;; *) break ;; esac; done\n\
         shift\nexec \"$@\"",
    );

    fs::create_dir_all(root.join("home")).expect("a directory");
    fs::create_dir_all(root.join("scratch")).expect("a directory");
    let mut command = Command::new("/bin/bash");
    command
        .arg(tree.join(script.path))
        .args(script.args)
        .current_dir(&tree)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("scratch"))
        .env("ANDROID_HOME", &sdk)
        // Inside the temporary folder the run was given: the scripts refuse an evidence folder that
        // is outside every temporary root, and under `env_clear` this folder is the only root a Mac
        // run has besides `/tmp`.
        .env("KR_TEST_ARTIFACTS_DIR", root.join("scratch/artefacts"))
        // A port nothing answers on, so that a machine that has an emulator's controller up does not
        // refuse the pairing script's cases; the case that wants a taken port names one.
        .env("KR_PAIRING_GRPC_PORT", free_port().to_string())
        .env("KR_MOBILE_SETTLE", "0")
        .env("KR_SECRETS_DIR", root.join("secrets"))
        .env("KR_STORE_ROOT", root.join("store"))
        .env("KR_JAVA_HOME", root.join("java"))
        .env("KR_BUNDLETOOL", tools.join("bundletool"));
    if !setup.default_shots {
        for (name, folder) in [
            ("KR_MOBILE_SCREENSHOT_DIR", "scratch/screenshots"),
            ("KR_PAIRING_SHOTS", "scratch/shots"),
            ("KR_PUSH_SHOTS", "scratch/screenshots"),
            ("KR_STANDING_SHOTS", "scratch/screenshots"),
            ("KR_STORE_SHOTS", "scratch/screenshots"),
            ("KR_TEXT_SIZE_SHOTS", "scratch/screenshots"),
        ] {
            command.env(name, root.join(folder));
        }
    }
    for (name, value) in script.env.iter().chain(extra.iter()) {
        command.env(name, value);
    }
    let output = to_its_end(command, SCRIPT_ENDS_WITHIN);
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    // A script starts its emulator as a background job and may end before that job has run its
    // first line, so what the record holds is read once nothing of the case is left running.
    until_nothing_of_the_case_runs(root);
    let calls = fs::read_to_string(&record)
        .expect("the record")
        .lines()
        .map(str::to_string)
        .collect();
    Run {
        output: text,
        status: output.status.code(),
        calls,
        directory,
    }
}

/// A port of the loopback interface that nothing answers on.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("a port")
        .local_addr()
        .expect("its address")
        .port()
}

#[test]
fn a_machine_that_lacks_kalareachs_virtual_device_is_told_so_and_no_other_is_started() {
    let mut problems = Vec::new();
    for script in &SCRIPTS {
        let run = run(script, &OTHERS, None, &[]);
        let mut wrong = Vec::new();
        if !run.output.contains(KALAREACH) {
            wrong.push(format!("it did not name {KALAREACH}"));
        }
        if run.status == Some(0) {
            wrong.push("it ran to its end".to_string());
        }
        if !run.started().is_empty() {
            wrong.push(format!("it started {:?}", run.started()));
        }
        // A refusal costs the scripts that build the application (and the ones that build the
        // host) no build.
        if run.called("pnpm android") || run.called("cargo") || run.called("gradlew") {
            wrong.push("it built before it refused".to_string());
        }
        if !wrong.is_empty() {
            problems.push(format!(
                "{}: {}\n{}",
                script.path,
                wrong.join(", "),
                run.output
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn kalareachs_virtual_device_is_the_one_started_whatever_else_is_listed() {
    let listed = [OTHERS[0], OTHERS[1], KALAREACH, OTHERS[2]];
    let mut problems = Vec::new();
    for script in &SCRIPTS {
        let run = run(script, &listed, None, &[]);
        if run.started() != [KALAREACH] {
            problems.push(format!(
                "{} started {:?}\n{}",
                script.path,
                run.started(),
                run.output
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// KalaReach's own device is the only one a script starts: the environment may repeat its name, and
/// a name it gives that is another's, listed or not, is refused by every script before anything is
/// built or started.
#[test]
fn a_virtual_device_the_environment_names_is_started_only_when_it_is_kalareachs() {
    let listed = [OTHERS[0], OTHERS[1], KALAREACH, "KalaReach_API_36_Tablet"];
    let mut problems = Vec::new();
    for script in &SCRIPTS {
        for refused in [OTHERS[0], "KalaReach_API_36_Tablet"] {
            let run = run(script, &listed, None, &[("KR_ANDROID_AVD", refused)]);
            let mut wrong = Vec::new();
            if !run.output.contains(refused) {
                wrong.push(format!("it did not name {refused}"));
            }
            if run.status == Some(0) {
                wrong.push("it ran to its end".to_string());
            }
            if !run.started().is_empty() {
                wrong.push(format!("it started {:?}", run.started()));
            }
            if run.called("pnpm android") || run.called("cargo") || run.called("gradlew") {
                wrong.push("it built before it refused".to_string());
            }
            if !wrong.is_empty() {
                problems.push(format!(
                    "{} given {refused}: {}\n{}",
                    script.path,
                    wrong.join(", "),
                    run.output
                ));
            }
        }
        let own = run(script, &listed, None, &[("KR_ANDROID_AVD", KALAREACH)]);
        if own.started() != [KALAREACH] {
            problems.push(format!(
                "{} given {KALAREACH} started {:?}\n{}",
                script.path,
                own.started(),
                own.output
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A device that took the emulator's serial before the script's own emulator booted answers the boot
/// wait too. The pairing script asks the device on its serial for its name, and when that is not
/// KalaReach's it installs nothing into it, changes nothing in it and does not stop it.
#[test]
fn a_device_on_the_pairing_scripts_serial_that_is_not_kalareachs_is_left_alone() {
    let pairing = pairing_script();
    let other = run_with(
        pairing,
        &[OTHERS[0], KALAREACH],
        None,
        &[],
        &Setup {
            boots_as: Some(OTHERS[0]),
            ..Setup::default()
        },
    );
    assert_eq!(other.status, Some(3), "{}", other.output);
    assert!(other.output.contains(OTHERS[0]), "{}", other.output);
    assert_eq!(other.started(), [KALAREACH]);
    for word in [
        "install",
        "uninstall",
        "reverse",
        "kill",
        "locksettings",
        "pm",
        "log",
    ] {
        assert!(
            !other.calling_contains("adb", word),
            "the script went on with another project's device ({word}):\n{}",
            other.calls.join("\n")
        );
    }
    assert!(
        !other
            .calls
            .iter()
            .any(|call| call.starts_with("python3") && call.contains("pairing-android.py")),
        "the camera was moved:\n{}",
        other.calls.join("\n")
    );

    // The same machine with KalaReach's device on the serial goes on to install.
    let own = run_with(
        pairing,
        &[OTHERS[0], KALAREACH],
        None,
        &[],
        &Setup {
            boots_as: Some(KALAREACH),
            ..Setup::default()
        },
    );
    assert!(
        own.calling_contains("adb", "install"),
        "{}\n{}",
        own.output,
        own.calls.join("\n")
    );
    assert!(own.calling_contains("adb", "kill"), "{}", own.output);
}

/// The scripts that start an emulator on a serial of their own: every script here but the one that
/// uses whatever emulator is listed.
const OWN_SERIAL: [&str; 12] = [
    "scripts/e2e-pairing-device.sh",
    "scripts/e2e-pairing-issuer-device.sh",
    "scripts/e2e-android-release.sh",
    "scripts/e2e-push-device.sh",
    "scripts/e2e-push-android-receiver.sh",
    "scripts/store-android.sh",
    "scripts/e2e-voice-call-bridge.sh",
    "scripts/e2e-voice-call-device.sh",
    "scripts/e2e-voice-device.sh",
    "apps/companion/e2e/android-stores.sh",
    "apps/companion/e2e/standing-emulator.sh",
    "apps/companion/e2e/system-text-size-android.sh",
];
/// The ones among them that go on to install into the device, whose control run is ended by the
/// device refusing the installation.
const INSTALLS: [&str; 8] = [
    "scripts/e2e-pairing-device.sh",
    "scripts/e2e-pairing-issuer-device.sh",
    "scripts/e2e-android-release.sh",
    "scripts/e2e-push-device.sh",
    "scripts/e2e-push-android-receiver.sh",
    "scripts/store-android.sh",
    "scripts/e2e-voice-call-bridge.sh",
    "scripts/e2e-voice-call-device.sh",
];

/// Whether a call to the debug bridge only reads: lists the devices, reads a property, asks a device
/// its name.
fn only_reads(call: &str) -> bool {
    let mut words = call.split_whitespace().skip(1).peekable();
    if words.peek() == Some(&"-s") {
        words.nth(1);
    }
    matches!(
        (words.next(), words.next(), words.next()),
        (Some("devices"), _, _)
            | (Some("shell"), Some("getprop"), _)
            | (Some("emu"), Some("avd"), Some("name"))
    )
}

/// Every script that starts an emulator on a serial of its own asks the device on that serial for its
/// name once the emulator has booted, and a device that is not KalaReach's has nothing installed
/// into it, set, driven or stopped: after the start the script's calls to the debug bridge only read.
/// The same machine with KalaReach's device on the serial goes on to install, and stops the device
/// when it ends.
#[test]
fn a_device_on_any_scripts_own_serial_that_is_not_kalareachs_is_left_alone() {
    let mut problems = Vec::new();
    for path in OWN_SERIAL {
        let script = SCRIPTS
            .iter()
            .find(|script| script.path == path)
            .expect("a script of the cases");
        let other = run_with(
            script,
            &[OTHERS[0], KALAREACH],
            None,
            &[],
            &Setup {
                boots_as: Some(OTHERS[0]),
                emulator_starts_late: true,
                ..Setup::default()
            },
        );
        let mut wrong = Vec::new();
        if other.status == Some(0) {
            wrong.push("it ran to its end".to_string());
        }
        // The companion's own scripts stop with a line that does not name the device; the others say
        // which device answered.
        if path.starts_with("scripts/") && !other.output.contains(OTHERS[0]) {
            wrong.push(format!("it did not name {}", OTHERS[0]));
        }
        if other.started() != [KALAREACH] {
            wrong.push(format!("it started {:?}", other.started()));
        }
        let changes: Vec<&String> = other
            .calls
            .iter()
            .filter(|call| call.starts_with("adb ") && !only_reads(call))
            .collect();
        if !changes.is_empty() {
            wrong.push(format!("it went on with the other device: {changes:?}"));
        }
        if !wrong.is_empty() {
            problems.push(format!("{path}: {}\n{}", wrong.join(", "), other.output));
        }
        // What each script said, for whoever reads the run.
        println!(
            "{path}: status {:?}, {} calls to adb, all reads; it said: {}",
            other.status,
            other
                .calls
                .iter()
                .filter(|call| call.starts_with("adb "))
                .count(),
            other
                .output
                .lines()
                .find(|line| line.contains("left alone") || line.contains("is not the emulator"))
                .unwrap_or("")
        );

        if INSTALLS.contains(&path) {
            let own = run_with(
                script,
                &[OTHERS[0], KALAREACH],
                None,
                &[],
                &Setup {
                    boots_as: Some(KALAREACH),
                    installs_fail: true,
                    ..Setup::default()
                },
            );
            if !own.calling_contains("adb", "install") || !own.calling_contains("adb", "kill") {
                problems.push(format!(
                    "{path} with KalaReach's device did not install and stop it:\n{}\n{}",
                    own.output,
                    own.calls.join("\n")
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The calls of a record that start an emulator, each with its place in the record and the console
/// port it was given, or `None` when it was given none: such an emulator takes a port the script did
/// not choose, so the serial the script then waits on is not its own.
fn emulator_starts(calls: &[String]) -> Vec<(usize, Option<&str>)> {
    calls
        .iter()
        .enumerate()
        .filter_map(|(at, call)| {
            let mut words = call.split_whitespace();
            if words.next() != Some("emulator") {
                return None;
            }
            let words: Vec<&str> = words.collect();
            // The emulator takes a device as `-avd <name>` or as `@<name>`.
            if !words.contains(&"-avd") && !words.iter().any(|word| word.starts_with('@')) {
                return None;
            }
            let port = words
                .iter()
                .position(|word| *word == "-port")
                .and_then(|port| words.get(port + 1).copied());
            Some((at, port))
        })
        .collect()
}

/// The scripts that start no emulator while a device stands: each refuses when an emulator is listed
/// as running, so none of them starts one beside it or waits for a boot.
const STARTS_NONE_BESIDE_A_STANDING_DEVICE: [&str; 4] = [
    "scripts/e2e-voice-device.sh",
    "apps/companion/e2e/android-stores.sh",
    "apps/companion/e2e/standing-emulator.sh",
    "apps/companion/e2e/system-text-size-android.sh",
];

/// An emulator that already stands on another port does not answer the boot wait of the one a script
/// starts. The debug bridge says that a boot is complete for a serial only when an emulator stands on
/// that serial or has been started on it, and for no serial, or for the standing device's, from the
/// first. So for each script that starts an emulator on a port of its own, the boot wait that is
/// answered is the one for that port's serial, after the emulator was started on it, and no other
/// wait is answered: a script that waits with no serial, or on the standing device's, or that starts
/// its emulator on no port of its own, goes on at the answer of a device that is not its own. No
/// port is started on twice, since one answer for its serial would then stand for both. The
/// scripts that start none beside a standing device are named, and the case fails when that set
/// changes; none of them is answered a boot wait.
#[test]
fn an_emulator_already_up_on_another_port_does_not_answer_for_the_one_a_script_starts() {
    let mut problems = Vec::new();
    let mut starts_none = Vec::new();
    for path in OWN_SERIAL {
        let script = SCRIPTS
            .iter()
            .find(|script| script.path == path)
            .expect("a script of the cases");
        let run = run_with(
            script,
            &[OTHERS[0], KALAREACH],
            Some(("emulator-5554", OTHERS[0])),
            &[],
            &Setup {
                boots_as: Some(OTHERS[0]),
                emulator_starts_late: true,
                installs_fail: true,
                ..Setup::default()
            },
        );
        // Each boot wait the debug bridge answered, with its place in the record and the serial the
        // wait named, which is empty when it named none.
        let answers: Vec<(usize, &str)> = run
            .calls
            .iter()
            .enumerate()
            .filter_map(|(at, call)| {
                call.strip_prefix("boot-answer")
                    .map(|serial| (at, serial.trim()))
            })
            .collect();
        let starts = emulator_starts(&run.calls);
        let mut wrong = Vec::new();
        if starts.is_empty() {
            starts_none.push(path);
            if !answers.is_empty() {
                wrong.push(format!(
                    "it started no emulator, and was answered {answers:?}"
                ));
            }
        }
        let mut own = Vec::new();
        for (at, port) in &starts {
            match port {
                Some(port) if *port != "5554" => own.push((*at, format!("emulator-{port}"))),
                _ => wrong.push(format!(
                    "it started an emulator on {}",
                    port.map_or("no port of its own".to_owned(), |port| format!(
                        "port {port}, where a device stands"
                    ))
                )),
            }
        }
        // Two emulators on one port are one serial, which a single later answer would satisfy for
        // both.
        let mut ports = std::collections::BTreeSet::new();
        for (_, serial) in &own {
            if !ports.insert(serial) {
                wrong.push(format!(
                    "it started two emulators on {serial}, and one boot answer cannot stand for both"
                ));
            }
        }
        for (started, serial) in &own {
            if !answers
                .iter()
                .any(|(at, answered)| at > started && answered == serial)
            {
                wrong.push(format!(
                    "no boot wait of {serial} was answered after its emulator was started"
                ));
            }
        }
        for (at, answered) in &answers {
            if !own
                .iter()
                .any(|(started, serial)| started < at && serial == answered)
            {
                wrong.push(format!(
                    "a boot wait of {answered:?} was answered, and it is not the wait of an emulator the \
                     script had started"
                ));
            }
        }
        if !wrong.is_empty() {
            problems.push(format!(
                "{path}: {}\n{}",
                wrong.join("; "),
                run.calls.join("\n")
            ));
        }
    }
    let mut expected = STARTS_NONE_BESIDE_A_STANDING_DEVICE.to_vec();
    starts_none.sort_unstable();
    expected.sort_unstable();
    if starts_none != expected {
        problems.push(format!(
            "the scripts that start no emulator beside a standing device are {starts_none:?}, and \
             the case names {expected:?}"
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The driver moves the emulator's camera through its controller's port of the loopback interface, so
/// a port that already answers is some other program's and no emulator is started while it does.
#[test]
fn the_pairing_script_starts_no_emulator_while_its_controllers_port_is_taken() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = taken.local_addr().expect("its address").port().to_string();
    let run = run(
        pairing_script(),
        &[KALAREACH],
        None,
        &[("KR_PAIRING_GRPC_PORT", &port)],
    );
    assert_eq!(run.status, Some(3), "{}", run.output);
    assert!(run.output.contains(&port), "{}", run.output);
    assert!(run.started().is_empty(), "{:?}", run.started());
    drop(taken);
}

/// An Android run of the issuing-side leg binds the host's endpoint to a wildcard address, since an
/// invitation that names a loopback address cannot be reached from the emulator. A loopback bind, or
/// none, is refused before anything is built or started, in words that name the variable and say what
/// a wildcard bind opens; both wildcard forms go on.
#[test]
fn the_issuer_script_refuses_a_loopback_bind_for_android_before_it_builds_or_starts_anything() {
    let script = SCRIPTS
        .iter()
        .find(|script| script.path == "scripts/e2e-pairing-issuer-device.sh")
        .expect("a script of the cases");
    for bind in ["127.0.0.1:47311", "127.0.0.1:0", "localhost:47311", ""] {
        let run = run(script, &[KALAREACH], None, &[("KR_ISSUER_BIND", bind)]);
        assert_eq!(run.status, Some(2), "{bind:?}: {}", run.output);
        for words in ["KR_ISSUER_BIND=0.0.0.0:<port>", "local network"] {
            assert!(run.output.contains(words), "{bind:?}: {}", run.output);
        }
        assert!(
            !run.called("cargo") && !run.called("pnpm android") && !run.called("gradlew"),
            "{bind:?}: it built before it refused"
        );
        assert!(run.started().is_empty(), "{bind:?}: {:?}", run.started());
    }
    // A wildcard bind is not refused: with the controller's port taken, the run ends at that check.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = taken.local_addr().expect("its address").port().to_string();
    for bind in ["0.0.0.0:47311", "[::]:47311"] {
        let run = run(
            script,
            &[KALAREACH],
            None,
            &[("KR_ISSUER_BIND", bind), ("KR_PAIRING_GRPC_PORT", &port)],
        );
        assert_eq!(run.status, Some(3), "{bind:?}: {}", run.output);
        assert!(
            !run.output.contains("KR_ISSUER_BIND"),
            "{bind:?}: {}",
            run.output
        );
    }
    drop(taken);
}

/// What the pairing run writes may hold a phone's log with an invitation's secret in it: its folders
/// are for its owner alone and so is every file in them, whatever an earlier run left there.
#[test]
fn the_pairing_runs_output_is_for_its_owner_alone() {
    let run = run_with(
        pairing_script(),
        &[KALAREACH],
        None,
        &[],
        &Setup {
            readable_outputs: true,
            ..Setup::default()
        },
    );
    let mut problems = Vec::new();
    let mut files = 0;
    for folder in ["scratch/artefacts/pairing-device-android", "scratch/shots"] {
        let mut pending = vec![run.directory.path().join(folder)];
        while let Some(path) = pending.pop() {
            let mode = fs::metadata(&path)
                .expect("what the run left")
                .permissions()
                .mode()
                & 0o777;
            if path.is_dir() {
                if mode != 0o700 {
                    problems.push(format!("{} is {mode:o}", path.display()));
                }
                pending.extend(
                    fs::read_dir(&path)
                        .expect("a folder")
                        .map(|entry| entry.expect("an entry").path()),
                );
            } else {
                files += 1;
                if mode != 0o600 {
                    problems.push(format!("{} is {mode:o}", path.display()));
                }
            }
        }
    }
    // The earlier run's two files and what this run wrote are all read.
    assert!(files > 3, "the run left {files} files\n{}", run.output);
    assert!(
        problems.is_empty(),
        "{}\n{}",
        problems.join("\n"),
        run.output
    );
}

/// KR-REQ-27.03: where each device script that starts an Android emulator keeps its screenshots. The
/// variable that names the folder, and the folder under the evidence directory (`screenshots/`) that
/// a script uses where the variable is not set.
const SHOTS: [(&str, &str, &str); 9] = [
    (
        "scripts/e2e-mobile.sh",
        "KR_MOBILE_SCREENSHOT_DIR",
        "mobile",
    ),
    (
        "scripts/e2e-voice-device.sh",
        "KR_MOBILE_SCREENSHOT_DIR",
        "mobile",
    ),
    (
        "scripts/e2e-pairing-device.sh",
        "KR_PAIRING_SHOTS",
        "pairing-phone",
    ),
    (
        "scripts/e2e-pairing-issuer-device.sh",
        "KR_PAIRING_SHOTS",
        "pairing-issuer",
    ),
    (
        "scripts/e2e-android-release.sh",
        "KR_PAIRING_SHOTS",
        "pairing-phone",
    ),
    ("scripts/e2e-push-device.sh", "KR_PUSH_SHOTS", "push-phone"),
    (
        "scripts/store-android.sh",
        "KR_STORE_SHOTS",
        "store-android",
    ),
    (
        "apps/companion/e2e/standing-emulator.sh",
        "KR_STANDING_SHOTS",
        "standing",
    ),
    (
        "apps/companion/e2e/system-text-size-android.sh",
        "KR_TEXT_SIZE_SHOTS",
        "text-size",
    ),
];

/// A folder outside every temporary root of a run, on both the systems the cases run on.
const OUTSIDE: &str = "/etc/kr-shots-refused";

fn script_at(path: &str) -> &'static Script {
    SCRIPTS
        .iter()
        .find(|script| script.path == path)
        .expect("a script of the cases")
}

/// A run with no screenshot variable keeps its screenshots with the rest of its evidence: the script
/// makes `screenshots/<folder>` under the evidence directory, where a run on a runner uploads it,
/// and not a folder of the system's own temporary space.
#[test]
fn a_device_script_whose_screenshot_variable_is_not_set_keeps_its_screenshots_in_the_evidence_directory()
 {
    let mut problems = Vec::new();
    for (path, variable, folder) in SHOTS {
        let run = run_with(
            script_at(path),
            &[KALAREACH],
            None,
            &[],
            &Setup {
                default_shots: true,
                ..Setup::default()
            },
        );
        let kept = run
            .directory
            .path()
            .join("scratch/artefacts/screenshots")
            .join(folder);
        if !kept.is_dir() {
            problems.push(format!(
                "{path}: {variable} is not set and {} was not made\n{}",
                kept.display(),
                run.output
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A screenshot variable that a person sets is read as the evidence directory is: a folder outside
/// the temporary roots is refused in the reader's words, which name the variable, before the script
/// starts a device or makes the folder.
#[test]
fn a_device_script_refuses_a_screenshot_variable_that_names_a_folder_outside_the_temporary_roots() {
    let mut problems = Vec::new();
    for (path, variable, _) in SHOTS {
        let run = run(script_at(path), &[KALAREACH], None, &[(variable, OUTSIDE)]);
        let words = format!(
            "the screenshot folder '{OUTSIDE}' ({variable}) is refused: it is not inside a temporary root"
        );
        if run.status != Some(1) || !run.output.contains(&words) || !run.started().is_empty() {
            problems.push(format!(
                "{path}: {variable}={OUTSIDE} gave status {:?} and started {:?}\n{}",
                run.status,
                run.started(),
                run.output
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The two iOS scripts hand their screenshot folder to the program that takes the pictures, and
/// reach it before they touch a simulator, so a program that records what it was given stands in for
/// it. Returns the case's directory, the status, what the script printed and what the program saw.
fn ios_script(
    path: &str,
    variable: &str,
    set: Option<&str>,
) -> (TempDir, Option<i32>, String, String) {
    let directory = TempDir::new().expect("a directory");
    let root = directory.path();
    let tree = root.join("tree");
    let tools = root.join("tools");
    let record = root.join("calls.log");
    fs::write(&record, "").expect("a record");
    copy_into(&tree, path);
    copy_directory_into(&tree, "scripts/lib");
    let harness = tree.join("apps/companion/dist-harness");
    fs::create_dir_all(&harness).expect("a directory");
    fs::write(harness.join("harness.html"), "").expect("a page");
    fs::create_dir_all(root.join("home")).expect("a directory");
    fs::create_dir_all(root.join("scratch")).expect("a directory");
    stand_in(
        &tools,
        "node",
        &record,
        &format!(
            "echo \"{variable}=${{{variable}:-}}\" >>\"{}\"",
            record.display()
        ),
    );
    let mut command = Command::new("/bin/bash");
    command
        .arg(tree.join(path))
        .current_dir(&tree)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("scratch"))
        .env("KR_TEST_ARTIFACTS_DIR", root.join("scratch/artefacts"));
    if let Some(value) = set {
        command.env(variable, value);
    }
    let output = to_its_end(command, SCRIPT_ENDS_WITHIN);
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let seen = fs::read_to_string(&record).expect("the record");
    (directory, output.status.code(), text, seen)
}

#[test]
fn the_ios_scripts_keep_their_screenshots_in_the_evidence_directory_and_refuse_a_folder_outside_the_roots()
 {
    for (path, variable, folder) in [
        (
            "apps/companion/e2e/standing-simulator.sh",
            "KR_STANDING_SHOTS",
            "standing",
        ),
        (
            "apps/companion/e2e/system-text-size.sh",
            "KR_TEXT_SIZE_SHOTS",
            "text-size",
        ),
    ] {
        let (directory, status, text, seen) = ios_script(path, variable, None);
        let kept = directory
            .path()
            .join("scratch/artefacts/screenshots")
            .join(folder);
        let expected = format!("/scratch/artefacts/screenshots/{folder}\n");
        assert_eq!(status, Some(0), "{path}: {text}");
        assert!(
            seen.contains(&format!("{variable}=")) && seen.ends_with(&expected),
            "{path}: the checks were given {seen:?}, not a folder ending {expected:?}"
        );
        assert!(kept.is_dir(), "{path}: {} was not made", kept.display());

        let (_directory, status, text, seen) = ios_script(path, variable, Some(OUTSIDE));
        let words = format!("the screenshot folder '{OUTSIDE}' ({variable}) is refused");
        assert_eq!(status, Some(1), "{path}: {text}");
        assert!(text.contains(&words), "{path}: {text}");
        assert!(!seen.contains("node"), "{path}: the checks started: {seen}");
    }
}

fn pairing_script() -> &'static Script {
    SCRIPTS
        .iter()
        .find(|script| script.path == "scripts/e2e-pairing-device.sh")
        .expect("the pairing script is among the scripts")
}

#[test]
fn an_emulator_that_is_already_running_is_used_only_when_it_is_kalareachs() {
    let listed = [OTHERS[0], KALAREACH];
    let mobile = &SCRIPTS[0];

    let other = run(mobile, &listed, Some(("emulator-5554", OTHERS[0])), &[]);
    assert_eq!(other.status, Some(3), "{}", other.output);
    assert!(other.output.contains("left alone"), "{}", other.output);
    // Nothing was forwarded into it, opened in it or photographed from it.
    for word in ["reverse", "start", "exec-out", "shell"] {
        assert!(
            !other.calling_contains("adb", word),
            "the script went on with another project's emulator ({word}):\n{}",
            other.calls.join("\n")
        );
    }
    assert!(other.started().is_empty());

    let own = run(mobile, &listed, Some(("emulator-5554", KALAREACH)), &[]);
    assert_eq!(own.status, Some(0), "{}", own.output);
    assert!(
        own.calling_contains("adb", "reverse"),
        "{}",
        own.calls.join("\n")
    );
    assert!(own.started().is_empty());
}

/// The text of every line of `source` that is not a comment.
fn code_lines(source: &str) -> impl Iterator<Item = &str> {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
}

fn shell_scripts(directory: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != "node_modules" {
                shell_scripts(&path, found);
            }
        } else if path.extension().is_some_and(|extension| extension == "sh") {
            found.push(path);
        }
    }
}

/// Every tracked `.sh` file of the repository, the libraries and the scripts outside the `scripts`
/// folder among them, parses under the system's bash. On a Mac that is bash 3.2, whose parser reads
/// the text of a here-document inside a command substitution for quotes, so a script it cannot parse
/// ends where it fails and a caller that does not stop on an error goes on without the rest of it.
/// Only a Mac can fail this case for that fault: the bash of Linux parses the same text, so a pass on
/// Linux shows nothing about it.
#[test]
fn every_script_parses_under_the_systems_bash() {
    let listed = Command::new("git")
        .arg("-C")
        .arg(repository())
        .args(["ls-files", "-z", "--", "*.sh"])
        .output()
        .expect("git starts");
    assert!(
        listed.status.success(),
        "git lists the tracked scripts: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let scripts: Vec<PathBuf> = listed
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| repository().join(String::from_utf8_lossy(name).as_ref()))
        .collect();
    for read in [
        "scripts/lib/voice-call-lock-screen.sh",
        "apps/companion/e2e/standing-emulator.sh",
    ] {
        assert!(
            scripts.iter().any(|script| script.ends_with(read)),
            "{read} is among the scripts read"
        );
    }
    let mut problems = Vec::new();
    for script in &scripts {
        let output = Command::new("/bin/bash")
            .arg("-n")
            .arg(script)
            .output()
            .expect("bash starts");
        if !output.status.success() {
            problems.push(format!(
                "{}: {}",
                script.display(),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Whether `line` spells out a virtual device's name, such as `Name_API_36_Play`.
fn names_a_device(line: &str) -> bool {
    line.match_indices("_API_").any(|(at, marker)| {
        line[at + marker.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// A script may start a virtual device only if the cases above run it, and may not choose or list
/// one itself, so a new script cannot go back to another project's device without failing here.
#[test]
fn no_script_chooses_a_virtual_device_except_through_the_library() {
    let root = repository();
    let library = root.join("scripts/lib/android-avd.sh");
    let mut scripts = Vec::new();
    shell_scripts(&root.join("scripts"), &mut scripts);
    shell_scripts(&root.join("apps/companion/e2e"), &mut scripts);
    assert!(
        scripts.len() > 10,
        "the search found {} scripts",
        scripts.len()
    );

    let mut starting = Vec::new();
    for path in scripts.iter().filter(|path| **path != library) {
        let mut starts = false;
        let name = path
            .strip_prefix(&root)
            .expect("inside the tree")
            .to_string_lossy()
            .into_owned();
        let source = fs::read_to_string(path).expect("a script");
        for line in code_lines(&source) {
            for word in ["-list-avds", "KR_ANDROID_AVD", "avdmanager"] {
                assert!(
                    !line.contains(word),
                    "{name} chooses a virtual device itself ({word}): {line}"
                );
            }
            assert!(
                !names_a_device(line),
                "{name} names a virtual device itself: {line}"
            );
            // Every line is read, so a start added after the first one is read too.
            starts |= line.split_whitespace().any(|word| word == "-avd");
        }
        if starts {
            starting.push(name);
        }
    }

    let mut cases: Vec<&str> = SCRIPTS.iter().map(|script| script.path).collect();
    cases.sort_unstable();
    starting.sort_unstable();
    assert_eq!(
        starting, cases,
        "the scripts that start a virtual device are the ones the cases run"
    );
}

/// The wait for a case's jobs sees them: a process that has the case's directory in its command
/// line is still there when the wait has looked three times, and the wait returns only once the
/// process has gone. A wait whose pattern matches nothing returns at once and shows nothing, and
/// the record it then reads has not got the calls the job has yet to make.
#[test]
fn the_wait_for_the_jobs_of_a_case_sees_a_process_that_names_the_cases_directory() {
    let directory = TempDir::new().expect("a directory");
    let root = directory.path();
    let tools = root.join("tools");
    let record = root.join("record");
    let go = root.join("go");
    let marker = root.join("marker");
    // The look is the real one, and each look is a line of the record.
    stand_in(&tools, "pgrep", &record, "exec pgrep \"$@\"");
    // A job that goes on until it is let go, then does its work, and names the case's directory
    // only in its command line, as the jobs of a script do.
    // It also goes when the test that started it does, or after a minute in any case.
    let mut job = Command::new("/bin/sh")
        .args([
            "-c",
            "n=0; while [ ! -e \"$1\" ] && kill -0 \"$PPID\" 2>/dev/null && [ \"$n\" -lt 1200 ]; do \
             sleep 0.05; n=$((n + 1)); done; : > \"$2\"",
            "job",
        ])
        .arg(&go)
        .arg(&marker)
        .spawn()
        .expect("starts the job");
    let looks = || {
        fs::read_to_string(&record)
            .unwrap_or_default()
            .lines()
            .count()
    };
    let returned_while_the_job_ran = std::thread::scope(|scope| {
        let waiting =
            scope.spawn(|| until_nothing_runs_in(&tools.join("pgrep"), root, JOBS_END_WITHIN));
        // The job is let go when the wait has looked three times with the job running, or when the
        // wait has returned without having waited for it.
        while !waiting.is_finished() && looks() < 3 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let early = waiting.is_finished();
        fs::write(&go, "").expect("lets the job go");
        (early, waiting.join())
    });
    let (returned_while_the_job_ran, waited) = returned_while_the_job_ran;
    let recorded = marker.exists();
    // The job is ended whatever the wait did, and collected, before the case goes on or fails.
    let _ = job.kill();
    let collected = collected_within(&mut job, Duration::from_secs(10));
    if let Err(payload) = waited {
        std::panic::resume_unwind(payload);
    }
    assert!(
        collected,
        "the job was still there 10 s after it was killed"
    );
    assert!(
        !returned_while_the_job_ran,
        "the wait returned before it had looked three times, with a process that names the case's \
         directory still running"
    );
    assert!(
        recorded,
        "the wait returned while a process that names the case's directory was still running"
    );
}

/// A look at the processes that never ends fails the case with the look named, in the time the
/// wait is given, where a wait for it would hold the suite for good.
#[test]
fn a_look_at_the_processes_that_never_ends_fails_the_case_and_names_the_look() {
    let directory = TempDir::new().expect("a directory");
    let tools = directory.path().join("tools");
    let record = directory.path().join("record");
    stand_in(&tools, "pgrep", &record, "exec sleep 600");
    let failed = std::panic::catch_unwind(|| {
        until_nothing_runs_in(
            &tools.join("pgrep"),
            directory.path(),
            Duration::from_secs(2),
        );
    });
    let panic = failed.expect_err("a look that never ends fails the case");
    let said = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        said.contains("pgrep") && said.contains("did not end within"),
        "{said}"
    );
}

/// A child that does not go is reported within the time given, and not waited for.
#[test]
fn a_child_that_does_not_go_is_reported_within_the_time_given_and_not_waited_for() {
    let mut child = Command::new("/bin/sleep")
        .arg("300")
        .spawn()
        .expect("starts a child");
    let collected = collected_within(&mut child, Duration::from_millis(500));
    // Ended before anything is asserted, and collected within a time of its own: a child that does
    // not go is said to be there, and is not waited for.
    let _ = child.kill();
    let ended = collected_within(&mut child, Duration::from_secs(10));
    assert!(!collected, "a child that is still running is not collected");
    assert!(ended, "the child was still there 10 s after it was killed");
}

/// A command that ended while something it started still holds its output fails the case, naming
/// the command, where an empty answer would pass a case that read only the status.
///
/// What holds the output holds it until the case lets it go, which is after the command has failed,
/// so no delay in the machine can end it before the command has looked. The command has the time a
/// script is given to end, and only the wait for its streams is short; the case then waits for the
/// descendant to say that it has gone, so that none is left behind.
#[test]
fn a_command_that_ended_and_left_something_holding_its_output_fails_the_case() {
    let directory = TempDir::new().expect("a directory");
    let release = directory.path().join("release");
    let gone = directory.path().join("gone");
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            // The descendant ends when it is let go, or when this test process does, and says so.
            "( while [ ! -e \"$1\" ] && kill -0 \"$3\" 2>/dev/null; do sleep 0.1; done; : > \"$2\" ) \
             & exit 0",
            "program",
        ])
        .arg(&release)
        .arg(&gone)
        .arg(std::process::id().to_string());
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        to_its_end_with_streams(command, SCRIPT_ENDS_WITHIN, Some(Duration::from_secs(1)))
    }));
    fs::write(&release, "").expect("lets the descendant go");
    let begun = Instant::now();
    while !gone.exists() && begun.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        gone.exists(),
        "the descendant did not end when it was let go"
    );
    let panic = failed.expect_err("output that is still held fails the case");
    let said = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        said.contains("still holds its output") && said.contains("/bin/sh"),
        "{said}"
    );
}

// ---- The files leg's judge ----------------------------------------------------------------------
//
// The judge decides whether the phone's pick of a picture and a file passed, from what the driver
// said and from what the host's own transfer journal holds (`uploaded-1.txt`). Each case writes the
// records of a run into a folder, sources the judge as the script does and reads its verdict: the
// code it returns and the checks it did not pass.

const PICTURE_NAME: &str = "leg-test-picture.png";
const FILE_NAME: &str = "leg-test-file.txt";
const PICTURE_DIGEST: &str = "cf6715f5da7416758321288ec56a01d51c011f35561dc73e651339200537b48e";
const FILE_DIGEST: &str = "18ea16aff029e8f71bba24a5f7145448561391bb7f57d2c5702d1bb7fc303fe4";
const PICTURE_ID: &str = "0f0e0d0c0b0a09080706050403020100";
const FILE_ID: &str = "1f1e1d1c1b1a19181716151413121110";
/// What `scripts/lib/pairing-files.py` writes for the leg's own picture and file.
const TEST_FILES: &str = "picture leg-test-picture.png 27817 cf6715f5da7416758321288ec56a01d51c011f35561dc73e651339200537b48e\n\
                          file leg-test-file.txt 1720 18ea16aff029e8f71bba24a5f7145448561391bb7f57d2c5702d1bb7fc303fe4\n";

/// The checks the judge names, as far as a case reads them.
const VERIFIED_PICTURE: &str = "the host verified the picture whole";
const VERIFIED_FILE: &str = "the host verified the file whole";
const PICTURE_NAMED: &str = "the host holds the picture under the name the leg gave it";
const PICTURE_PUBLISHED: &str =
    "the upload of the picture is published and is recorded in the first host's session 2";
const PICTURE_DRAFT: &str = "the draft of the first host's session 2 holds the picture";
const PICTURE_DRAFT_STATES: &str =
    "the draft that holds the picture is open and its binding is recorded";
const FILE_NAMED: &str = "the host holds the file under the name the leg gave it";
const FILE_PUBLISHED: &str =
    "the upload of the file is published and is recorded in the first host's session 2";
const FILE_DRAFT: &str = "the draft of the first host's session 2 holds the file";
const FILE_DRAFT_STATES: &str = "the draft that holds the file is open and its binding is recorded";
const FILE_NOT_RUN: &str =
    "the file chosen in Files arrived whole in the first host's second session";
const ONLY_THE_LEGS_UPLOADS: &str = "the host holds no upload of the phone but the leg's own";
const NO_OTHER_SESSION: &str =
    "no draft attachment of the phone in the host's record belongs to a draft in another session";
const NO_RECORD: &str = "the host's transfer journal holds the phone's uploads";
const KNOWN_CHECKS: [&str; 14] = [
    VERIFIED_PICTURE,
    VERIFIED_FILE,
    PICTURE_NAMED,
    FILE_NAMED,
    PICTURE_PUBLISHED,
    PICTURE_DRAFT,
    PICTURE_DRAFT_STATES,
    FILE_PUBLISHED,
    FILE_DRAFT,
    FILE_DRAFT_STATES,
    FILE_NOT_RUN,
    ONLY_THE_LEGS_UPLOADS,
    NO_OTHER_SESSION,
    NO_RECORD,
];

fn upload_line(
    name: &str,
    bytes: u64,
    digest: &str,
    media: &str,
    session: &str,
    id: &str,
) -> String {
    format!(
        "upload name={name} bytes={bytes} verified={digest} declared={digest} media={media} state=published session={session} id={id}\n"
    )
}

fn draft_line(session: &str, state: &str, name: &str, binding: &str, id: &str) -> String {
    format!("draft session={session} state={state} name={name} binding={binding} id={id}\n")
}

fn picture_upload(session: &str) -> String {
    upload_line(
        PICTURE_NAME,
        27817,
        PICTURE_DIGEST,
        "image/png",
        session,
        PICTURE_ID,
    )
}

fn file_upload(session: &str) -> String {
    upload_line(FILE_NAME, 1720, FILE_DIGEST, "text/plain", session, FILE_ID)
}

fn picture_draft(session: &str, state: &str, binding: &str) -> String {
    draft_line(session, state, PICTURE_NAME, binding, PICTURE_ID)
}

fn file_draft(session: &str, state: &str, binding: &str) -> String {
    draft_line(session, state, FILE_NAME, binding, FILE_ID)
}

/// The host's record of a run in which both files were sent and bound to a draft of the second session.
fn whole_record() -> String {
    [
        picture_upload("2"),
        file_upload("2"),
        picture_draft("2", "open", "recorded"),
        file_draft("2", "open", "recorded"),
    ]
    .concat()
}

/// The lines the driver of `platform` prints for a run in which every step ran. On the iOS Simulator the
/// Files pick may be left out (`files_reached` false), and the driver then says why it did not run.
fn driver_says(platform: &str, files_reached: bool) -> String {
    let mut says = Vec::new();
    if platform == "android" {
        says.push("the library holds the leg's own picture and file and no other row that a picker lists (2 rows: leg-test-picture.png, leg-test-file.txt)");
    }
    says.extend([
        "the phone is paired with the first host as an owner device",
        "the phone opened the first host's second session",
    ]);
    if platform == "android" {
        says.extend([
            "the system's photo picker listed one picture, the leg's own",
            "the page shows the picture as added to this draft (Added to this draft)",
            "the system's file picker listed the leg's own picture and file and no other",
            "the page shows the file as added to this draft (Added to this draft)",
            "the host wrote what its transfer journal holds of the phone's two files",
        ]);
    } else {
        says.extend([
            "the phone chose the newest picture of the system's photo picker, the one the leg added last",
            "the page shows the picture as added to this draft",
        ]);
        if files_reached {
            says.extend([
                "the system's file picker listed the leg's own file, and the phone chose it",
                "the page shows the file as added to this draft",
            ]);
        }
        says.push("the host wrote what its transfer journal holds of the phone's files");
    }
    let mut text: String = says
        .iter()
        .map(|each| format!("PAIRING {each}\n"))
        .collect();
    if platform == "ios" && !files_reached {
        text.push_str(
            "PAIRING-NOT-RUN the Files pick: the Files picker offers no Open once leg-test-file.txt is selected\n",
        );
    }
    text
}

/// What the judge said of a run: the code it returned, and each check's name and verdict.
struct Judged {
    code: Option<i32>,
    checks: Vec<(String, String)>,
    output: String,
}

impl Judged {
    /// The checks that did not pass (a failure or a pick that did not run), in the judge's order, each named
    /// by the one of `KNOWN_CHECKS` that its name starts with (a check that is none of them is `"an unknown
    /// check"`, and the output a case prints holds its name).
    fn not_passed(&self) -> Vec<&'static str> {
        self.checks
            .iter()
            .filter(|(_, verdict)| verdict != "1")
            .map(|(name, _)| {
                KNOWN_CHECKS
                    .iter()
                    .find(|known| name.starts_with(**known))
                    .copied()
                    .unwrap_or("an unknown check")
            })
            .collect()
    }

    fn verdict_of(&self, prefix: &str) -> Option<&str> {
        self.checks
            .iter()
            .find(|(name, _)| name.starts_with(prefix))
            .map(|(_, verdict)| verdict.as_str())
    }
}

/// Runs the files leg's judge, sourced from a copy of the tree as the script sources it, over the records of
/// a run: `uploaded` is the host's record (none when the host wrote none), and `driver` what the driver said.
fn judged(platform: &str, driver: &str, uploaded: Option<&str>) -> Judged {
    let directory = TempDir::new().expect("a directory");
    let root = directory.path();
    let tree = root.join("tree");
    copy_into(&tree, "scripts/lib/pairing-judge.sh");
    let harness = root.join("harness");
    fs::create_dir_all(harness.join("pick")).expect("a directory");
    fs::write(harness.join("host-value.txt"), "123456\n").expect("a record");
    fs::write(harness.join("paired.txt"), "1\n").expect("a record");
    fs::write(harness.join("pick/test-files.txt"), TEST_FILES).expect("a record");
    if let Some(text) = uploaded {
        fs::write(harness.join("uploaded-1.txt"), text).expect("a record");
    }
    let said = root.join("driver.txt");
    fs::write(&said, driver).expect("a record");
    let mut command = Command::new("/bin/bash");
    command
        .args([
            "-c",
            // As the script defines them: `say` prints a line; the log search found nothing and read a log.
            "set -uo pipefail\n\
             say() { printf '== [pairing-device] %s\\n' \"$*\"; }\n\
             logs_searched=1; logs_found=0; log_problem=''; logs_kept=''\n\
             tree=$1; harness=$2; platform=$3\n\
             . \"$tree/scripts/lib/pairing-judge.sh\"\n\
             judge_files \"$4\"\n\
             echo \"== judge returned $?\"",
            "program",
        ])
        .arg(&tree)
        .arg(&harness)
        .arg(platform)
        .arg(&said)
        .env_clear()
        .env("PATH", "/usr/bin:/bin");
    let output = to_its_end(command, SCRIPT_ENDS_WITHIN);
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    let code = text
        .lines()
        .find_map(|line| line.strip_prefix("== judge returned "))
        .and_then(|code| code.parse().ok());
    let checks = text
        .lines()
        .filter_map(|line| line.strip_prefix("== [pairing-device] check="))
        .filter_map(|line| {
            let (name, rest) = line.split_once(" ok=")?;
            let verdict = rest.split(' ').next()?;
            Some((name.to_owned(), verdict.to_owned()))
        })
        .collect();
    Judged {
        code,
        checks,
        output: text,
    }
}

/// The record the maker writes is the one the cases read the host's record against, and a run that did
/// every step passes on each system.
#[test]
fn the_files_leg_passes_a_run_whose_records_all_hold() {
    let made = TempDir::new().expect("a directory");
    let output = Command::new("python3")
        .args(["-I"])
        .arg(repository().join("scripts/lib/pairing-files.py"))
        .arg(made.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("the maker runs");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(made.path().join("test-files.txt")).expect("the record"),
        TEST_FILES
    );
    for platform in ["android", "ios"] {
        let judged = judged(
            platform,
            &driver_says(platform, true),
            Some(&whole_record()),
        );
        assert_eq!(judged.code, Some(0), "{platform}: {}", judged.output);
        assert_eq!(judged.not_passed(), Vec::<&str>::new(), "{platform}");
        assert!(judged.checks.len() >= 15, "{platform}: {}", judged.output);
    }
}

/// A pick the driver could not make is said so with its reason, and it is not a pass: the leg returns a
/// failing code, with the Files pick's line kept as `not-run`.
#[test]
fn the_files_leg_does_not_pass_when_the_files_pick_did_not_run() {
    let record = [picture_upload("2"), picture_draft("2", "open", "recorded")].concat();
    let judged = judged("ios", &driver_says("ios", false), Some(&record));
    assert_eq!(
        judged.verdict_of(FILE_NOT_RUN),
        Some("not-run"),
        "{}",
        judged.output
    );
    assert_eq!(
        (judged.code, judged.not_passed()),
        (Some(1), vec![FILE_NOT_RUN]),
        "{}",
        judged.output
    );
}

/// The host's record is the evidence: none, or one that holds neither file, fails the leg by the checks that
/// read it, however much the phone said it did.
#[test]
fn the_files_leg_fails_when_the_hosts_record_is_missing_or_empty() {
    let driver = driver_says("android", true);
    let missing = judged("android", &driver, None);
    assert_eq!(
        (missing.code, missing.not_passed()),
        (Some(1), vec![NO_RECORD]),
        "{}",
        missing.output
    );

    let empty = judged("android", &driver, Some(""));
    assert_eq!(
        (empty.code, empty.not_passed()),
        (
            Some(1),
            vec![
                VERIFIED_PICTURE,
                PICTURE_PUBLISHED,
                PICTURE_DRAFT,
                PICTURE_DRAFT_STATES,
                VERIFIED_FILE,
                FILE_NAMED,
                FILE_PUBLISHED,
                FILE_DRAFT,
                FILE_DRAFT_STATES,
                ONLY_THE_LEGS_UPLOADS
            ]
        ),
        "{}",
        empty.output
    );
}

/// A file whose size or digest is not the leg's own was not the file the leg made, whatever its name says.
#[test]
fn the_files_leg_fails_a_file_whose_size_or_digest_is_not_the_legs_own() {
    let driver = driver_says("android", true);
    let wrong_size = [
        upload_line(
            PICTURE_NAME,
            27816,
            PICTURE_DIGEST,
            "image/png",
            "2",
            PICTURE_ID,
        ),
        file_upload("2"),
        picture_draft("2", "open", "recorded"),
        file_draft("2", "open", "recorded"),
    ]
    .concat();
    let verdict = judged("android", &driver, Some(&wrong_size));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![VERIFIED_PICTURE]),
        "{}",
        verdict.output
    );

    // A digest the host verified that is another's: no upload of the picture is found, so the checks that
    // follow it by its upload fail with it.
    let other = "0".repeat(64);
    let wrong_digest = [
        upload_line(PICTURE_NAME, 27817, &other, "image/png", "2", PICTURE_ID),
        file_upload("2"),
        picture_draft("2", "open", "recorded"),
        file_draft("2", "open", "recorded"),
    ]
    .concat();
    let verdict = judged("android", &driver, Some(&wrong_digest));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (
            Some(1),
            vec![
                VERIFIED_PICTURE,
                PICTURE_PUBLISHED,
                PICTURE_DRAFT,
                PICTURE_DRAFT_STATES
            ]
        ),
        "{}",
        verdict.output
    );

    // The digest the host verified and the one the phone declared must both be the leg's own.
    let declared_differs = whole_record().replacen(
        &format!("declared={PICTURE_DIGEST}"),
        &format!("declared={other}"),
        1,
    );
    let verdict = judged("android", &driver, Some(&declared_differs));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![VERIFIED_PICTURE]),
        "{}",
        verdict.output
    );
}

/// An upload that is in another session, or a draft that is, is not the leg's own: the first host's second
/// session is where the phone was.
#[test]
fn the_files_leg_fails_an_upload_or_a_draft_in_the_wrong_session() {
    let driver = driver_says("android", true);
    let upload_elsewhere = [
        picture_upload("1"),
        file_upload("2"),
        picture_draft("2", "open", "recorded"),
        file_draft("2", "open", "recorded"),
    ]
    .concat();
    let verdict = judged("android", &driver, Some(&upload_elsewhere));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![PICTURE_PUBLISHED]),
        "{}",
        verdict.output
    );

    let draft_elsewhere = [
        picture_upload("2"),
        file_upload("2"),
        picture_draft("1", "open", "recorded"),
        file_draft("2", "open", "recorded"),
    ]
    .concat();
    let verdict = judged("android", &driver, Some(&draft_elsewhere));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![PICTURE_DRAFT, NO_OTHER_SESSION]),
        "{}",
        verdict.output
    );

    // A session the host's open list does not hold is written as none, which is no session of the leg's.
    let unlisted = [
        picture_upload("none"),
        file_upload("2"),
        picture_draft("2", "open", "recorded"),
        file_draft("2", "open", "recorded"),
    ]
    .concat();
    let verdict = judged("android", &driver, Some(&unlisted));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![PICTURE_PUBLISHED]),
        "{}",
        verdict.output
    );
}

/// A draft is the leg's own only when it is open and its binding is recorded. The leg sends no prompt, so no
/// worker has claimed a binding and no agent has been offered the file: a conflicted or orphaned draft, and a
/// binding that is failed, unknown or being offered, is not what a pick leaves.
#[test]
fn the_files_leg_fails_a_draft_or_a_binding_in_any_state_but_open_and_recorded() {
    for (draft_state, binding) in [
        ("conflicted", "recorded"),
        ("orphaned", "recorded"),
        ("open", "failed"),
        ("open", "unknown"),
        ("open", "inserting"),
        ("open", "accepted_by_agent"),
    ] {
        for platform in ["android", "ios"] {
            let record = [
                picture_upload("2"),
                file_upload("2"),
                picture_draft("2", draft_state, binding),
                file_draft("2", "open", "recorded"),
            ]
            .concat();
            let judged = judged(platform, &driver_says(platform, true), Some(&record));
            assert_eq!(
                judged.verdict_of(PICTURE_DRAFT_STATES),
                Some("0"),
                "{platform} {draft_state} {binding}: {}",
                judged.output
            );
            assert_eq!(
                (judged.code, judged.not_passed()),
                (Some(1), vec![PICTURE_DRAFT_STATES]),
                "{}",
                judged.output
            );
        }
    }
    // The file's own draft is read the same way.
    let record = [
        picture_upload("2"),
        file_upload("2"),
        picture_draft("2", "open", "recorded"),
        file_draft("2", "open", "failed"),
    ]
    .concat();
    let verdict = judged("ios", &driver_says("ios", true), Some(&record));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![FILE_DRAFT_STATES]),
        "{}",
        verdict.output
    );
}

/// A draft holds the file it was made for: it is found by the upload's own identifier, so a draft that
/// holds another upload of the same name does not stand for it.
#[test]
fn the_files_leg_finds_a_files_draft_by_the_uploads_identifier() {
    let record = [
        picture_upload("2"),
        file_upload("2"),
        draft_line(
            "2",
            "open",
            PICTURE_NAME,
            "recorded",
            "ffffffffffffffffffffffffffffffff",
        ),
        file_draft("2", "open", "recorded"),
    ]
    .concat();
    let verdict = judged("android", &driver_says("android", true), Some(&record));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![PICTURE_DRAFT, PICTURE_DRAFT_STATES]),
        "{}",
        verdict.output
    );
}

/// The host holds the leg's two uploads and no other of the phone.
#[test]
fn the_files_leg_fails_an_upload_of_the_phone_that_is_not_the_legs() {
    let extra = upload_line(
        "another.txt",
        10,
        &"1".repeat(64),
        "text/plain",
        "2",
        "2f2e2d2c2b2a29282726252423222120",
    );
    let record = [whole_record(), extra].concat();
    let judged = judged("android", &driver_says("android", true), Some(&record));
    assert_eq!(
        (judged.code, judged.not_passed()),
        (Some(1), vec![ONLY_THE_LEGS_UPLOADS]),
        "{}",
        judged.output
    );
    assert!(
        judged.output.contains("3 uploads, expected 2"),
        "{}",
        judged.output
    );
}

/// The iOS picker keeps a picture's own name, so the host's name for it is compared there. Android's photo
/// picker names a picture by its media id, so on Android the name is shown and not compared.
#[test]
fn the_files_leg_compares_a_pictures_name_on_ios_and_not_on_android() {
    let renamed = whole_record().replacen(
        &format!("upload name={PICTURE_NAME}"),
        "upload name=29.png",
        1,
    );
    let verdict = judged("ios", &driver_says("ios", true), Some(&renamed));
    assert_eq!(
        (verdict.code, verdict.not_passed()),
        (Some(1), vec![PICTURE_NAMED]),
        "{}",
        verdict.output
    );
    let android = judged("android", &driver_says("android", true), Some(&renamed));
    assert_eq!(android.code, Some(0), "{}", android.output);
    assert_eq!(
        android.verdict_of(PICTURE_NAMED),
        None,
        "{}",
        android.output
    );
}

/// The files leg clears the media rows of the device its driver is given, so the script starts that emulator
/// read-only, so that nothing cleared outlives the run, and leaves the driver the mark that says so, naming
/// the serial it started. No other leg of the script does either.
#[test]
fn the_files_leg_starts_its_emulator_read_only_and_marks_it_for_the_driver() {
    let on_a_device_of_its_own = &Setup {
        boots_as: Some(KALAREACH),
        ..Setup::default()
    };
    let files = run_with(
        pairing_script(),
        &[KALAREACH],
        None,
        &[("KR_PAIRING_LEG", "files")],
        on_a_device_of_its_own,
    );
    assert!(
        files.calling_contains("emulator", "-read-only"),
        "{}",
        files.calls.join("\n")
    );
    assert!(
        files
            .calls
            .iter()
            .any(|call| call.starts_with("mark emulator-")),
        "the driver was left no mark\n{}",
        files.calls.join("\n")
    );
    for leg in ["", "sessions"] {
        let other = run_with(
            pairing_script(),
            &[KALAREACH],
            None,
            &[("KR_PAIRING_LEG", leg)],
            on_a_device_of_its_own,
        );
        assert_eq!(other.started().len(), 1, "{leg:?}: {:?}", other.started());
        assert!(
            !other.calling_contains("emulator", "-read-only"),
            "{leg:?}: {}",
            other.calls.join("\n")
        );
        assert!(
            !other.calls.iter().any(|call| call.starts_with("mark ")),
            "{leg:?}: {}",
            other.calls.join("\n")
        );
    }
}

// ---- The push script's run folder, its scan and the end of its device ------------------------------

fn push_script() -> &'static Script {
    SCRIPTS
        .iter()
        .find(|script| script.path == "scripts/e2e-push-device.sh")
        .expect("the push script")
}

/// The driver's `start` makes the state folder and answers; its `stop` ends everything.
const DRIVER_STARTS: &str = r#"mkdir -p "$state"; echo '{"step":"start","name":"push","origin":"http://127.0.0.1:1","migrated":0}'; exit 0"#;
const DRIVER_STOPS: &str = r#"echo '{"step":"stop","stopped":["push"]}'; exit 0"#;

/// A run of the push script on a machine that has KalaReach's device, which boots, takes the
/// package and gets as far as the host, which the stand-in does not start.
fn push_run(setup: Setup) -> Run {
    push_run_with(setup, &[])
}

/// [`push_run`] with more of the script's environment.
fn push_run_with(setup: Setup, extra: &[(&str, &str)]) -> Run {
    run_with(
        push_script(),
        &[KALAREACH],
        None,
        extra,
        &Setup {
            boots_as: Some(KALAREACH),
            ..setup
        },
    )
}

/// The run folders a push script run left in the case's own temporary folder.
fn kept_run_folders(run: &Run) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(run.directory.path().join("scratch"))
        .expect("the case's temporary folder")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("kr-push-device."))
        })
        .collect();
    found.sort();
    found
}

/// Whether the line in which the push script says that it kept its run folder says `field`. The line
/// gives the exit status and, for each condition of the folder's removal, whether it held
/// (`device ended: no`, `scan clean: 1`), so a case that names a field names the one condition
/// that kept the folder or the one that held.
fn kept_says(run: &Run, field: &str) -> bool {
    run.output
        .lines()
        .any(|line| line.contains("the run's folder is kept:") && line.contains(field))
}

fn push_artefacts(run: &Run) -> PathBuf {
    run.directory
        .path()
        .join("scratch/artefacts/push-device-android")
}

fn adb_calls_containing(run: &Run, word: &str) -> usize {
    run.calls
        .iter()
        .filter(|call| call.starts_with("adb ") && call.contains(word))
        .count()
}

#[test]
fn a_run_that_ended_early_stops_the_gateway_then_scans_then_ends_the_device_and_keeps_its_folder() {
    let run = push_run(Setup {
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(run.status, Some(2), "{}", run.output);
    let stop = run
        .calls
        .iter()
        .position(|call| {
            call.starts_with("node ") && call.contains("local-restore.mjs stop --state")
        })
        .expect("the gateway was stopped");
    let scan = run
        .calls
        .iter()
        .position(|call| call.starts_with("python3 ") && call.contains("push-scan.py"))
        .expect("the scan ran");
    let uninstall = run
        .calls
        .iter()
        .rposition(|call| call.starts_with("adb ") && call.contains(" uninstall "))
        .expect("the application was uninstalled");
    let kill = run
        .calls
        .iter()
        .position(|call| call.starts_with("adb ") && call.contains("emu kill"))
        .expect("the emulator was asked to stop");
    assert!(
        stop < scan && scan < uninstall && uninstall < kill,
        "the order of the calls: {:?}",
        run.calls
    );
    assert!(
        run.calls.iter().all(|call| !call.contains("-wipe-data")),
        "no device is wiped: {:?}",
        run.calls
    );
    assert_eq!(
        kept_run_folders(&run).len(),
        1,
        "a run that failed keeps its folder, though it ended everything: {}",
        run.output
    );
    for field in [
        "processes ended: 1",
        "gateway stopped: 1",
        "launcher ended: 1",
        "scan clean: 1",
        "device ended: 1",
        "simulator deleted: 1",
    ] {
        assert!(
            kept_says(&run, field),
            "the line that names the kept folder does not say `{field}`: {}",
            run.output
        );
    }
}

#[test]
fn an_output_folder_or_log_that_is_a_link_is_refused_before_the_script_writes_or_starts_anything() {
    for linked in [LinkedOutput::Folder, LinkedOutput::Log] {
        let run = push_run(Setup {
            linked_output: Some(linked),
            driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
            ..Setup::default()
        });
        assert_eq!(run.status, Some(2), "{linked:?}: {}", run.output);
        assert!(
            run.output.contains("is a link"),
            "{linked:?}: {}",
            run.output
        );
        assert!(
            run.calls.iter().all(|call| !call.starts_with("adb ")
                && !call.starts_with("emulator ")
                && !call.starts_with("node ")),
            "{linked:?}: nothing was started: {:?}",
            run.calls
        );
        let elsewhere = run.directory.path().join("elsewhere");
        assert_eq!(
            fs::read_to_string(elsewhere.join("victim.txt")).expect("the case's own file"),
            "keep",
            "{linked:?}: nothing was written through the link"
        );
        let mut names: Vec<String> = fs::read_dir(&elsewhere)
            .expect("the folder")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["victim.txt"], "{linked:?}: nothing was made in it");
        assert!(
            kept_run_folders(&run).is_empty(),
            "{linked:?}: no run folder was made"
        );
    }
}

#[test]
fn a_gateway_that_does_not_stop_keeps_the_run_folder_and_the_script_says_where_and_fails() {
    let run = push_run(Setup {
        driver: Some((
            DRIVER_STARTS,
            r#"echo '{"step":"stop","running":[{"name":"push","group":4242,"why":"members-remain"}]}'; exit 1"#,
        )),
        ..Setup::default()
    });
    let kept = kept_run_folders(&run);
    assert_eq!(kept.len(), 1, "the folder stays: {kept:?}\n{}", run.output);
    assert!(
        matches!(run.status, Some(code) if code != 0),
        "{:?}\n{}",
        run.status,
        run.output
    );
    assert!(
        run.output.contains(&kept[0].display().to_string()),
        "the folder's path is said:\n{}",
        run.output
    );
    assert!(run.output.contains("members-remain"), "{}", run.output);
}

#[test]
fn the_gateways_stop_is_tried_whenever_its_state_folder_exists_and_not_when_it_does_not() {
    let made = push_run(Setup {
        driver: Some((r#"mkdir -p "$state"; exit 1"#, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert!(
        made.calls.iter().any(
            |call| call.starts_with("node ") && call.contains("local-restore.mjs stop --state")
        ),
        "a gateway that failed to start after it made its state is still stopped: {:?}",
        made.calls
    );
    let none = push_run(Setup {
        driver: Some(("exit 1", DRIVER_STOPS)),
        ..Setup::default()
    });
    assert!(
        !none
            .calls
            .iter()
            .any(|call| call.contains("local-restore.mjs stop")),
        "no state folder, nothing to stop: {:?}",
        none.calls
    );
}

#[test]
fn a_file_with_a_mark_is_not_copied_to_the_artefacts_and_keeps_the_run_folder() {
    let word = format!("{}:{}", "a".repeat(20), "B".repeat(120));
    let marked = push_run(Setup {
        driver: Some((
            &format!("echo registration_token={word}; exit 1"),
            DRIVER_STOPS,
        )),
        ..Setup::default()
    });
    assert!(
        matches!(marked.status, Some(code) if code != 0),
        "{:?}\n{}",
        marked.status,
        marked.output
    );
    assert!(
        marked
            .output
            .contains("scan hit file=gateway-start.json kind=token-shape"),
        "{}",
        marked.output
    );
    assert!(
        !marked.output.contains(&"B".repeat(120)),
        "no value is printed"
    );
    assert!(push_artefacts(&marked).join("run.log").exists());
    assert!(!push_artefacts(&marked).join("gateway-start.json").exists());
    assert_eq!(kept_run_folders(&marked).len(), 1, "{}", marked.output);
    assert!(
        kept_says(&marked, "scan clean: no"),
        "the scan kept a file back, so the folder stays for that: {}",
        marked.output
    );

    let clean = push_run(Setup {
        driver: Some(("echo nothing; exit 1", DRIVER_STOPS)),
        ..Setup::default()
    });
    assert!(
        push_artefacts(&clean).join("gateway-start.json").exists(),
        "a clean file is copied:\n{}",
        clean.output
    );
    assert!(
        kept_says(&clean, "scan clean: 1"),
        "a scan that copied every file says so: {}",
        clean.output
    );
}

#[test]
fn only_an_application_this_run_installed_is_uninstalled_and_its_absence_is_read() {
    let refused = push_run(Setup {
        installs_fail: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(
        adb_calls_containing(&refused, " uninstall "),
        1,
        "only the one before the install: {:?}",
        refused.calls
    );
    let installed = push_run(Setup {
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(
        adb_calls_containing(&installed, " uninstall "),
        2,
        "{:?}",
        installed.calls
    );
    assert!(
        adb_calls_containing(&installed, "pm list packages") >= 1,
        "{:?}",
        installed.calls
    );
    let stays = push_run(Setup {
        package_stays: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(kept_run_folders(&stays).len(), 1, "{}", stays.output);
    assert!(
        kept_says(&stays, "device ended: no"),
        "the application that is still on the device keeps the folder: {}",
        stays.output
    );
    assert!(
        matches!(stays.status, Some(code) if code != 0) && stays.output.contains("is still on"),
        "{:?}\n{}",
        stays.status,
        stays.output
    );
}

#[test]
fn an_emulator_that_is_still_up_after_it_was_asked_to_stop_keeps_the_run_folder() {
    let run = push_run(Setup {
        emulator_stays: true,
        emulator_ignores_term: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(kept_run_folders(&run).len(), 1, "{}", run.output);
    assert!(
        kept_says(&run, "device ended: no"),
        "an emulator that is still up keeps the folder: {}",
        run.output
    );
    assert!(
        matches!(run.status, Some(code) if code != 0) && run.output.contains("has not ended"),
        "{:?}\n{}",
        run.status,
        run.output
    );
}

#[test]
fn a_serial_that_is_still_listed_after_its_emulator_process_ended_keeps_the_run_folder() {
    let run = push_run(Setup {
        emulator_stays: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(kept_run_folders(&run).len(), 1, "{}", run.output);
    assert!(
        kept_says(&run, "device ended: no"),
        "a serial that is still listed keeps the folder: {}",
        run.output
    );
    assert!(
        matches!(run.status, Some(code) if code != 0) && run.output.contains("is still listed"),
        "{:?}\n{}",
        run.status,
        run.output
    );
}

#[test]
fn an_emulator_that_does_not_end_with_its_script_is_ended_by_the_number_the_script_started_it_with()
{
    let run = push_run(Setup {
        emulator_stays: true,
        emulator_outlives_parent: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert!(
        run.directory.path().join("emulator-terminated").exists(),
        "the script asked the process it started to end:\n{}",
        run.output
    );
    assert!(
        kept_says(&run, "device ended: 1"),
        "the emulator the script ended by its number is ended: {}",
        run.output
    );
}

/// The calls to the debug bridge that are not reads: what installs, sets or stops something.
fn changes_to_the_device(run: &Run) -> Vec<&String> {
    run.calls
        .iter()
        .filter(|call| call.starts_with("adb ") && !only_reads(call))
        .collect()
}

#[test]
fn an_emulator_whose_process_ended_and_whose_serial_another_device_took_is_not_touched() {
    let run = push_run(Setup {
        emulator_ends_after_check: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(run.status, Some(3), "{}", run.output);
    assert!(
        run.output.contains("process ended while the name"),
        "{}",
        run.output
    );
    let changes = changes_to_the_device(&run);
    assert!(
        changes.is_empty(),
        "nothing is installed, set or stopped on a serial once the process that held it has ended: {changes:?}\n{}",
        run.output
    );
    assert!(
        kept_says(&run, "device ended: 1"),
        "an emulator whose process ended is ended: {}",
        run.output
    );
}

#[test]
fn an_emulator_whose_process_ends_right_after_the_check_is_sent_nothing_and_its_serial_is_not_read()
{
    let run = push_run(Setup {
        emulator_ends_at_uninstall: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    let first = run
        .calls
        .iter()
        .position(|call| call.starts_with("adb ") && call.contains(" uninstall "))
        .expect("the script's first call to the device after the check");
    let after: Vec<&String> = run.calls[first + 1..]
        .iter()
        .filter(|call| call.starts_with("adb "))
        .collect();
    assert!(
        after.is_empty(),
        "nothing is sent to the serial, and its list is not read, once the process that held it has ended: {after:?}\n{}",
        run.output
    );
    assert!(
        matches!(run.status, Some(code) if code != 0),
        "{:?}\n{}",
        run.status,
        run.output
    );
    assert!(
        kept_says(&run, "device ended: 1"),
        "an emulator whose process ended is ended: {}",
        run.output
    );
}

#[test]
fn an_emulator_whose_process_ends_during_the_cleanup_is_sent_nothing_more() {
    let run = push_run(Setup {
        emulator_ends_in_cleanup: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    let forwards = run
        .calls
        .iter()
        .position(|call| call.starts_with("adb ") && call.contains("reverse --remove-all"))
        .expect("the script's end began with the forwards");
    let after: Vec<&String> = run.calls[forwards + 1..]
        .iter()
        .filter(|call| call.starts_with("adb ") && !only_reads(call))
        .collect();
    assert!(
        after.is_empty(),
        "nothing is sent to the serial once the process that held it has ended: {after:?}\n{}",
        run.output
    );
    assert_eq!(kept_run_folders(&run).len(), 1, "{}", run.output);
    assert!(
        kept_says(&run, "device ended: no"),
        "an absence that could not be read keeps the folder: {}",
        run.output
    );
    assert!(
        matches!(run.status, Some(code) if code != 0)
            && run.output.contains("its absence could not be read"),
        "{:?}\n{}",
        run.status,
        run.output
    );
}

#[test]
fn an_emulator_that_was_not_shown_to_be_ours_is_ended_by_the_number_the_script_started_it_with() {
    let run = run_with(
        push_script(),
        &[KALAREACH],
        None,
        &[],
        &Setup {
            boots_as: Some(OTHERS[0]),
            emulator_outlives_parent: true,
            driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
            ..Setup::default()
        },
    );
    assert_eq!(run.status, Some(3), "{}", run.output);
    assert!(
        run.directory.path().join("emulator-terminated").exists(),
        "the script asked the process it started to end:\n{}",
        run.output
    );
    let changes = changes_to_the_device(&run);
    assert!(
        changes.is_empty(),
        "nothing is sent to a device that is not KalaReach's: {changes:?}"
    );
}

#[test]
fn a_device_that_does_not_answer_a_read_is_not_taken_to_be_clear_of_the_application_or_the_serial()
{
    let packages = push_run(Setup {
        package_query_fails: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(kept_run_folders(&packages).len(), 1, "{}", packages.output);
    assert!(
        kept_says(&packages, "device ended: no"),
        "a package list that fails keeps the folder: {}",
        packages.output
    );
    assert!(
        packages.output.contains("its absence could not be read"),
        "{}",
        packages.output
    );
    let empty = push_run(Setup {
        package_query_empty: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(kept_run_folders(&empty).len(), 1, "{}", empty.output);
    assert!(
        kept_says(&empty, "device ended: no"),
        "an empty package list keeps the folder: {}",
        empty.output
    );
    assert!(
        empty.output.contains("its absence could not be read"),
        "{}",
        empty.output
    );
    let devices = push_run(Setup {
        devices_fail: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(kept_run_folders(&devices).len(), 1, "{}", devices.output);
    assert!(
        kept_says(&devices, "device ended: no"),
        "a list of devices that fails keeps the folder: {}",
        devices.output
    );
    assert!(
        devices.output.contains("could not be listed"),
        "{}",
        devices.output
    );
}

#[test]
fn a_host_that_does_not_end_when_asked_keeps_the_run_folder_and_the_script_says_so() {
    let run = push_run(Setup {
        host_ignores_term: true,
        driver: Some((DRIVER_STARTS, DRIVER_STOPS)),
        ..Setup::default()
    });
    assert_eq!(kept_run_folders(&run).len(), 1, "{}", run.output);
    assert!(
        kept_says(&run, "processes ended: no"),
        "a process of the run that did not end keeps the folder: {}",
        run.output
    );
    assert!(
        matches!(run.status, Some(code) if code != 0)
            && run.output.contains("a process of this run has not ended"),
        "{:?}\n{}",
        run.status,
        run.output
    );
}

#[test]
fn what_the_gateways_stop_answered_is_said_in_plain_words_and_never_as_it_came() {
    let word = format!("{}:{}", "a".repeat(20), "B".repeat(120));
    let run = push_run(Setup {
        driver: Some((
            DRIVER_STARTS,
            &format!(
                r#"echo '{{"step":"stop","running":[{{"name":"push","group":4242,"why":"{word}"}}],"detail":"{word}"}}'; exit 1"#
            ),
        )),
        ..Setup::default()
    });
    assert!(
        run.output.contains("name=push group=4242 why=unreadable"),
        "{}",
        run.output
    );
    let log = fs::read_to_string(push_artefacts(&run).join("run.log")).expect("the run's log");
    for (where_, text) in [("the terminal", &run.output), ("the run's log", &log)] {
        assert!(
            !text.contains(&"B".repeat(120)),
            "no part of the answer is in {where_}"
        );
    }
    assert!(
        !push_artefacts(&run).join("gateway-stop.json").exists(),
        "the answer holds a mark, so it is not copied"
    );
    // The driver's own longest refusal is a plain word and is said as it is.
    let refusal = push_run(Setup {
        driver: Some((
            DRIVER_STARTS,
            r#"echo '{"step":"stop","running":[{"name":"push","group":4242,"why":"leader-gone-members-remain"}]}'; exit 1"#,
        )),
        ..Setup::default()
    });
    assert!(
        refusal
            .output
            .contains("name=push group=4242 why=leader-gone-members-remain"),
        "{}",
        refusal.output
    );
}

#[test]
fn the_scans_own_cases_pass() {
    let done = Command::new("/usr/bin/python3")
        .args(["-I", "scripts/lib/push-scan-check.py"])
        .current_dir(repository())
        .output()
        .expect("python3 runs");
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
}

// ---- The virtual device of the run that sends through a real provider ----------------------------

const PUSH_AVD: &str = "KalaReach_API_36_Play_Push";

/// What `function` of the AVD library answers for an emulator that lists `listed`, with
/// `KR_ANDROID_AVD` as `named` says: its status, what it printed, and what the emulator was asked.
fn avd_function(
    function: &str,
    listed: &[&str],
    named: Option<&str>,
) -> (Option<i32>, String, Vec<String>) {
    let directory = TempDir::new().expect("a directory");
    let record = directory.path().join("calls.log");
    fs::write(&record, "").expect("a record");
    let emulator = directory.path().join("emulator");
    fs::write(
        &emulator,
        format!(
            "#!/bin/sh\necho \"emulator $*\" >>\"{}\"\n[ \"$1\" = -list-avds ] && printf '%s\\n' {}\nexit 0\n",
            record.display(),
            listed.iter().map(|name| format!("'{name}'")).collect::<Vec<_>>().join(" ")
        ),
    )
    .expect("an emulator");
    fs::set_permissions(&emulator, fs::Permissions::from_mode(0o755)).expect("runs");
    let mut command = Command::new("/bin/bash");
    command
        .args([
            "-c",
            &format!(". scripts/lib/android-avd.sh; {function} \"$1\""),
            "avd",
        ])
        .arg(&emulator)
        .current_dir(repository())
        .env_clear()
        .env("PATH", "/usr/bin:/bin");
    if let Some(name) = named {
        command.env("KR_ANDROID_AVD", name);
    }
    let done = command.output().expect("bash runs");
    let mut text = String::from_utf8_lossy(&done.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&done.stderr));
    let calls = fs::read_to_string(&record)
        .expect("the record")
        .lines()
        .map(str::to_string)
        .collect();
    (done.status.code(), text, calls)
}

#[test]
fn the_real_provider_run_takes_only_its_own_device_and_the_shared_one_stays_the_other_scripts() {
    let listed = [OTHERS[0], KALAREACH, PUSH_AVD, OTHERS[1]];
    let (status, text, _) = avd_function("kr_android_push_avd", &listed, None);
    assert_eq!((status, text.trim()), (Some(0), PUSH_AVD));
    let (status, text, _) = avd_function("kr_android_avd", &listed, None);
    assert_eq!((status, text.trim()), (Some(0), KALAREACH));
}

#[test]
fn the_real_provider_run_names_its_device_and_starts_nothing_when_it_is_not_listed() {
    let (status, text, calls) = avd_function("kr_android_push_avd", &[KALAREACH, OTHERS[0]], None);
    assert_eq!(status, Some(3), "{text}");
    assert!(text.contains(PUSH_AVD), "it names its device: {text}");
    assert!(
        calls.iter().all(|call| call == "emulator -list-avds"),
        "it only asked for the list: {calls:?}"
    );
}

#[test]
fn the_real_provider_run_refuses_the_shared_device_and_every_other_by_environment() {
    for other in [KALAREACH, OTHERS[0]] {
        let (status, text, calls) =
            avd_function("kr_android_push_avd", &[KALAREACH, PUSH_AVD], Some(other));
        assert_eq!(status, Some(3), "{other}: {text}");
        assert!(text.contains(other), "it names {other}: {text}");
        assert!(
            calls.is_empty(),
            "it asked nothing of the emulator: {calls:?}"
        );
    }
    let (status, text, _) = avd_function(
        "kr_android_push_avd",
        &[KALAREACH, PUSH_AVD],
        Some(PUSH_AVD),
    );
    assert_eq!((status, text.trim()), (Some(0), PUSH_AVD));
    // The shared device's function still refuses the push device by environment.
    let (status, _, _) = avd_function("kr_android_avd", &[KALAREACH, PUSH_AVD], Some(PUSH_AVD));
    assert_eq!(status, Some(3));
}

// ---- The gateway's launcher is a job of the push script ------------------------------------------

/// The holding launcher: it names its origin, holds while the deployment serves, and when the stop
/// has been asked for prints its last line and goes. It marks its end in the case's own folder.
const HOLDS: &str = r#"mkdir -p "$state"; echo '{"step":"start","name":"push","origin":"http://127.0.0.1:1","migrated":0,"holder":true}'; n=0; while [ ! -e "$state/stopped" ] && [ "$n" -lt 150 ]; do sleep 0.1; n=$((n + 1)); done; echo '{"step":"start","ended":true,"clean":true,"reason":"stop","strays":[],"left":[]}'; if [ -e "$state/stopped" ]; then : >"$TMPDIR/holder-ended"; else : >"$TMPDIR/holder-cap"; fi; exit 0"#;
const HOLDS_STOPS: &str =
    r#": >"$state/stopped"; echo '{"step":"stop","stopped":["push"]}'; exit 0"#;

/// A launcher that prints its last line when the stop is asked for and then stays for as long as the
/// script that started it lives (at most 30 s), saying in the case's folder which of the two ended it.
const LINGERS: &str = r#"mkdir -p "$state"; echo '{"step":"start","name":"push","origin":"http://127.0.0.1:1","migrated":0,"holder":true}'; n=0; while [ ! -e "$state/stopped" ] && [ "$n" -lt 150 ]; do sleep 0.1; n=$((n + 1)); done; echo '{"step":"start","ended":true,"clean":true,"reason":"stop","strays":[],"left":[]}'; n=0; while kill -0 "$PPID" 2>/dev/null && [ "$n" -lt 300 ]; do sleep 0.1; n=$((n + 1)); done; if kill -0 "$PPID" 2>/dev/null; then echo cap >"$TMPDIR/holder-gone"; else echo parent-gone >"$TMPDIR/holder-gone"; fi; exit 0"#;

/// A launcher that makes its state and prints nothing until the stop is asked for.
const SLOW: &str = r#"mkdir -p "$state"; n=0; while [ ! -e "$state/stopped" ] && [ "$n" -lt 150 ]; do sleep 0.1; n=$((n + 1)); done; echo '{"step":"start","ended":true,"clean":true,"reason":"stop","strays":[],"left":[]}'; if [ -e "$state/stopped" ]; then : >"$TMPDIR/holder-ended"; else : >"$TMPDIR/holder-cap"; fi; exit 1"#;

/// A launcher that prints nothing until the stop is asked for, then prints its last line and stays
/// for as long as the script that started it lives (at most 30 s), saying in the case's folder which
/// of the two ended it.
const SLOW_STAYS: &str = r#"mkdir -p "$state"; n=0; while [ ! -e "$state/stopped" ] && [ "$n" -lt 150 ]; do sleep 0.1; n=$((n + 1)); done; echo '{"step":"start","ended":true,"clean":true,"reason":"stop","strays":[],"left":[]}'; n=0; while kill -0 "$PPID" 2>/dev/null && [ "$n" -lt 300 ]; do sleep 0.1; n=$((n + 1)); done; if kill -0 "$PPID" 2>/dev/null; then echo cap >"$TMPDIR/holder-gone"; else echo parent-gone >"$TMPDIR/holder-gone"; fi; exit 1"#;

fn scratch_file(run: &Run, name: &str) -> Option<String> {
    fs::read_to_string(run.directory.path().join("scratch").join(name)).ok()
}

fn node_calls(run: &Run) -> Vec<&String> {
    run.calls
        .iter()
        .filter(|call| call.starts_with("node ") && call.contains("local-restore.mjs"))
        .collect()
}

#[test]
fn a_holding_launcher_is_stopped_and_ended_by_the_scripts_own_stop() {
    let run = push_run(Setup {
        driver: Some((HOLDS, HOLDS_STOPS)),
        ..Setup::default()
    });
    assert_eq!(run.status, Some(2), "{}", run.output);
    let calls = node_calls(&run);
    assert!(
        calls.iter().any(|call| call.contains(" start --state")),
        "the gateway was started: {calls:?}"
    );
    assert!(
        calls.iter().any(|call| call.contains(" stop --state")),
        "the gateway was stopped: {calls:?}"
    );
    assert!(
        calls
            .iter()
            .all(|call| !call.contains("--held") && !call.contains("--remove")),
        "the script passes neither --held nor --remove: {calls:?}"
    );
    assert!(
        scratch_file(&run, "holder-ended").is_some() && scratch_file(&run, "holder-cap").is_none(),
        "the launcher was not ended by the script's stop\n{}",
        run.output
    );
    assert_eq!(
        kept_run_folders(&run).len(),
        1,
        "a run that failed keeps its folder, whatever its launcher did: {}",
        run.output
    );
}

#[test]
fn a_launcher_that_prints_its_last_line_and_stays_keeps_the_run_folder_and_is_not_waited_for() {
    let run = push_run_with(
        Setup {
            driver: Some((LINGERS, HOLDS_STOPS)),
            ..Setup::default()
        },
        &[("KR_LAUNCHER_END_SECONDS", "2")],
    );
    assert!(
        matches!(run.status, Some(code) if code != 0),
        "{:?}\n{}",
        run.status,
        run.output
    );
    assert!(
        run.output.contains("the gateway's launcher did not end"),
        "{}",
        run.output
    );
    assert!(
        run.output.contains("raw/gateway-start.json)"),
        "the deadline names the launcher's output file: {}",
        run.output
    );
    assert_eq!(
        kept_run_folders(&run).len(),
        1,
        "the folder stays: {}",
        run.output
    );
    let gone = run.directory.path().join("scratch/holder-gone");
    let begun = Instant::now();
    while !gone.exists() && begun.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        scratch_file(&run, "holder-gone").as_deref(),
        Some("parent-gone\n"),
        "the script ended while the launcher was still there and did not wait for it"
    );
}

#[test]
fn a_start_that_is_not_answered_and_whose_launcher_stays_keeps_the_run_folder_and_is_not_waited_for()
 {
    let run = push_run_with(
        Setup {
            driver: Some((SLOW_STAYS, HOLDS_STOPS)),
            ..Setup::default()
        },
        &[
            ("KR_LAUNCHER_READY_SECONDS", "1"),
            ("KR_LAUNCHER_END_SECONDS", "2"),
        ],
    );
    assert!(
        matches!(run.status, Some(code) if code != 0),
        "{:?}\n{}",
        run.status,
        run.output
    );
    assert!(
        run.output.contains("the gateway's launcher did not end"),
        "{}",
        run.output
    );
    assert_eq!(
        kept_run_folders(&run).len(),
        1,
        "the folder stays: {}",
        run.output
    );
    let gone = run.directory.path().join("scratch/holder-gone");
    let begun = Instant::now();
    while !gone.exists() && begun.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        scratch_file(&run, "holder-gone").as_deref(),
        Some("parent-gone\n"),
        "the script ended while the launcher was still there and did not wait for it"
    );
}

/// How long the script waits for the launcher's first line in the case below. That case is about a
/// start that fails while the launcher's state folder exists when the bound ends, so that the stop
/// reaches the launcher. The script counts whole seconds and tests the deadline before its first
/// `sleep 0.2`, so a bound of N ends after more than N - 1 s and before a little over N + 0.2 s
/// from the launcher's start; a bound of 1 can end at that first test, some milliseconds after the
/// start. The value of 5 gives the launcher more than 4 s to make its folder; it does not prove
/// that the folder exists.
const NOT_ANSWERED_READY_SECONDS: &str = "5";

#[test]
fn a_start_that_is_not_answered_in_time_is_stopped_and_ended_and_the_folder_stays() {
    let ended = push_run_with(
        Setup {
            driver: Some((SLOW, HOLDS_STOPS)),
            ..Setup::default()
        },
        &[("KR_LAUNCHER_READY_SECONDS", NOT_ANSWERED_READY_SECONDS)],
    );
    assert!(
        ended.output.contains("the gateway did not start"),
        "{}",
        ended.output
    );
    assert!(
        scratch_file(&ended, "holder-ended").is_some()
            && scratch_file(&ended, "holder-cap").is_none(),
        "the launcher of a start that timed out was not stopped and ended by the script\n{}",
        ended.output
    );
    assert_eq!(
        kept_run_folders(&ended).len(),
        1,
        "a start that failed keeps the folder, though its launcher was stopped and ended: {}",
        ended.output
    );
    assert!(
        ended.output.contains("launcher ended: 1"),
        "the launcher of a start that failed is waited for before the folder is judged: {}",
        ended.output
    );

    let refused = push_run_with(
        Setup {
            driver: Some((
                SLOW,
                r#": >"$state/stopped"; echo '{"step":"stop","running":[{"name":"push","group":4242,"why":"members-remain"}]}'; exit 1"#,
            )),
            ..Setup::default()
        },
        &[("KR_LAUNCHER_READY_SECONDS", NOT_ANSWERED_READY_SECONDS)],
    );
    assert_eq!(
        kept_run_folders(&refused).len(),
        1,
        "a stop that failed keeps the folder: {}",
        refused.output
    );
}
