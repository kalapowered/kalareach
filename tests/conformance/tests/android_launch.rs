//! `scripts/android-app-launch.sh` on a device whose application's process ends.
//!
//! The script is run as committed against `adb` and a debugging endpoint that
//! `tests/fixtures/android-launch/device.py` stands in for: no emulator starts, and the script's
//! own steps, its page check over the debugging protocol and its reading of the screen all run. The
//! logs a device wrote as the application's process ended are real ones, each cut to the end of the
//! process and to 300 columns a line (one leaves out the tombstone the crash wrote in its middle):
//! two from hosted runners, whose low-memory killer ended the application and its web view's
//! renderer, and two from an emulator, where the application crashed, so what the script says of
//! how a process ended is held to the real thing. Every case decides by what the script says and
//! keeps, never by how long it took: the deadline is long, so a script that waits out a process
//! that is gone fails on its message. The two cases about the deadline itself decide by the call
//! that was ended and by how many questions the device was asked, on a clock the case moves by hand.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/android-launch")
}

/// The debugging endpoint of the stand-in device, stopped when it goes out of scope.
struct Endpoint(Child);

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How long a case lets the script run before it calls it hung and ends it. Only a script that does
/// not end by itself reaches it; nothing is decided by it.
const RUN_LIMIT: Duration = Duration::from_secs(180);

/// What the stand-in device's log holds when a case gives none: one line from hours before any look,
/// as the log of a device that has been up for a while begins.
const BOOT_LOG: &str = "2026-11-28 06:00:00.000   500   500 I boot_progress_ams_ready: 40000\n";

/// What a run of the script said and kept.
struct Launch {
    output: String,
    status: Option<i32>,
    screenshot: PathBuf,
    state: PathBuf,
    _directory: TempDir,
}

impl Launch {
    /// The number a state file of the stand-in device holds when the run ended.
    fn count(&self, name: &str) -> u32 {
        fs::read_to_string(self.state.join(name))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }

    /// The width and height the screenshot's PNG header states, when it is a PNG.
    fn picture(&self) -> Option<(u32, u32)> {
        let bytes = fs::read(&self.screenshot).ok()?;
        if bytes.get(..8)? != b"\x89PNG\r\n\x1a\n" {
            return None;
        }
        let number = |from: usize| {
            Some(u32::from_be_bytes(
                bytes.get(from..from + 4)?.try_into().ok()?,
            ))
        };
        Some((number(16)?, number(20)?))
    }
}

/// Runs the script on a device whose application has the process `pid`, which ends at `ends` (see
/// `device.py`) with the lines of `ending_log` in the device's log.
fn launch(pid: &str, ending_log: &str, ends: &str) -> Launch {
    launch_with(pid, ending_log, ends, &[])
}

/// The same, on a device with the further state files `state_files` name, each with its contents
/// (see `device.py`).
fn launch_with(pid: &str, ending_log: &str, ends: &str, state_files: &[(&str, &str)]) -> Launch {
    launch_with_deadline(pid, ending_log, ends, state_files, 60, false)
}

/// The same, with the script's deadline `deadline` seconds. On a clock that the case moves by hand
/// when `moved_by_hand`: the script's `date` reads it and its `sleep` moves it, so that a wait of
/// seconds takes no time.
fn launch_with_deadline(
    pid: &str,
    ending_log: &str,
    ends: &str,
    state_files: &[(&str, &str)],
    deadline: u32,
    moved_by_hand: bool,
) -> Launch {
    let directory = TempDir::new().expect("a directory");
    let root = directory.path();
    let state = root.join("state");
    let tools = root.join("tools");
    fs::create_dir_all(&state).expect("a directory");
    fs::create_dir_all(&tools).expect("a directory");
    fs::write(state.join("pid"), pid).expect("a process");
    fs::write(state.join("ends"), ends).expect("an end");
    fs::copy(fixtures().join(ending_log), state.join("ending.log")).expect("the log");
    fs::write(state.join("log"), BOOT_LOG).expect("the log");
    fs::write(root.join("application.apk"), "").expect("a package");
    for (name, contents) in state_files {
        fs::write(state.join(name), contents).expect("a state file");
    }

    let device = fixtures().join("device.py");
    let adb = tools.join("adb");
    // The wrapper counts the looks at the device that the script asks for (`look-attempts`) before the
    // stand-in starts, so that a look the script cuts short is counted too.
    kr_ipc::testing::place_script(
        &adb,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n*\"logcat -v epoch\"*)\n\
             asked=$(cat \"$KR_FAKE_DEVICE_DIR/look-attempts\" 2> /dev/null || echo 0)\n\
             echo $((asked + 1)) > \"$KR_FAKE_DEVICE_DIR/look-attempts\" ;;\nesac\n\
             exec python3 \"{}\" \"$@\"\n",
            device.display()
        ),
    );
    if moved_by_hand {
        for (name, body) in [
            (
                "date",
                "#!/bin/sh\ncat \"$KR_FAKE_DEVICE_DIR/clock\" 2> /dev/null || echo 1000000\n",
            ),
            (
                "sleep",
                "#!/bin/sh\nnow=$(cat \"$KR_FAKE_DEVICE_DIR/clock\" 2> /dev/null || echo 1000000)\n\
                 echo $((now + $1)) > \"$KR_FAKE_DEVICE_DIR/clock\"\n",
            ),
        ] {
            kr_ipc::testing::place_script(&tools.join(name), body);
        }
    }

    let _endpoint = Endpoint(
        Command::new("python3")
            .arg(&device)
            .arg("serve")
            .env("KR_FAKE_DEVICE_DIR", &state)
            .stdout(Stdio::null())
            .spawn()
            .expect("the endpoint starts"),
    );
    let started = Instant::now();
    while !state.join("port").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the endpoint did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let screenshot = root.join("evidence/launch.png");
    let inherited = std::env::var("PATH").unwrap_or_default();
    let written = root.join("run.log");
    let sink = fs::File::create(&written).expect("a log");
    let mut command = Command::new("bash");
    command
        .arg(repository().join("scripts/android-app-launch.sh"))
        .arg(root.join("application.apk"))
        .arg(&screenshot)
        .args(["--serial", "emulator-5554"])
        .env("PATH", format!("{}:{inherited}", tools.display()))
        .env("KR_FAKE_DEVICE_DIR", &state)
        .env("KR_LAUNCH_DEADLINE", deadline.to_string())
        .env("NO_PROXY", "*")
        .env_remove("ANDROID_SERIAL")
        .stdout(sink.try_clone().expect("a log"))
        .stderr(sink);
    // A log with a byte that is not UTF-8 in it is read in a locale of UTF-8 that does not replace such
    // a byte (on a host without this locale the programs read it as they read any other).
    if state_files
        .iter()
        .any(|(name, _)| name.starts_with("bad-byte-"))
    {
        command.env("LC_ALL", "en_US.UTF-8");
    }
    let mut script = command.spawn().expect("the script runs");
    let began = Instant::now();
    let status = loop {
        if let Some(status) = script.try_wait().expect("the script is waited for") {
            break status.code();
        }
        if began.elapsed() > RUN_LIMIT {
            let _ = script.kill();
            let _ = script.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut text = fs::read_to_string(&written).unwrap_or_default();
    if status.is_none() {
        text.push_str("\nthe script did not end by itself and was ended by the case\n");
    }
    Launch {
        output: text,
        status,
        screenshot,
        state,
        _directory: directory,
    }
}

/// An application whose process lives through every check passes, and the picture it keeps is the
/// frame the script found to show the page.
#[test]
fn an_application_that_stays_up_passes_and_keeps_the_frame_it_checked() {
    let run = launch("7072", "application-killed.log", "never");
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert_eq!(run.picture(), Some((64, 128)), "{}", run.output);
}

/// A process the system ended while the script waits for the web view's document is named when it
/// ends, with how, and is not waited for until the deadline: the log of a hosted runner whose
/// low-memory killer ended the application itself.
#[test]
fn a_process_that_ends_while_the_script_waits_is_named_and_not_waited_out() {
    let run = launch("7072", "application-killed.log", "socket");
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output
            .contains("ended while waiting for the web view to list the interface's own document"),
        "{}",
        run.output
    );
    assert!(
        run.output
            .contains("low-memory killer of the system ended the application"),
        "{}",
        run.output
    );
    assert!(!run.output.contains("gave up waiting"), "{}", run.output);
}

/// A frame read from a screen whose application is gone is not taken for the page: the run fails
/// with how the process ended, and the frame is kept as the evidence. The log is a hosted runner's
/// whose low-memory killer ended the web view's renderer, which ended the application with it.
#[test]
fn a_process_gone_when_the_screen_was_read_is_named_and_the_frame_is_kept() {
    let run = launch("8161", "renderer-lost.log", "screen");
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains("ended when the screen was read"),
        "{}",
        run.output
    );
    assert!(
        run.output.contains(
            "ended the renderer of the web view and the web view then ended the application"
        ),
        "{}",
        run.output
    );
    assert_eq!(run.picture(), Some((64, 128)), "{}", run.output);
}

/// A process that ends after the page was drawn, while the script reads the log, fails the run
/// with how it ended, and the screenshot of the page stays.
#[test]
fn a_process_that_ends_after_the_page_was_drawn_fails_the_run_with_its_cause() {
    let run = launch("7072", "application-killed.log", "log");
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains("ended after the log was read"),
        "{}",
        run.output
    );
    assert!(
        run.output
            .contains("low-memory killer of the system ended the application"),
        "{}",
        run.output
    );
    assert_eq!(run.picture(), Some((64, 128)), "{}", run.output);
}

/// A crash is named as one, with the lines the system logged for it, whether the application's own
/// code threw (an exception its main thread did not catch) or its web view's renderer crashed and
/// the web view crashed the application with it. The logs are an emulator's.
#[test]
fn a_crash_of_the_application_is_named_as_a_crash_with_the_lines_that_show_it() {
    for (pid, log, shown) in [
        ("2347", "application-crashed.log", "FATAL EXCEPTION: main"),
        (
            "2605",
            "renderer-crash-ends-application.log",
            "Fatal signal 5 (SIGTRAP)",
        ),
    ] {
        let run = launch(pid, log, "socket");
        assert_eq!(run.status, Some(1), "{}", run.output);
        assert!(
            run.output.contains("the application crashed"),
            "{}",
            run.output
        );
        assert!(run.output.contains(shown), "{}", run.output);
    }
}

/// A screen in a pixel format the script does not read stops the run at once with the format named,
/// and not at the deadline with a screen that is said not to show the page.
#[test]
fn a_screen_in_another_pixel_format_stops_the_run_with_the_format_named() {
    let run = launch_with("7072", "application-killed.log", "never", &[("format", "")]);
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(run.output.contains("pixel format 4"), "{}", run.output);
    assert!(!run.output.contains("gave up waiting"), "{}", run.output);
}

/// A capture that failed writes its error text where the frame would be, and the text is not a
/// screen in some pixel format: the screen is read again, and the run goes on to keep the frame
/// that shows the page.
#[test]
fn a_capture_that_failed_is_read_again_and_not_taken_for_a_pixel_format() {
    let run = launch_with(
        "7072",
        "application-killed.log",
        "never",
        &[("unreadable-screens", "2")],
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert!(!run.output.contains("pixel format"), "{}", run.output);
    assert_eq!(run.picture(), Some((64, 128)), "{}", run.output);
}

/// Queries for the application's process that the device does not answer (an `adb` that lost its
/// device for a moment) are not a process that ended: they are asked again until it answers, and a
/// healthy launch passes.
#[test]
fn queries_the_device_did_not_answer_are_asked_again_and_do_not_end_a_healthy_launch() {
    let run = launch_with(
        "7072",
        "application-killed.log",
        "never",
        &[("unanswered-queries", "2")],
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert!(!run.output.contains("ended"), "{}", run.output);
}

/// A process that does end is still named when a query was not answered on the way to the answer.
#[test]
fn a_process_that_ends_after_an_unanswered_query_is_still_named() {
    let run = launch_with(
        "7072",
        "application-killed.log",
        "screen",
        &[("unanswered-queries", "1")],
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains("ended when the screen was read"),
        "{}",
        run.output
    );
    assert!(
        run.output
            .contains("low-memory killer of the system ended the application"),
        "{}",
        run.output
    );
}

/// A call of `adb` that never returns is ended by the deadline of the wait it is made in, and the
/// run fails naming that wait; it is not waited for until the call is done. The device does not
/// answer the first read of whether it finished starting.
#[test]
fn a_call_of_adb_that_never_returns_is_ended_at_the_deadline_of_its_wait() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("hangs-on-boot", "")],
        3,
        false,
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output
            .contains("gave up waiting for the device to finish starting"),
        "{}",
        run.output
    );
}

/// The two looks at the application's process that follow the last wait are held to one deadline
/// between them. The device does not answer five questions after the log was read, answers the
/// sixth that the process is gone, and answers none after that: a deadline for each look would ask
/// it five questions more than the deadline allows.
#[test]
fn the_looks_after_the_log_was_read_share_one_deadline() {
    const DEADLINE: u32 = 20;
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "log",
        &[("silent-after-the-log", "5")],
        DEADLINE,
        true,
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output
            .contains("the device gave no answer about the application's process (7072)"),
        "{}",
        run.output
    );
    // One window of the deadline holds a question at each of its DEADLINE + 1 whole seconds; a
    // window for each look holds twenty-one more (the previous script asks 26 in all).
    assert!(
        run.count("unanswered-after-the-log") <= DEADLINE + 1,
        "the device was asked {} questions it did not answer, in a deadline of {DEADLINE} seconds",
        run.count("unanswered-after-the-log")
    );
}

/// The seconds without a low-memory kill that the script asks of the device before it installs or
/// starts the application.
const QUIET_SPAN: u32 = 20;

/// The device's clock, in seconds since midnight, for a time of day.
fn seconds_at(hours: u32, minutes: u32, seconds: u32) -> u32 {
    hours * 3600 + minutes * 60 + seconds
}

/// A device whose low-memory killer ended twenty-two processes in the seconds before the install
/// (the log of a hosted runner: its last kill is at 15:46:14.341) is not installed on until it has
/// been quiet for the span, and the figures it was waited for are in the output.
#[test]
fn kills_before_the_install_keep_the_script_waiting_until_the_device_is_quiet() {
    let kills = fs::read_to_string(fixtures().join("low-memory-kills.log")).expect("the log");
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("log", kills.as_str()), ("device-time", "15:46:15")],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let installed = run.count("installed-at");
    assert!(
        installed > seconds_at(15, 46, 14) + QUIET_SPAN,
        "the application was installed at {installed} seconds, before the device had been without a kill for {QUIET_SPAN} seconds after 15:46:14.341\n{}",
        run.output
    );
    assert!(
        run.output
            .contains("ok: the device to be quiet before the application is installed"),
        "{}",
        run.output
    );
    assert!(
        run.output.contains("the device is quiet: no low-memory kill in the last 20 s (the last one 20 s ago: com.google.android.webview:webview_apk, 145 MiB), MemAvailable 2343 MiB of 3920 MiB (floor 1536 MiB)"),
        "{}",
        run.output
    );
}

/// A device that has had no kill for longer than the span, and memory to spare, is not waited for:
/// the application is installed and started at the moment the script looked, and the figures say why.
#[test]
fn a_quiet_device_is_not_waited_for() {
    let kills = fs::read_to_string(fixtures().join("low-memory-kills.log")).expect("the log");
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("log", kills.as_str()), ("device-time", "15:50:00")],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let looked = seconds_at(15, 50, 0);
    assert_eq!(run.count("installed-at"), looked, "{}", run.output);
    assert_eq!(run.count("started-at"), looked, "{}", run.output);
    for what in ["installed", "started"] {
        assert!(
            run.output.contains(&format!(
                "ok: the device to be quiet before the application is {what}"
            )),
            "{}",
            run.output
        );
    }
    assert!(
        run.output.contains("the device is quiet: no low-memory kill in the last 20 s (the last one 225 s ago: com.google.android.webview:webview_apk, 145 MiB), MemAvailable 2343 MiB of 3920 MiB (floor 1536 MiB)"),
        "{}",
        run.output
    );
}

/// A device that never has the memory to spare is not installed on: the wait ends at the deadline,
/// says it was waiting for the quiet device and names the figures of its last look, and the run
/// does not go on to the application.
#[test]
fn a_device_short_of_memory_ends_the_wait_at_the_deadline_with_its_figures() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            (
                "meminfo",
                "MemTotal:        4014080 kB\nMemAvailable:     628000 kB\n",
            ),
            ("device-time", "15:50:00"),
        ],
        30,
        true,
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains(
            "gave up waiting for the device to be quiet before the application is installed"
        ),
        "{}",
        run.output
    );
    assert!(
        run.output.contains(
            "the last look at the device: MemAvailable 613 MiB of 3920 MiB is below the floor of 1536 MiB"
        ),
        "{}",
        run.output
    );
    assert_eq!(run.count("installed-at"), 0, "{}", run.output);
    assert!(
        !run.output.contains("ended while waiting"),
        "{}",
        run.output
    );
}

/// The install itself can set the killer off: a kill logged as the package was installed keeps the
/// script from starting the application until the span has passed, and the wait is the second one.
#[test]
fn a_kill_as_the_package_is_installed_keeps_the_start_waiting() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("kills-at-install", ""), ("device-time", "15:50:00")],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let installed = run.count("installed-at");
    assert_eq!(installed, seconds_at(15, 50, 0), "{}", run.output);
    let started = run.count("started-at");
    assert!(
        started >= installed + QUIET_SPAN,
        "the application was started {} seconds after the install, which logged a kill\n{}",
        started.saturating_sub(installed),
        run.output
    );
    assert!(
        run.output
            .contains("ok: the device to be quiet before the application is started"),
        "{}",
        run.output
    );
}

/// A kill the script has seen counts for the span even when the log no longer shows it: a log that
/// has rolled over on a busy device holds the kill for seconds, not for the span. The first look
/// finds one kill five seconds old; the later looks find none.
#[test]
fn a_kill_that_rolled_out_of_the_log_still_counts_for_the_span() {
    let kill = "2026-11-28 15:49:55.100   200   200 I lowmemorykiller: Kill 'com.google.android.gms' (5460), uid 10147, oom_score_adj 100 to free 344228kB rss, 0kB swap; reason: min watermark is breached even after kill\n";
    let rolled =
        "2026-11-28 15:49:59.000  1373  1412 W HWUI    : Image decoding logging dropped!\n";
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("log", kill),
            ("rolled-log", rolled),
            ("device-time", "15:50:00"),
        ],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let installed = run.count("installed-at");
    assert!(
        installed > seconds_at(15, 49, 55) + QUIET_SPAN,
        "the application was installed at {installed} seconds, before {QUIET_SPAN} seconds had passed since the kill at 15:49:55.1\n{}",
        run.output
    );
}

/// A log whose first line is younger than the span says nothing of the seconds before it: a kill may
/// have left it. The first look finds a log that begins ten seconds back and no kill in it; the
/// device is not quiet until the looks have covered the span, from that first line.
#[test]
fn a_log_that_reaches_back_less_than_the_span_is_observed_until_it_covers_the_span() {
    let young = "2026-11-28 15:49:50.000  1373  1412 W HWUI    : Image decoding logging dropped!\n";
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("log", young), ("device-time", "15:50:00")],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let installed = run.count("installed-at");
    assert!(
        installed >= seconds_at(15, 49, 50) + QUIET_SPAN,
        "the application was installed at {installed} seconds, when the device's log had been observed for {} seconds without a kill and the span is {QUIET_SPAN}\n{}",
        installed.saturating_sub(seconds_at(15, 49, 50)),
        run.output
    );
    assert!(
        run.output.contains("waiting for the device to be quiet: the log of the device has been observed for 10 s (from 15:49:50 UTC), and the device needs 20 s of it without a low-memory kill"),
        "{}",
        run.output
    );
}

/// A kill that the install caused can leave the log before the first look after it. The last look
/// before the install is at 15:50:00; the install takes ten seconds, and the log the device then
/// holds begins at 15:50:08 and shows no kill. Nothing says what the killer did between the last
/// look and that first line, so the start waits for the span from the first line.
#[test]
fn a_kill_that_left_the_log_during_the_install_keeps_the_start_waiting() {
    let kept = "2026-11-28 15:50:08.000  1373  1412 W HWUI    : Image decoding logging dropped!\n";
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("kills-at-install", ""),
            ("install-takes", "10"),
            ("log-after-install", kept),
            ("device-time", "15:50:00"),
        ],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let started = run.count("started-at");
    assert!(
        started >= seconds_at(15, 50, 8) + QUIET_SPAN,
        "the application was started at {started} seconds, {} seconds after the log that the device kept through the install begins (15:50:08), which says nothing of a kill before it\n{}",
        started.saturating_sub(seconds_at(15, 50, 8)),
        run.output
    );
    assert!(
        run.output.contains("waiting for the device to be quiet: the log of the device has been observed for 2 s (from 15:50:08 UTC), and the device needs 20 s of it without a low-memory kill"),
        "{}",
        run.output
    );
}

/// A look that the deadline cut short is not a look of the device: the note of the wait's failure
/// names the last look that was read whole. The first look finds the device short of memory; every
/// look after it is cut off after the device's clock.
#[test]
fn a_look_cut_short_by_the_deadline_does_not_replace_the_last_full_look_in_the_note() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            (
                "meminfo",
                "MemTotal:        4014080 kB\nMemAvailable:     628000 kB\n",
            ),
            ("hangs-after-the-first-look", ""),
        ],
        10,
        false,
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains(
            "gave up waiting for the device to be quiet before the application is installed"
        ),
        "{}",
        run.output
    );
    assert!(
        run.output.contains(
            "the last look at the device: MemAvailable 613 MiB of 3920 MiB is below the floor of 1536 MiB"
        ),
        "{}",
        run.output
    );
}

/// A kill of the low-memory killer is written as the log of the device holds it: its own line, with
/// the process it ended and what that freed.
const KILL_AT_15_49_55: &str = "2026-11-28 15:49:55.100   200   200 I lowmemorykiller: Kill 'com.google.android.gms' (5460), uid 10147, oom_score_adj 100 to free 344228kB rss, 0kB swap; reason: min watermark is breached even after kill\n";

/// Every command of a look keeps its own failure: a read of the whole log that fails is not a look
/// even when the read of the oldest line after it works. The first look finds a kill five seconds
/// old; in every look after it the read of the whole log fails and the oldest line is read. Nothing
/// then says whether the killer ended a process since, so the wait goes on to the deadline with the
/// first look's note, and the application is not installed.
#[test]
fn a_failed_read_of_the_whole_log_is_not_a_look_even_when_the_oldest_line_is_read() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("log", KILL_AT_15_49_55),
            ("log-fails-after-the-first-look", ""),
            ("device-time", "15:50:00"),
        ],
        120,
        true,
    );
    assert_eq!(
        run.status,
        Some(1),
        "the script went on after a look whose read of the whole log failed (installed at {} seconds)\n{}",
        run.count("installed-at"),
        run.output
    );
    assert!(
        run.output.contains(
            "gave up waiting for the device to be quiet before the application is installed"
        ),
        "{}",
        run.output
    );
    assert!(
        run.output.contains(
            "the last look at the device: the last low-memory kill was 4 s ago (com.google.android.gms, 336 MiB)"
        ),
        "{}",
        run.output
    );
    assert_eq!(run.count("installed-at"), 0, "{}", run.output);
}

/// The note of a wait that failed says how many calls to the device failed after the last look that
/// was read whole, so that a reader sees how old the note is. The first look finds a kill four
/// seconds old; every call after it fails.
#[test]
fn the_note_of_a_wait_that_failed_counts_the_calls_that_failed_after_the_last_full_look() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("log", KILL_AT_15_49_55),
            ("log-fails-after-the-first-look", ""),
            ("device-time", "15:50:00"),
        ],
        60,
        true,
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    let failed = run.count("look-attempts") - 1;
    assert!(failed > 1, "{}", run.output);
    assert!(
        run.output.contains(&format!(
            "(floor 1536 MiB); calls to the device that failed since then: {failed}\n"
        )),
        "the note of the failed wait does not count the {failed} calls that failed after the first look\n{}",
        run.output
    );
}

/// The age of a line of the log is read with its date, and not round a clock of twelve hours: a
/// device up since the morning, whose log still begins with a line of 06:00:00, is looked at at
/// 18:00:01. Its log has been observed for twelve hours without a kill, so it is quiet at the first
/// look.
#[test]
fn a_log_that_begins_twelve_hours_back_is_quiet_at_the_first_look() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("device-time", "18:00:01")],
        120,
        true,
    );
    assert_eq!(
        run.status,
        Some(0),
        "the device with a log of twelve hours was not quiet\n{}",
        run.output
    );
    let looked = seconds_at(18, 0, 1);
    assert_eq!(run.count("installed-at"), looked, "{}", run.output);
    assert_eq!(run.count("started-at"), looked, "{}", run.output);
    assert!(
        run.output.contains("the device is quiet: no low-memory kill in the last 20 s (none in the log), MemAvailable 2343 MiB of 3920 MiB (floor 1536 MiB); the log has been observed for 43201 s"),
        "{}",
        run.output
    );
}

/// Runs the script on a device that logged a kill at 23:59:45.5 on `day` (`YYYY-MM-DD`) and is first
/// looked at at 23:59:50, and says how many seconds after the kill the application was installed: the
/// device is quiet when twenty seconds have passed since the kill, after midnight, whatever the day
/// after `day` is. The kill is half a second into its second and the device's clock counts whole
/// seconds, so the first look that is twenty seconds after it is the twenty-first second.
fn seconds_from_a_kill_before_midnight_to_the_install(day: &str) -> (Launch, u32) {
    let kill = KILL_AT_15_49_55.replace("2026-11-28 15:49:55.100", &format!("{day} 23:59:45.500"));
    let clock = format!("{day} 23:59:50");
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("log", kill.as_str()), ("device-time", clock.as_str())],
        120,
        true,
    );
    let installed = run.count("installed-at");
    let since_the_kill = (installed + 86400 - seconds_at(23, 59, 45)) % 86400;
    (run, since_the_kill)
}

/// The wait runs through midnight and through the end of the year: the first look, at 23:59:50 on
/// 2026-12-31, finds a kill five seconds old; the device is quiet when twenty seconds have passed
/// since it, in the new year.
#[test]
fn a_wait_that_runs_through_midnight_and_the_new_year_counts_the_span_across_it() {
    let (run, since_the_kill) = seconds_from_a_kill_before_midnight_to_the_install("2026-12-31");
    assert_eq!(
        run.status,
        Some(0),
        "the wait through the midnight after 2026-12-31 did not end\n{}",
        run.output
    );
    assert!(
        (QUIET_SPAN + 1..QUIET_SPAN + 5).contains(&since_the_kill),
        "the application was installed {since_the_kill} seconds after the kill at 23:59:45.5 on 2026-12-31\n{}",
        run.output
    );
}

/// The same at the end of February of a year that has no leap day: 2027-02-28 is followed by
/// 2027-03-01, and the kill is twenty-one seconds old at 00:00:06 on the first of March, not a day
/// and twenty-one seconds old.
#[test]
fn a_wait_that_runs_through_the_end_of_february_in_a_common_year_counts_no_leap_day() {
    let (run, since_the_kill) = seconds_from_a_kill_before_midnight_to_the_install("2027-02-28");
    assert_eq!(
        run.status,
        Some(0),
        "the wait through the midnight after 2027-02-28 did not end\n{}",
        run.output
    );
    assert!(
        (QUIET_SPAN + 1..QUIET_SPAN + 5).contains(&since_the_kill),
        "the application was installed {since_the_kill} seconds after the kill at 23:59:45.5 on 2027-02-28\n{}",
        run.output
    );
}

/// The same in a leap year: 2028-02-28 is followed by 2028-02-29.
#[test]
fn a_wait_that_runs_through_the_end_of_february_in_a_leap_year_counts_its_leap_day() {
    let (run, since_the_kill) = seconds_from_a_kill_before_midnight_to_the_install("2028-02-28");
    assert_eq!(
        run.status,
        Some(0),
        "the wait through the midnight after 2028-02-28 did not end\n{}",
        run.output
    );
    assert!(
        (QUIET_SPAN + 1..QUIET_SPAN + 5).contains(&since_the_kill),
        "the application was installed {since_the_kill} seconds after the kill at 23:59:45.5 on 2028-02-28\n{}",
        run.output
    );
}

/// The look reads the device's clock before its log, so a line of the log can be stamped after the
/// clock it was read with. At 23:59:59 on 2026-12-31 the first look finds a kill stamped 00:00:00.5
/// on 2027-01-01: it is young, not a year old, and the device is quiet when twenty seconds have
/// passed since it.
#[test]
fn a_kill_stamped_after_the_clock_across_the_new_year_is_young() {
    let kill = KILL_AT_15_49_55.replace("2026-11-28 15:49:55.100", "2027-01-01 00:00:00.500");
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("log", kill.as_str()),
            ("device-time", "2026-12-31 23:59:59"),
        ],
        120,
        true,
    );
    assert_eq!(
        run.status,
        Some(0),
        "the device with a young kill in the new year was never quiet\n{}",
        run.output
    );
    let installed = run.count("installed-at");
    assert!(
        (QUIET_SPAN + 1..QUIET_SPAN + 5).contains(&installed),
        "the application was installed at {installed} seconds after midnight, when the kill stamped 00:00:00.5 was less than {QUIET_SPAN} seconds old\n{}",
        run.output
    );
}

/// A kill that the install caused can leave the log across the end of the year too. The last look
/// before the install is at 23:59:50 on 2026-12-31; the install takes fifteen seconds, and the log
/// the device then holds begins at 00:00:03 on 2027-01-01 and shows no kill. Nothing says what the
/// killer did between the last look and that first line, so the start waits for the span from it.
#[test]
fn a_kill_that_left_the_log_across_the_new_year_keeps_the_start_waiting() {
    let kept = "2027-01-01 00:00:03.000  1373  1412 W HWUI    : Image decoding logging dropped!\n";
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("kills-at-install", ""),
            ("install-takes", "15"),
            ("log-after-install", kept),
            ("device-time", "2026-12-31 23:59:50"),
        ],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert_eq!(
        run.count("installed-at"),
        seconds_at(23, 59, 50),
        "{}",
        run.output
    );
    let started = run.count("started-at");
    assert!(
        started >= seconds_at(0, 0, 3) + QUIET_SPAN,
        "the application was started at {started} seconds after midnight, {} seconds after the log that the device kept through the install begins (00:00:03 on 2027-01-01), which says nothing of a kill before it\n{}",
        started.saturating_sub(seconds_at(0, 0, 3)),
        run.output
    );
}

/// The first look says what the log of the device begins with, as the device prints it, so that a run
/// shows the format of the lines the script reads: the seconds since 1970 in a field of nineteen
/// characters. The log's one line is the boot's, stamped 06:00:00 on 2026-11-28, which is 1795845600
/// seconds after 1970.
#[test]
fn the_first_look_shows_the_first_line_of_the_log_as_the_device_prints_it() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("device-time", "18:00:01")],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert!(
        run.output.contains("the log of the device begins:          1795845600.000   500   500 I boot_progress_ams_ready: 40000"),
        "{}",
        run.output
    );
}

/// The second wait of a run starts without a note: when no call of it is read whole, its failure says
/// the device gave no answer, not what the first wait found. The first look, in the first wait, is
/// whole and finds the device quiet; every call after it fails, the install is done and the wait
/// before the start gives up.
#[test]
fn a_wait_that_has_read_no_look_whole_does_not_carry_the_note_of_the_wait_before() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("log-fails-after-the-first-look", ""),
            ("device-time", "15:50:00"),
        ],
        30,
        true,
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output.contains(
            "gave up waiting for the device to be quiet before the application is started"
        ),
        "{}",
        run.output
    );
    assert!(
        run.output
            .contains("the last look at the device: the device gave no answer\n"),
        "the second wait carries a note of the first\n{}",
        run.output
    );
}

/// The looks of a busy device each see a log that began a few seconds before the look: the log of
/// one look overlaps the log of the look before, so together they cover the time between them. The
/// log's first line is stamped five seconds before each look and shows no kill; the device is quiet
/// when the looks have covered the span, fifteen seconds after the first look, and not before.
#[test]
fn looks_whose_logs_overlap_cover_the_span_between_them() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("rolling-log", "5"), ("device-time", "15:50:00")],
        120,
        true,
    );
    assert_eq!(
        run.status,
        Some(0),
        "the device whose log rolls over was never quiet\n{}",
        run.output
    );
    assert_eq!(
        run.count("installed-at"),
        seconds_at(15, 50, 15),
        "the first look covers 5 seconds from 15:49:55 and the span is {QUIET_SPAN}\n{}",
        run.output
    );
    assert!(
        run.output.contains("the log has been observed for 20 s"),
        "{}",
        run.output
    );
}

/// A look whose main buffer holds no stamped line says nothing of the time before it, and nothing
/// before it covers it: a device whose log is empty at every look is not quiet at the deadline.
#[test]
fn a_log_with_no_line_in_it_is_never_observed_for_the_span() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("log", ""), ("device-time", "15:50:00")],
        30,
        true,
    );
    assert_eq!(
        run.status,
        Some(1),
        "the application was installed on a device whose log held no line (at {} seconds)\n{}",
        run.count("installed-at"),
        run.output
    );
    assert!(
        run.output.contains(
            "the last look at the device: the log of the device has been observed for 0 s (from "
        ),
        "{}",
        run.output
    );
    assert_eq!(run.count("installed-at"), 0, "{}", run.output);
}

/// What the log of a device that has been up for some time begins with, a hundred seconds before a
/// look at 15:50:00.
const LOG_FROM_15_48_20: &str =
    "2026-11-28 15:48:20.000   500   500 I boot_progress_ams_ready: 40000\n";

/// The device's clock steps forward by a minute between the first look and the second. The first look
/// at 15:50:00 finds a kill five seconds old in a log that reaches back a hundred seconds; the second
/// look, one second later, reads a clock a minute ahead, so that the kill looks a minute old and the
/// log a hundred and sixty seconds long. The clock and the log are no longer known to agree: the
/// device's uptime moved by one second, its clock by sixty-one. The observation of the log starts
/// again at the second look, and the device is quiet when it has been observed for the span from
/// there.
#[test]
fn a_clock_that_steps_forward_between_two_looks_starts_the_observation_again() {
    let log = format!("{LOG_FROM_15_48_20}{KILL_AT_15_49_55}");
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("log", log.as_str()),
            ("clock-step", "2 60"),
            ("device-time", "15:50:00"),
        ],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let second_look = seconds_at(15, 50, 0) + 1 + 60;
    let installed = run.count("installed-at");
    assert!(
        (second_look + QUIET_SPAN..second_look + QUIET_SPAN + 5).contains(&installed),
        "the application was installed at {installed} seconds, and the look after the step of the clock was at {second_look}: the span is {QUIET_SPAN} seconds from that look\n{}",
        run.output
    );
    assert!(
        run.output.contains("the observation of the log of the device starts again: its clock moved by +60 s against its uptime since the look before"),
        "{}",
        run.output
    );
    assert!(
        run.output.contains("the device is quiet: no low-memory kill in the last 20 s (none in the log), MemAvailable 2343 MiB of 3920 MiB (floor 1536 MiB); the log has been observed for 20 s"),
        "{}",
        run.output
    );
}

/// The same with a step back of a minute across the install. The last look before the install is at
/// 15:50:00 and finds nothing; the install takes five seconds and logs a kill; the log the device
/// then holds has rolled over and begins at 15:49:03 with no kill, and the device's clock reads
/// 15:49:05, a minute behind. By the clocks the log reaches back past the last look, so no time
/// is missing from it; by the device's uptime it lacks the seconds after that look, in which the kill
/// was. The observation starts again at the look after the install, and the start waits for the span
/// from it.
#[test]
fn a_clock_that_steps_back_across_the_install_starts_the_observation_again_before_the_start() {
    let kept = "2026-11-28 15:49:03.000  1373  1412 W HWUI    : Image decoding logging dropped!\n";
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("kills-at-install", ""),
            ("install-takes", "5"),
            ("log-after-install", kept),
            ("clock-step", "2 -60"),
            ("device-time", "15:50:00"),
        ],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert_eq!(
        run.count("installed-at"),
        seconds_at(15, 50, 0),
        "{}",
        run.output
    );
    let look_after_the_install = seconds_at(15, 49, 5);
    let started = run.count("started-at");
    assert!(
        (look_after_the_install + QUIET_SPAN..look_after_the_install + QUIET_SPAN + 5)
            .contains(&started),
        "the application was started at {started} seconds, and the look after the install, which found the clock a minute back, was at {look_after_the_install}: the span is {QUIET_SPAN} seconds from that look\n{}",
        run.output
    );
    assert!(
        run.output.contains("the observation of the log of the device starts again: its clock moved by -60 s against its uptime since the look before"),
        "{}",
        run.output
    );
}

/// A step of the clock of no more than two seconds is not taken for one: the clocks of a look differ
/// by that much without a step, as the device's clock counts whole seconds and its uptime does not.
/// The clock reads two seconds more from the second look on; the kill of 15:49:55.1 is twenty
/// seconds old at 15:50:16, and the observation does not start again.
#[test]
fn a_step_of_the_clock_of_two_seconds_is_not_a_step() {
    let log = format!("{LOG_FROM_15_48_20}{KILL_AT_15_49_55}");
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[
            ("log", log.as_str()),
            ("clock-step", "2 2"),
            ("device-time", "15:50:00"),
        ],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    assert_eq!(
        run.count("installed-at"),
        seconds_at(15, 50, 16),
        "the kill is twenty seconds old at 15:50:16\n{}",
        run.output
    );
    assert!(
        !run.output.contains("starts again"),
        "a step of two seconds was taken for a step\n{}",
        run.output
    );
}

/// The device's clock was set after it began its log: the first lines of a device that has just
/// started are stamped near 1970 until the time is known. A kill among them, and the log's age, say
/// nothing of the seconds before the first look, so the observation starts at that look and the device
/// is quiet when it has been observed for the span from there, in the first wait and not again in the
/// second.
#[test]
fn a_log_that_begins_before_the_clock_was_set_starts_the_observation_at_the_first_look() {
    let early_kill = KILL_AT_15_49_55.replace("2026-11-28 15:49:55.100", "1970-01-01 00:00:09.250");
    let log = format!(
        "1970-01-01 00:00:00.996   212   212 I prng_seeder: main: Starting listen loop\n{early_kill}"
    );
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("log", log.as_str()), ("device-time", "15:50:00")],
        120,
        true,
    );
    assert_eq!(run.status, Some(0), "{}", run.output);
    let installed = run.count("installed-at");
    let first_look = seconds_at(15, 50, 0);
    assert!(
        (first_look + QUIET_SPAN..first_look + QUIET_SPAN + 5).contains(&installed),
        "the application was installed at {installed} seconds, and the first look was at {first_look}: the span is {QUIET_SPAN} seconds from it\n{}",
        run.output
    );
    let started = run.count("started-at");
    assert!(
        started < installed + 5,
        "the start waited again, at {started} seconds, for a log that the first look had already taken as new\n{}",
        run.output
    );
    assert!(
        run.output.contains("the observation of the log of the device starts again: the first line of its log is stamped outside the time that it has been up"),
        "{}",
        run.output
    );
    assert!(
        run.output.contains("the device is quiet: no low-memory kill in the last 20 s (none in the log), MemAvailable 2343 MiB of 3920 MiB (floor 1536 MiB); the log has been observed for 20 s"),
        "{}",
        run.output
    );
}

/// The first line of the log can also be stamped after the clock: a device whose clock was set back
/// before the first look still holds the lines it logged before. The log begins an hour after the
/// clock of 15:50:00; the observation starts at the first look, not an hour ahead.
#[test]
fn a_log_that_begins_after_the_clock_starts_the_observation_at_the_first_look() {
    let log = "2026-11-28 16:50:00.000   500   500 I boot_progress_ams_ready: 40000\n";
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("log", log), ("device-time", "15:50:00")],
        120,
        true,
    );
    assert_eq!(
        run.status,
        Some(0),
        "the device whose log begins an hour after its clock was never quiet\n{}",
        run.output
    );
    let installed = run.count("installed-at");
    let first_look = seconds_at(15, 50, 0);
    assert!(
        (first_look + QUIET_SPAN..first_look + QUIET_SPAN + 5).contains(&installed),
        "the application was installed at {installed} seconds, and the first look was at {first_look}: the span is {QUIET_SPAN} seconds from it\n{}",
        run.output
    );
}

/// A byte that is not UTF-8 in the log is read as a replacement and does not stop a look: the log
/// begins with a line that holds one, and the device, quiet at the first look, is installed on at once.
#[test]
fn a_byte_that_is_not_utf8_in_the_log_does_not_stop_a_look() {
    let run = launch_with_deadline(
        "7072",
        "application-killed.log",
        "never",
        &[("bad-byte-in-looks", ""), ("device-time", "15:50:00")],
        120,
        true,
    );
    assert_eq!(
        run.status,
        Some(0),
        "the look at a log with a byte that is not UTF-8 failed\n{}",
        run.output
    );
    assert_eq!(
        run.count("installed-at"),
        seconds_at(15, 50, 0),
        "{}",
        run.output
    );
}

/// The same for the read of the log for how a process ended: the log begins with a line that holds a
/// byte that is not UTF-8, and the end is still named.
#[test]
fn a_byte_that_is_not_utf8_in_the_log_does_not_hide_how_a_process_ended() {
    let run = launch_with(
        "7072",
        "application-killed.log",
        "socket",
        &[("bad-byte-in-the-log-read", "")],
    );
    assert_eq!(run.status, Some(1), "{}", run.output);
    assert!(
        run.output
            .contains("low-memory killer of the system ended the application"),
        "the end of the process was not named\n{}",
        run.output
    );
}
