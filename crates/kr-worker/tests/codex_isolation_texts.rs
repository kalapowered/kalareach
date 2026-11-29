//! The isolation helper's judgements of the host's own words, on the texts the host prints, and
//! its bounded call of the firewall tool. They need no Windows host and no vendor program.

mod support;

use std::path::Path;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::{Duration, Instant};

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
