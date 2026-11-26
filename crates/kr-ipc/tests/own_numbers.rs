//! The caller's own numbers, read for real: this process's, and a child's.
//!
//! A case that needs another process runs this test program again as a child (the case
//! `report_numbers`, run with `--ignored --exact`), and the child prints the numbers that
//! `Own::read` gave it. The cases read numbers and send no signal. Where the parent's group is
//! compared with the child's own, the child leads a group of its own: a read of the child's own
//! number in place of the parent's would otherwise give the same value.

#![cfg(all(unix, feature = "testing"))]

use std::os::unix::process::{CommandExt, parent_id};
use std::process::{Command, Stdio};

#[cfg(any(target_os = "linux", target_os = "android"))]
use kr_ipc::identity::session_of;
use kr_ipc::identity::{ProcessSetReading, process_group_of};
use kr_ipc::signal::testing::{Own, Parent};

/// The environment variable that makes `report_numbers` print: the way the child starts, either
/// `plain` or `own-session`.
const CHILD_MODE: &str = "KR_OWN_NUMBERS_CHILD";

/// What a reading answered, in a form that cases compare: the answer type itself has no equality.
#[derive(Debug, PartialEq, Eq)]
enum Said {
    Number(u32),
    OutsideNamespace,
    Unreadable,
}

impl Said {
    fn of(reading: ProcessSetReading) -> Self {
        match reading {
            ProcessSetReading::Number(number) => Self::Number(number.get()),
            ProcessSetReading::OutsideNamespace => Self::OutsideNamespace,
            ProcessSetReading::Unreadable => Self::Unreadable,
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::OutsideNamespace => "outside".to_owned(),
            Self::Unreadable => "unreadable".to_owned(),
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "outside" => Self::OutsideNamespace,
            "unreadable" => Self::Unreadable,
            number => Self::Number(number.parse().expect("a number")),
        }
    }
}

/// What a comparison of two readings answered, as one word.
fn compared(answer: Option<bool>) -> &'static str {
    match answer {
        Some(true) => "same",
        Some(false) => "other",
        None => "unknown",
    }
}

fn parse_compared(text: &str) -> Option<bool> {
    match text {
        "same" => Some(true),
        "other" => Some(false),
        "unknown" => None,
        other => panic!("not a comparison: {other}"),
    }
}

/// The child's numbers, as it printed them.
struct Report {
    process: u32,
    group: Said,
    session: Said,
    parent: Option<(u32, Said)>,
    group_against_parents_group: Option<bool>,
    group_against_session: Option<bool>,
}

impl Report {
    fn parse(line: &str) -> Self {
        let field = |name: &str| {
            line.split_whitespace()
                .find_map(|word| word.strip_prefix(name))
                .unwrap_or_else(|| panic!("no {name} in {line}"))
                .to_owned()
        };
        let parent = field("parent=");
        Self {
            process: field("process=").parse().expect("a number"),
            group: Said::parse(&field("group=")),
            session: Said::parse(&field("session=")),
            parent: (parent != "none").then(|| {
                let (number, group) = parent.split_once(':').expect("a number and a group");
                (number.parse().expect("a number"), Said::parse(group))
            }),
            group_against_parents_group: parse_compared(&field("group_vs_parent=")),
            group_against_session: parse_compared(&field("group_vs_session=")),
        }
    }
}

/// Runs as the child of the cases below, and prints this process's numbers. Run by itself it does
/// nothing.
#[test]
#[ignore = "runs only as the child that the cases of this program start"]
fn report_numbers() {
    let Ok(mode) = std::env::var(CHILD_MODE) else {
        return;
    };
    if mode == "own-session" {
        rustix::process::setsid().expect("a process that leads no group starts a session");
    }
    let own = Own::read();
    let (parent, group_against_parents_group) = match own.parent() {
        Parent::None => ("none".to_owned(), None),
        Parent::Is { number, group } => (
            format!("{number}:{}", Said::of(*group).text()),
            own.group().same_set_as(*group),
        ),
    };
    println!(
        "own-numbers: process={} group={} session={} parent={parent} group_vs_parent={} \
         group_vs_session={}",
        own.process(),
        Said::of(own.group()).text(),
        Said::of(own.session()).text(),
        compared(group_against_parents_group),
        compared(own.group().same_set_as(own.session())),
    );
}

/// Runs this test program as a child that prints its numbers, in a group of its own or in this
/// process's group, in a session of its own (`own-session`) or in this process's session.
fn child(mode: &str, own_group: bool) -> Report {
    let mut command = Command::new(std::env::current_exe().expect("this test program"));
    command
        .args([
            "--ignored",
            "--exact",
            "report_numbers",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env(CHILD_MODE, mode)
        .stdin(Stdio::null());
    if own_group {
        command.process_group(0);
    }
    let output = command.output().expect("the child runs");
    assert!(output.status.success(), "the child failed: {output:?}");
    let text = String::from_utf8(output.stdout).expect("the child prints text");
    let line = text
        .lines()
        .find_map(|line| line.split_once("own-numbers: ").map(|(_, numbers)| numbers))
        .unwrap_or_else(|| panic!("the child printed no numbers: {text}"));
    Report::parse(line)
}

/// This process's numbers agree with what the other readers say of it, and its parent is the
/// process that the system names.
#[test]
fn l0_the_numbers_of_this_process_agree_with_the_other_readers() {
    let own = Own::read();
    assert_eq!(own.process(), std::process::id());
    assert_eq!(
        process_group_of(own.process()).same_set_as(own.group()),
        Some(true),
        "the group by `getpgrp` and the group by the process's own entry"
    );
    #[cfg(any(target_os = "linux", target_os = "android"))]
    assert_eq!(
        session_of(own.process()).same_set_as(own.session()),
        Some(true),
        "the session by `getsid` and the session by the process's own entry"
    );
    match own.parent() {
        Parent::None => assert_eq!(parent_id(), 0, "no parent only where the system says 0"),
        Parent::Is { number, .. } => assert_eq!(*number, parent_id()),
    }
}

/// A child that starts a session of its own reports its own number as its process, its group and
/// its session; its parent is this process; and it shares neither group nor session with it.
#[test]
fn l1_a_child_in_a_session_of_its_own_reports_its_own_numbers() {
    let own = Own::read();
    let report = child("own-session", false);
    assert_ne!(report.process, own.process(), "a child is another process");
    assert_eq!(report.group, Said::Number(report.process));
    assert_eq!(report.session, Said::Number(report.process));
    assert_eq!(report.group_against_session, Some(true));
    assert_eq!(
        report.parent.as_ref().map(|(number, _)| *number),
        Some(own.process()),
        "the parent is the process that started the child"
    );
    assert_ne!(
        own.group().number(),
        Some(report.process),
        "this process's group is not the child's"
    );
    assert_ne!(
        own.session().number(),
        Some(report.process),
        "this process's session is not the child's"
    );
    assert_eq!(report.group_against_parents_group, Some(false));
}

/// A child in a group of its own and in this process's session reports its own number as its
/// group and this process's session as its session, and the two differ.
#[test]
fn l2_a_child_in_a_group_of_its_own_keeps_this_processs_session() {
    let own = Own::read();
    let report = child("plain", true);
    assert_eq!(report.group, Said::Number(report.process));
    assert_eq!(
        Some(report.session),
        own.session().number().map(Said::Number),
        "the session is this process's"
    );
    assert_eq!(
        report.group_against_session,
        Some(false),
        "the group and the session differ"
    );
}

/// A child in a group of its own reports this process as its parent and this process's group as
/// the parent's group, and that group differs from the child's own.
#[test]
fn l3_a_child_in_a_group_of_its_own_reports_this_processs_group_as_its_parents() {
    let own = Own::read();
    let report = child("plain", true);
    let (number, group) = report.parent.expect("a parent in this namespace");
    assert_eq!(number, own.process(), "the parent is this process");
    assert_eq!(
        Some(&group),
        own.group().number().map(Said::Number).as_ref(),
        "the parent's group is this process's group"
    );
    assert_ne!(
        Said::Number(report.process),
        group,
        "the child's own group is not its parent's"
    );
    assert_eq!(report.group_against_parents_group, Some(false));
}
