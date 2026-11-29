//! The isolation helper's judgements of the host's own words, on the texts the host prints, and
//! its bounded call of the firewall tool. They need no Windows host and no vendor program.

mod support;

use std::io;
use std::path::Path;
#[cfg(unix)]
use std::process::Command;
use std::process::ExitStatus;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

const PROGRAM: &str = r"C:\kala\codex\0.155.1\codex.exe";

const PROFILES_ON: &str = "\nDomain Profile Settings: \n----------------------------------------------------------------------\nState                                 ON\n\nPrivate Profile Settings: \n----------------------------------------------------------------------\nState                                 ON\n\nPublic Profile Settings: \n----------------------------------------------------------------------\nState                                 ON\n\nOk.\n";

fn rule_text(enabled: &str, direction: &str, action: &str, program: &str) -> String {
    format!(
        "\nRule Name:                            kr-codex-block\n----------------------------------------------------------------------\nEnabled:                              {enabled}\nDirection:                            {direction}\nProfiles:                             Domain,Private,Public\nGrouping:                             \nLocalIP:                              Any\nRemoteIP:                             Any\nProtocol:                             Any\nEdge traversal:                       No\nProgram:                              {program}\nAction:                               {action}\nOk.\n"
    )
}

#[test]
fn a_firewall_with_all_three_profiles_on_is_shown_by_its_states() {
    let states = support::judge_profiles(PROFILES_ON).expect("all three are on");
    assert_eq!(states, "Domain ON, Private ON, Public ON");
}

#[test]
fn a_firewall_with_a_profile_off_is_refused() {
    for off in ["Domain", "Private", "Public"] {
        let listing = PROFILES_ON.replacen(
            &format!("{off} Profile Settings: \n----------------------------------------------------------------------\nState                                 ON"),
            &format!("{off} Profile Settings: \n----------------------------------------------------------------------\nState                                 OFF"),
            1,
        );
        let why = support::judge_profiles(&listing).expect_err("a profile is off");
        assert!(why.contains(off) && why.contains("OFF"), "{why}");
    }
}

#[test]
fn a_listing_that_shows_fewer_than_three_profiles_is_refused() {
    let two = PROFILES_ON.split("Public Profile").next().expect("a head");
    support::judge_profiles(two).expect_err("a profile is missing");
    support::judge_profiles("").expect_err("nothing is shown");
}

#[test]
fn the_one_enabled_outbound_block_of_the_program_is_accepted() {
    let text = rule_text("Yes", "Out", "Block", PROGRAM);
    support::judge_rule(&text, "kr-codex-block", Path::new(PROGRAM)).expect("the rule");
    let lower = rule_text("Yes", "Out", "Block", &PROGRAM.to_lowercase());
    support::judge_rule(&lower, "kr-codex-block", Path::new(PROGRAM))
        .expect("case is not a difference");
}

#[test]
fn any_other_rule_is_refused() {
    let program = Path::new(PROGRAM);
    for text in [
        rule_text("No", "Out", "Block", PROGRAM),
        rule_text("Yes", "In", "Block", PROGRAM),
        rule_text("Yes", "Out", "Allow", PROGRAM),
        rule_text("Yes", "Out", "Block", "Any"),
        rule_text("Yes", "Out", "Block", r"C:\other\codex.exe"),
        String::from("No rules match the specified criteria.\n"),
        format!(
            "{}{}",
            rule_text("Yes", "Out", "Block", PROGRAM),
            rule_text("Yes", "Out", "Block", PROGRAM)
        ),
    ] {
        support::judge_rule(&text, "kr-codex-block", program).expect_err(&text);
    }
}

#[cfg(unix)]
#[test]
fn a_call_that_outlasts_its_bound_is_ended_and_refused() {
    let mut command = Command::new("/bin/sleep");
    command.arg("5");
    let started = Instant::now();
    let why = support::run_bounded(command, Duration::from_millis(300)).expect_err("too slow");
    assert!(why.contains("did not finish"), "{why}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "it was not ended"
    );
}

#[cfg(unix)]
#[test]
fn a_call_that_does_not_end_with_success_is_refused_and_one_that_does_is_read() {
    let why = support::run_bounded(Command::new("/usr/bin/false"), Duration::from_secs(5))
        .expect_err("exit 1");
    assert!(why.contains("exit Some(1)"), "{why}");
    let mut echo = Command::new("/bin/echo");
    echo.arg("said");
    let said = support::run_bounded(echo, Duration::from_secs(5)).expect("exit 0");
    assert_eq!(said.trim(), "said");
}

const POLICY: &str = "profile Domain enabled True local-rules True\nprofile Private enabled True local-rules NotConfigured\nprofile Public enabled True local-rules True\nactive-rule kr-codex-block enabled True action Block direction Outbound program C:\\kala\\codex\\0.155.1\\codex.exe\n";

#[test]
fn a_policy_that_applies_the_local_rule_is_accepted() {
    let said =
        support::judge_policy(POLICY, "kr-codex-block", Path::new(PROGRAM)).expect("in force");
    assert!(
        said.contains("Domain") && said.contains("kr-codex-block"),
        "{said}"
    );
}

#[test]
fn a_policy_that_keeps_the_rule_from_applying_is_refused() {
    let program = Path::new(PROGRAM);
    let off = POLICY.replace(
        "Public enabled True local-rules True",
        "Public enabled True local-rules False",
    );
    let missing_profile = POLICY.replace(
        "profile Private enabled True local-rules NotConfigured\n",
        "",
    );
    let profile_off = POLICY.replace("Domain enabled True", "Domain enabled False");
    let no_rule = POLICY.lines().take(3).collect::<Vec<_>>().join("\n");
    let twice = format!("{POLICY}{}\n", POLICY.lines().last().expect("a rule line"));
    for (what, text) in [
        ("a profile that drops the local rules", off),
        ("a profile that is not shown", missing_profile),
        ("a profile that is off", profile_off),
        ("a rule the active policy does not hold", no_rule),
        ("two rules of the name", twice),
        (
            "a rule that allows",
            POLICY.replace("action Block", "action Allow"),
        ),
        (
            "a rule that is disabled",
            POLICY.replace(
                "active-rule kr-codex-block enabled True",
                "active-rule kr-codex-block enabled False",
            ),
        ),
        (
            "another rule's name",
            POLICY.replace("active-rule kr-codex-block", "active-rule other"),
        ),
        ("another program", POLICY.replace("0.155.1", "0.1.0")),
        ("nothing", String::new()),
    ] {
        support::judge_policy(&text, "kr-codex-block", program).expect_err(what);
    }
}

#[test]
fn the_rules_program_is_read_from_the_rule_piped_to_the_application_filter() {
    let script = support::policy_script("kr-codex-block");
    let filters: Vec<&str> = script
        .match_indices("Get-NetFirewallApplicationFilter")
        .map(|(at, _)| script[at..].split(';').next().expect("a call"))
        .collect();
    assert_eq!(filters.len(), 1, "{script}");
    // The filter cmdlet takes the rule from the pipe and then reads the store the rule came from;
    // naming a store beside the piped rule is a parameter set the cmdlet does not have.
    assert!(!filters[0].contains("-PolicyStore"), "{}", filters[0]);
    assert!(
        script.contains("$r | Get-NetFirewallApplicationFilter"),
        "{script}"
    );
    assert!(
        script.contains("Get-NetFirewallRule -PolicyStore ActiveStore -Name 'kr-codex-block'"),
        "the rule itself is still read from the active store: {script}"
    );
    assert!(
        script.contains("Get-NetFirewallProfile -PolicyStore ActiveStore"),
        "{script}"
    );
}

#[test]
#[should_panic(expected = "the rule's name is letters")]
fn a_rule_name_that_could_change_the_script_is_refused() {
    let _ = support::policy_script("x'; Remove-Item C:\\ -Recurse; '");
}

#[cfg(unix)]
#[test]
fn a_process_that_ends_but_leaves_a_child_holding_its_output_is_refused_within_the_bound() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "sleep 30 & echo said"]);
    let started = Instant::now();
    let why =
        support::run_bounded(command, Duration::from_secs(5)).expect_err("the output never ends");
    assert!(why.contains("output"), "{why}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the output was waited for without a bound: {:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[test]
fn a_process_that_outlasts_its_bound_and_leaves_a_child_is_refused_within_the_bound() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "sleep 30 & sleep 30"]);
    let started = Instant::now();
    let why = support::run_bounded(command, Duration::from_millis(300)).expect_err("too slow");
    assert!(why.contains("did not finish"), "{why}");
    assert!(
        started.elapsed() < Duration::from_secs(12),
        "the end was waited for without a bound: {:?}",
        started.elapsed()
    );
}

/// A child that cannot be ended or read, to show what is said when ending fails.
struct Stubborn {
    kill: bool,
    wait: bool,
    kills: u32,
}

impl support::Running for Stubborn {
    fn kill(&mut self) -> io::Result<()> {
        self.kills += 1;
        if self.kill {
            Err(io::Error::other("access denied"))
        } else {
            Ok(())
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.wait {
            Err(io::Error::other("no such process handle"))
        } else {
            Ok(None)
        }
    }
}

#[test]
fn a_child_that_will_not_end_is_reported_after_a_bounded_wait() {
    let mut child = Stubborn {
        kill: false,
        wait: false,
        kills: 0,
    };
    let started = std::time::Instant::now();
    let said = support::end_child(&mut child, Duration::from_millis(200));
    assert!(said.contains("still running"), "{said}");
    assert_eq!(child.kills, 1);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_kill_that_is_refused_is_reported_and_not_taken_for_an_end() {
    let mut child = Stubborn {
        kill: true,
        wait: false,
        kills: 0,
    };
    let said = support::end_child(&mut child, Duration::from_millis(200));
    assert!(
        said.contains("kill refused") && said.contains("access denied"),
        "{said}"
    );
}

#[test]
fn a_child_whose_state_cannot_be_read_is_ended_and_the_run_refused() {
    let mut child = Stubborn {
        kill: false,
        wait: true,
        kills: 0,
    };
    let why = support::watch(
        &mut child,
        Duration::from_secs(5),
        Duration::from_millis(10),
    )
    .expect_err("unreadable");
    assert!(why.contains("no such process handle"), "{why}");
    assert_eq!(child.kills, 1, "it was not told to end");
}

#[test]
fn a_child_that_outlasts_its_bound_is_told_to_end_once() {
    let mut child = Stubborn {
        kill: false,
        wait: false,
        kills: 0,
    };
    let why = support::watch(
        &mut child,
        Duration::from_millis(50),
        Duration::from_millis(10),
    )
    .expect_err("too slow");
    assert!(
        why.contains("did not finish") && why.contains("still running"),
        "{why}"
    );
    assert_eq!(child.kills, 1);
}

#[test]
fn the_gate_folder_is_protected_only_when_this_account_cannot_write_in_it() {
    let folder = tempfile::tempdir().expect("a folder");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        support::gates_protected(folder.path()).expect_err("this account can write here");
        assert_eq!(
            std::fs::read_dir(folder.path()).expect("listed").count(),
            0,
            "the probe file was left"
        );
        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o555))
            .expect("made read-only");
        let said = support::gates_protected(folder.path());
        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o755))
            .expect("restored");
        said.expect("this account cannot write here");
    }
    support::gates_protected(&folder.path().join("absent")).expect_err("no such folder");
}

#[test]
fn a_gate_that_is_not_answered_within_its_bound_is_an_error() {
    let folder = tempfile::tempdir().expect("a folder");
    let go = folder.path().join("gate-before-sandbox.go");
    let spent = support::wait_for_file(&go, Duration::from_millis(300), Duration::from_millis(20))
        .expect_err("no answer came, so the wait is an error and not a go-ahead");
    assert!(spent >= Duration::from_millis(300), "{spent:?}");
}

#[test]
fn a_gate_answered_in_time_reports_how_long_it_waited() {
    let folder = tempfile::tempdir().expect("a folder");
    let go = folder.path().join("gate-before-removal.go");
    let late = go.clone();
    let answer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(late, "answered").expect("the answer is written");
    });
    let took = support::wait_for_file(&go, Duration::from_secs(20), Duration::from_millis(20))
        .expect("the answer came in time");
    answer.join().expect("the writer ended");
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_secs(20),
        "{took:?}"
    );
    support::wait_for_file(&go, Duration::from_millis(1), Duration::from_millis(1))
        .expect("an answer that is already there is seen at once");
}
