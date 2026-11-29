//! What a build list entry gives, what it lacks, and what a real start of it refuses.
//!
//! A case reads fields of its entry. A field the entry lists in `missing` is missing, and a case
//! that reads it stops where `NEEDS` names the case for that field: it is never read as empty.
//! [`check`] names, for each case, the fields it reads that the entry lacks, and says whose gap
//! each is. It lists what a real start of the entry refuses: an entry with no isolation contract, an
//! entry of a package other than Codex's with no `missing` member, an entry with an account and no
//! `turn_line`, and a build the entry does not name or digest.

use std::collections::BTreeMap;
use std::fmt;

use crate::build::{Build, Launch};

/// The package whose isolation the driver keeps in its own arm.
const CODEX_PACKAGE: &str = "kalareach/codex";

/// Whose gap a missing field is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// The entry lacks a value that the agent's own program or screens could give.
    EntryField,
    /// The product cannot give the part what it needs yet: a script or wheel pin, no newer build,
    /// no account.
    ProductGap,
    /// The entry's value cannot be read until the driver learns to read it.
    HarnessGap,
    /// The agent itself lacks what the part needs, and the entry says so by giving no value: a
    /// build that shows no composer before an account is signed in.
    AgentLimit,
}

/// A field a part reads that the entry lacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    /// The part that reads the field.
    pub part: &'static str,
    /// The field's dotted path in the entry.
    pub field: String,
    /// Whose gap it is.
    pub class: Class,
    /// Why the field is missing, as the entry says it or as the check states it.
    pub reason: String,
}

/// What a real start of an entry refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The entry lacks members of the isolation contract.
    NoIsolation(Vec<&'static str>),
    /// An entry with an account gives no `turn_line`.
    NoTurnLine,
    /// A build the entry names has no digest.
    NotDigested(&'static str),
    /// A field the entry lists as missing is not one a part reads, or is given as well.
    Contradiction(String),
    /// An entry of another package than Codex's has no `missing` member.
    NoMissing,
    /// A build the entry names no pinned file for.
    NoPinnedFile(&'static str),
}

impl fmt::Display for Refusal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoIsolation(members) => write!(
                out,
                "the entry gives no isolation contract: it lacks {}, so a real start of it is refused",
                members.join(", ")
            ),
            Self::NoTurnLine => write!(
                out,
                "the entry has an account and no turn_line, so no real case can count the agent's \
                 turns and a real start of it is refused"
            ),
            Self::NotDigested(program) => write!(
                out,
                "the entry gives no digest for {program}, so a real start of it is refused"
            ),
            Self::Contradiction(text) => write!(out, "{text}"),
            Self::NoPinnedFile(program) => write!(
                out,
                "the entry names no pinned file for {program}, so a real start of it is refused"
            ),
            Self::NoMissing => write!(
                out,
                "the entry has no `missing` member, so a field it lacks would read as empty, and a \
                 real start of it is refused"
            ),
        }
    }
}

/// What [`check`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The fields the parts read that the entry lacks.
    pub gaps: Vec<Gap>,
    /// What a real start of the entry refuses.
    pub refusals: Vec<Refusal>,
    /// The runtimes the harness compares with its own placed copy, which the entry does not digest.
    pub placed: Vec<String>,
}

/// The gaps that the driver, not the entry, must close: a field of a package that the entry lists
/// as missing until the driver can read it, with what the driver lacks.
pub const HARNESS_GAPS: [(&str, &str, &str); 2] = [
    (
        "kalareach/gemini-cli",
        "account.turn_line",
        "the record reader does not tell a typed prompt from the other user messages that start with text: the lines that rewrite the whole message list, function responses and synthetic messages",
    ),
    (
        "kalareach/kimi-code-cli",
        "account.image_line",
        "the record holds an image of ordinary size as a reference to a blob store that the driver does not read",
    ),
];

const PROMPT_LINE_UNREADABLE: &str = "the line also marks a tool's answer and the lines that rewrite the message list, so a count by it needs reader rules the driver does not have";

/// The values that an entry gives and the driver cannot read yet: a field of a package, with what
/// the driver lacks.
pub const HARNESS_VALUES: [(&str, &str, &str, &str); 6] = [
    (
        "kalareach/gemini-cli",
        "8a",
        "transcript",
        "the agent names the record's folder by its own registry of projects, a short name with a number added where the name is taken, which the place's two placeholders cannot give",
    ),
    (
        "kalareach/gemini-cli",
        "2a",
        "account.prompt_line",
        PROMPT_LINE_UNREADABLE,
    ),
    (
        "kalareach/gemini-cli",
        "3",
        "account.prompt_line",
        PROMPT_LINE_UNREADABLE,
    ),
    (
        "kalareach/gemini-cli",
        "4",
        "account.prompt_line",
        PROMPT_LINE_UNREADABLE,
    ),
    (
        "kalareach/gemini-cli",
        "7",
        "account.prompt_line",
        PROMPT_LINE_UNREADABLE,
    ),
    (
        "kalareach/gemini-cli",
        "7f",
        "account.prompt_line",
        PROMPT_LINE_UNREADABLE,
    ),
];

/// The fields each case reads, by the case's name: the parts of the qualification, and the cases of
/// the gateway (`gateway-3` is the thread case, which only Codex's entry fills). `account.draft` is
/// read by every case that starts the agent with the person's login: parts 1, 2a, 3, 4, 6b, 7, 7f
/// and 14.35g, and the gateway cases `gateway-1` to `gateway-5`. The probe-only run of 6b starts no
/// agent and does not read it. `account.turn_line` is read by every real case with a login, whose
/// turns are counted by it. A real case with no login, of an entry with no `turn_line`, counts the
/// files of the agent's record folder instead (`held::audit_end`).
const NEEDS: [(&str, &[&str]); 15] = [
    ("1", &["account.image_line", "account.draft"]),
    ("2a", &["account.draft"]),
    ("3", &["account.draft"]),
    ("4", &["account.turn_line", "account.draft"]),
    ("6a", &["newer.isolated"]),
    ("6b", &["newer.isolated", "account.draft"]),
    ("7", &["account.draft", "account.resume_refused"]),
    (
        "7f",
        &["account.draft", "account.resume_refused", "account.fork"],
    ),
    ("gateway-1", &["account.draft"]),
    ("gateway-2", &["account.draft"]),
    (
        "gateway-3",
        &[
            "account.draft",
            "account.commands.fork",
            "account.commands.new",
            "account.commands.quit",
        ],
    ),
    ("gateway-4", &["account.draft"]),
    ("gateway-5", &["account.draft"]),
    ("14.03a", &["composer"]),
    ("14.35g", &["account.turn_line", "account.draft"]),
];

/// The fields the probe-only run does not read: it produces `newer.isolated`, and it starts no
/// agent, so it reads no start draft.
const PROBE_ONLY_SKIPS: [&str; 2] = ["newer.isolated", "account.draft"];

/// The keys of `missing` that the isolation contract reads and no part reads: `isolation.startup`
/// and `isolation.person_trees` for every entry, and `isolation.installs_off` and
/// `isolation.absent` for an entry with no account.
const ISOLATION_KEYS: [(&str, &str); 4] = [
    ("isolation.startup", "startup controls"),
    ("isolation.person_trees", "person trees"),
    ("isolation.installs_off", "installs-off switches"),
    ("isolation.absent", "absent files"),
];

fn isolation_members(build: &Build, key: &str) -> Option<(&'static str, bool)> {
    let &(_, what) = ISOLATION_KEYS.iter().find(|(named, _)| *named == key)?;
    let isolation = build.isolation.as_ref();
    let given = match key {
        "isolation.startup" => isolation.is_some_and(|isolation| !isolation.startup.is_empty()),
        "isolation.person_trees" => {
            isolation.is_some_and(|isolation| !isolation.person_trees.is_empty())
        }
        "isolation.installs_off" if build.account.is_none() => {
            isolation.is_some_and(|isolation| !isolation.installs_off.is_empty())
        }
        "isolation.absent" if build.account.is_none() => {
            isolation.is_some_and(|isolation| !isolation.absent.is_empty())
        }
        _ => return None,
    };
    Some((what, given))
}

/// Whether the entry gives members for `field`: a value that is not empty.
fn has_members(build: &Build, field: &str) -> bool {
    let account = build.account.as_ref();
    match field {
        "account.image_line" => account.is_some_and(|account| account.image_line.is_some()),
        "account.turn_line" => account.is_some_and(|account| account.turn_line.is_some()),
        "account.draft" => account.is_some_and(|account| !account.draft.is_empty()),
        "account.resume_refused" => {
            account.is_some_and(|account| !account.resume_refused.is_empty())
        }
        "account.fork" => account.is_some_and(|account| !account.fork.is_empty()),
        "account.commands.fork" | "account.commands.new" | "account.commands.quit" => account
            .zip(field.rsplit('.').next())
            .is_some_and(|(account, command)| account.commands.contains_key(command)),
        "composer" => build.composer.is_some(),
        "account.prompt_line" => account.is_some_and(|account| !account.prompt_line.is_empty()),
        "transcript" => !build.transcript.is_empty(),
        "newer.isolated" => build
            .newer
            .as_ref()
            .is_some_and(|newer| !newer.isolated.is_empty()),
        _ => false,
    }
}

/// Whether the entry gives a value for `field`, a dotted path of [`NEEDS`]. An empty list is a
/// value: the entry states that the list is empty, and that statement rests on a positive finding.
fn given(build: &Build, field: &str) -> bool {
    has_members(build, field)
        // An entry with an account states its lists.
        || (build.account.is_some()
            && matches!(
                field,
                "account.draft" | "account.resume_refused" | "account.fork"
            ))
}

/// Whether `text` is a SHA-256 digest in hexadecimal.
fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Checks `build` as the entry of the parts and of a real start.
#[must_use]
pub fn check(build: &Build) -> Report {
    let mut report = Report::default();
    for (part, fields) in NEEDS {
        for &field in fields {
            if build.account.is_none() && field.starts_with("account.") {
                if !report.gaps.iter().any(|gap| gap.part == part) {
                    report.gaps.push(Gap {
                        part,
                        field: "account".to_owned(),
                        class: Class::ProductGap,
                        reason: build.no_account.clone().unwrap_or_default(),
                    });
                }
                continue;
            }
            // A newer build is probed with an account's own commands; an entry with no account has
            // the isolation contract of its own, and one with no newer build has the gap named below.
            if field == "newer.isolated" && (build.newer.is_none() || build.account.is_none()) {
                continue;
            }
            let listed = build
                .missing
                .as_ref()
                .and_then(|missing| missing.get(field));
            if listed.is_none() && given(build, field) {
                continue;
            }
            // An entry with an account that gives no composer says that the build shows none before
            // an account is signed in: the agent's limit, not a gap of the entry. A listing is
            // unknown evidence and keeps the entry's gap below.
            if field == "composer" && listed.is_none() && build.account.is_some() {
                report.gaps.push(Gap {
                    part,
                    field: field.to_owned(),
                    class: Class::AgentLimit,
                    reason: "the entry gives no composer, which says that the build shows none \
                             before an account is signed in, so part 14.03a is not run"
                        .to_owned(),
                });
                continue;
            }
            let harness = HARNESS_GAPS
                .iter()
                .find(|(package, named, _)| *package == build.package && *named == field);
            report.gaps.push(Gap {
                part,
                field: field.to_owned(),
                class: if harness.is_some() {
                    Class::HarnessGap
                } else {
                    Class::EntryField
                },
                reason: listed.cloned().unwrap_or_else(|| {
                    "the entry gives no value and does not list it as missing".to_owned()
                }),
            });
        }
    }
    for (package, part, field, reason) in HARNESS_VALUES {
        if package == build.package && has_members(build, field) {
            report.gaps.push(Gap {
                part,
                field: field.to_owned(),
                class: Class::HarnessGap,
                reason: reason.to_owned(),
            });
        }
    }
    let read: Vec<&str> = NEEDS
        .iter()
        .flat_map(|(_, fields)| fields.iter().copied())
        .collect();
    for field in build.missing.iter().flat_map(BTreeMap::keys) {
        if let Some((what, given)) = isolation_members(build, field) {
            if given {
                report.refusals.push(Refusal::Contradiction(format!(
                    "the entry lists {field} as missing and gives {what}"
                )));
            }
        } else if !read.contains(&field.as_str()) {
            report.refusals.push(Refusal::Contradiction(format!(
                "the entry lists {field} as missing, and no part reads it"
            )));
        } else if has_members(build, field) {
            report.refusals.push(Refusal::Contradiction(format!(
                "the entry lists {field} as missing and gives it"
            )));
        }
    }
    if matches!(build.launch, Launch::Script | Launch::Wheel) {
        report.gaps.push(Gap {
            part: "naming",
            field: "launch".to_owned(),
            class: Class::ProductGap,
            reason: "the pipeline never names a script or a wheel pin".to_owned(),
        });
    }
    if build.newer.is_none() {
        report.gaps.push(Gap {
            part: "6a",
            field: "newer".to_owned(),
            class: Class::ProductGap,
            reason: build.no_newer.clone().unwrap_or_default(),
        });
    }
    report.placed = build
        .runtime
        .iter()
        .map(|runtime| runtime.display().to_string())
        .collect();
    // Codex's entry is exempt while its live entry and the runner's projection carry no `missing`
    // member. The exemption ends when the projection gives every entry a `missing` member: a Codex
    // entry with none is then refused like any other.
    if build.package != CODEX_PACKAGE {
        let isolation = build.isolation.as_ref();
        let own = |from_account: Option<usize>, from_isolation: Option<usize>| {
            from_account.or(from_isolation).unwrap_or(0) > 0
        };
        let mut lacking = Vec::new();
        if isolation.is_none_or(|isolation| isolation.person_trees.is_empty()) {
            lacking.push("person_trees");
        }
        if !own(
            build
                .account
                .as_ref()
                .map(|account| account.installs_off.len()),
            isolation.map(|isolation| isolation.installs_off.len()),
        ) {
            lacking.push("installs_off");
        }
        if !own(
            build.account.as_ref().map(|account| account.absent.len()),
            isolation.map(|isolation| isolation.absent.len()),
        ) {
            lacking.push("absent");
        }
        let stated = build
            .missing
            .as_ref()
            .and_then(|missing| missing.get("isolation.startup"))
            .is_some_and(|reason| !reason.trim().is_empty());
        if !stated && isolation.is_none_or(|isolation| isolation.startup.is_empty()) {
            lacking.push("startup");
        }
        if !lacking.is_empty() {
            report.refusals.push(Refusal::NoIsolation(lacking));
        }
        if build.missing.is_none() {
            report.refusals.push(Refusal::NoMissing);
        }
    }
    if build
        .account
        .as_ref()
        .is_some_and(|account| account.turn_line.is_none())
    {
        report.refusals.push(Refusal::NoTurnLine);
    }
    if !is_digest(&build.sha256) {
        report
            .refusals
            .push(Refusal::NotDigested("the pinned build"));
    }
    if build.pinned.is_empty() {
        report
            .refusals
            .push(Refusal::NoPinnedFile("the pinned build"));
    }
    if build
        .newer
        .as_ref()
        .is_some_and(|newer| !is_digest(&newer.sha256))
    {
        report
            .refusals
            .push(Refusal::NotDigested("the newer build"));
    }
    if build
        .newer
        .as_ref()
        .is_some_and(|newer| newer.pinned.is_empty())
    {
        report
            .refusals
            .push(Refusal::NoPinnedFile("the newer build"));
    }
    report
}

/// Why the case `case` has nothing to read on `build`: it reads fields that the entry lists as
/// missing, and a missing field is never read as empty. Names each field with the entry's reason;
/// none where the case reads no field the entry lists; the probe-only run, which produces
/// `newer.isolated` and starts no agent, is not stopped for that field or for `account.draft`.
#[must_use]
pub fn missing_for(build: &Build, case: &str, probe_only: bool) -> Option<String> {
    let missing = build.missing.as_ref()?;
    let listed: Vec<String> = NEEDS
        .iter()
        .filter(|(part, _)| *part == case)
        .flat_map(|(_, fields)| fields.iter())
        .filter(|field| !(probe_only && PROBE_ONLY_SKIPS.contains(*field)))
        .filter_map(|field| {
            missing
                .get(*field)
                .map(|reason| format!("{field} ({reason})"))
        })
        .collect();
    (!listed.is_empty()).then(|| {
        format!(
            "part {case} reads fields that the entry lists as missing, so it is not run: {}",
            listed.join("; ")
        )
    })
}

/// Refuses a real start of `build` with every reason [`check`] gives, joined; nothing where it
/// gives none. A start with no `login` sends no prompt and counts no turn, so the entry's want of
/// a `turn_line` ([`Refusal::NoTurnLine`]) is no reason to refuse it; every other reason holds.
///
/// # Errors
///
/// Returns what the entry lacks for a real start.
pub fn refuse_real_start(build: &Build, login: bool) -> Result<(), String> {
    let refusals: Vec<Refusal> = check(build)
        .refusals
        .into_iter()
        .filter(|refusal| login || *refusal != Refusal::NoTurnLine)
        .collect();
    if refusals.is_empty() {
        Ok(())
    } else {
        Err(refusals
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::committed::build_of;

    const PACKAGES: [&str; 8] = [
        "kalareach/claude-code",
        "kalareach/codex",
        "kalareach/gemini-cli",
        "kalareach/kimi-cli",
        "kalareach/kimi-code-cli",
        "kalareach/opencode",
        "kalareach/opencode-attach",
        "kalareach/qoder-cli",
    ];

    fn found(package: &str) -> Vec<(&'static str, String, Class)> {
        let mut found: Vec<_> = check(&build_of(package))
            .gaps
            .into_iter()
            .map(|gap| (gap.part, gap.field, gap.class))
            .collect();
        found.sort();
        found
    }

    fn expected(rows: &[(&'static str, &str, Class)]) -> Vec<(&'static str, String, Class)> {
        let mut rows: Vec<_> = rows
            .iter()
            .map(|(part, field, class)| (*part, (*field).to_owned(), *class))
            .collect();
        rows.sort();
        rows
    }

    /// Each committed entry has the gaps per case that its fields and its reasons state, each with
    /// its class. No committed entry gives `newer.isolated`, so each entry with an account and a
    /// newer build lacks it in both upgrade cases; an entry with no account has the isolation
    /// contract of its own instead.
    #[test]
    fn the_gaps_of_each_committed_entry_are_named_per_part_and_classed() {
        use Class::{AgentLimit, EntryField, HarnessGap, ProductGap};
        let accountless = [
            ("1", "account", ProductGap),
            ("2a", "account", ProductGap),
            ("3", "account", ProductGap),
            ("4", "account", ProductGap),
            ("6b", "account", ProductGap),
            ("7", "account", ProductGap),
            ("7f", "account", ProductGap),
            ("gateway-1", "account", ProductGap),
            ("gateway-2", "account", ProductGap),
            ("gateway-3", "account", ProductGap),
            ("gateway-4", "account", ProductGap),
            ("gateway-5", "account", ProductGap),
            ("14.35g", "account", ProductGap),
        ];
        let upgrade = [
            ("6a", "newer.isolated", EntryField),
            ("6b", "newer.isolated", EntryField),
        ];
        let with_upgrade = |rows: &[(&'static str, &str, Class)]| {
            let mut all = rows.to_vec();
            all.extend(upgrade);
            expected(&all)
        };
        assert_eq!(
            found("kalareach/codex"),
            with_upgrade(&[("14.03a", "composer", AgentLimit)])
        );
        assert_eq!(
            found("kalareach/claude-code"),
            with_upgrade(&[
                ("4", "account.turn_line", EntryField),
                ("14.35g", "account.turn_line", EntryField),
            ])
        );
        assert_eq!(
            found("kalareach/gemini-cli"),
            with_upgrade(&[
                ("2a", "account.prompt_line", HarnessGap),
                ("3", "account.prompt_line", HarnessGap),
                ("4", "account.prompt_line", HarnessGap),
                ("7", "account.prompt_line", HarnessGap),
                ("7f", "account.prompt_line", HarnessGap),
                ("8a", "transcript", HarnessGap),
                ("4", "account.turn_line", HarnessGap),
                ("14.35g", "account.turn_line", HarnessGap),
                ("7", "account.resume_refused", EntryField),
                ("7f", "account.resume_refused", EntryField),
                ("7f", "account.fork", EntryField),
                ("gateway-3", "account.commands.fork", EntryField),
                ("14.03a", "composer", AgentLimit),
                ("naming", "launch", ProductGap),
            ])
        );
        assert_eq!(
            found("kalareach/kimi-code-cli"),
            with_upgrade(&[
                ("1", "account.image_line", HarnessGap),
                ("1", "account.draft", EntryField),
                ("2a", "account.draft", EntryField),
                ("3", "account.draft", EntryField),
                ("4", "account.draft", EntryField),
                ("6b", "account.draft", EntryField),
                ("7", "account.draft", EntryField),
                ("7", "account.resume_refused", EntryField),
                ("7f", "account.draft", EntryField),
                ("7f", "account.resume_refused", EntryField),
                ("7f", "account.fork", EntryField),
                ("gateway-1", "account.draft", EntryField),
                ("gateway-2", "account.draft", EntryField),
                ("gateway-3", "account.draft", EntryField),
                ("gateway-4", "account.draft", EntryField),
                ("gateway-5", "account.draft", EntryField),
                ("14.35g", "account.draft", EntryField),
            ])
        );
        assert_eq!(
            found("kalareach/opencode"),
            with_upgrade(&[
                ("1", "account.draft", EntryField),
                ("2a", "account.draft", EntryField),
                ("3", "account.draft", EntryField),
                ("4", "account.draft", EntryField),
                ("6b", "account.draft", EntryField),
                ("7", "account.draft", EntryField),
                ("7", "account.resume_refused", EntryField),
                ("7f", "account.draft", EntryField),
                ("7f", "account.resume_refused", EntryField),
                ("gateway-1", "account.draft", EntryField),
                ("gateway-2", "account.draft", EntryField),
                ("gateway-3", "account.commands.fork", EntryField),
                ("gateway-3", "account.draft", EntryField),
                ("gateway-4", "account.draft", EntryField),
                ("gateway-5", "account.draft", EntryField),
                ("14.35g", "account.draft", EntryField),
            ])
        );
        let mut qoder = accountless.to_vec();
        qoder.push(("14.03a", "composer", EntryField));
        assert_eq!(found("kalareach/qoder-cli"), expected(&qoder));
        assert_eq!(found("kalareach/opencode-attach"), expected(&accountless));
        let mut kimi = accountless.to_vec();
        kimi.push(("naming", "launch", ProductGap));
        kimi.push(("6a", "newer", ProductGap));
        assert_eq!(found("kalareach/kimi-cli"), expected(&kimi));
    }

    /// A build with an account and no composer is a limit of the agent, which the entry states by
    /// giving none; one that lists the composer as missing, or has no account and gives none, has a
    /// gap of its own entry, with the entry's reason.
    #[test]
    fn a_build_with_an_account_and_no_composer_is_a_limit_of_the_agent_and_a_listed_one_is_an_entry_gap()
     {
        let composer_gap = |build: &Build| {
            check(build)
                .gaps
                .into_iter()
                .find(|gap| gap.part == "14.03a" && gap.field == "composer")
        };
        let limit = composer_gap(&build_of("kalareach/codex"))
            .expect("an entry with an account and no composer has a composer gap");
        assert_eq!(limit.class, Class::AgentLimit);
        assert_eq!(
            limit.reason,
            "the entry gives no composer, which says that the build shows none before an account \
             is signed in, so part 14.03a is not run"
        );
        let mut listed = build_of("kalareach/codex");
        listed
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("composer".to_owned(), "not found in the program".to_owned());
        let listed = composer_gap(&listed).expect("a listed composer has a composer gap");
        assert_eq!(listed.class, Class::EntryField);
        assert_eq!(listed.reason, "not found in the program");
        let qoder = composer_gap(&build_of("kalareach/qoder-cli"))
            .expect("an entry with no account that lists its composer has a composer gap");
        assert_eq!(qoder.class, Class::EntryField);
        assert!(qoder.reason.starts_with("not found"), "{}", qoder.reason);
        let mut unlisted = build_of("kalareach/qoder-cli");
        unlisted
            .missing
            .as_mut()
            .expect("a missing member")
            .remove("composer");
        let unlisted = composer_gap(&unlisted).expect("an entry with no composer has a gap");
        assert_eq!(unlisted.class, Class::EntryField);
        assert_eq!(
            unlisted.reason,
            "the entry gives no value and does not list it as missing"
        );
    }

    /// A real start of a committed entry is refused only where the entry has an account and no
    /// `turn_line`.
    #[test]
    fn a_real_start_of_a_committed_entry_is_refused_only_where_it_has_no_turn_line_for_its_account()
    {
        for package in PACKAGES {
            let refusals = check(&build_of(package)).refusals;
            let wanted = match package {
                "kalareach/claude-code" | "kalareach/gemini-cli" => vec![Refusal::NoTurnLine],
                _ => Vec::new(),
            };
            assert_eq!(refusals, wanted, "{package}");
        }
    }

    /// A `turn_line` the entry lists as missing is missing and never read as empty: the real start
    /// is refused and names the field, and the entry that gives one and drops the listing is not.
    #[test]
    fn a_turn_line_listed_as_missing_is_refused_and_never_read_as_empty() {
        let claude = build_of("kalareach/claude-code");
        let report = check(&claude);
        assert!(report.refusals.contains(&Refusal::NoTurnLine), "{report:?}");
        assert!(
            report
                .gaps
                .iter()
                .any(|gap| gap.field == "account.turn_line" && gap.reason.starts_with("not found")),
            "{report:?}"
        );
        let mut given = claude.clone();
        given.account.as_mut().expect("an account").turn_line =
            Some("\"type\":\"turn\"".to_owned());
        let both = check(&given);
        assert!(
            both.refusals.iter().any(|refusal| matches!(
                refusal, Refusal::Contradiction(text) if text.contains("account.turn_line")
            )),
            "{both:?}"
        );
        given
            .missing
            .as_mut()
            .expect("a missing member")
            .remove("account.turn_line");
        assert_eq!(check(&given).refusals, Vec::new());
    }

    /// A key of `missing` that no part reads is refused, naming the key.
    #[test]
    fn a_key_listed_as_missing_that_no_part_reads_is_refused() {
        let mut build = build_of("kalareach/opencode");
        build
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("account.nonsense".to_owned(), "a typing mistake".to_owned());
        assert!(check(&build).refusals.iter().any(|refusal| matches!(
            refusal, Refusal::Contradiction(text) if text.contains("account.nonsense")
        )));
    }

    /// A field the entry lists as missing and gives members for is refused, whichever field it is.
    #[test]
    fn a_field_listed_as_missing_and_given_is_refused_for_every_field() {
        let contradicts = |build: &Build, field: &str| {
            check(build).refusals.iter().any(|refusal| {
                matches!(refusal, Refusal::Contradiction(text)
                    if text.contains(&format!("lists {field} as missing and gives it")))
            })
        };
        let list = |build: &mut Build, field: &str| {
            build
                .missing
                .as_mut()
                .expect("a missing member")
                .insert(field.to_owned(), "listed".to_owned());
        };
        let words = || vec!["a text".to_owned()];
        let mut build = build_of("kalareach/opencode");
        build.account.as_mut().expect("an account").draft = words();
        assert!(contradicts(&build, "account.draft"), "draft");
        let mut build = build_of("kalareach/gemini-cli");
        build.account.as_mut().expect("an account").resume_refused = words();
        assert!(
            contradicts(&build, "account.resume_refused"),
            "resume_refused"
        );
        let mut build = build_of("kalareach/gemini-cli");
        build.account.as_mut().expect("an account").fork = words();
        assert!(contradicts(&build, "account.fork"), "fork");
        let mut build = build_of("kalareach/gemini-cli");
        build
            .account
            .as_mut()
            .expect("an account")
            .commands
            .insert("fork".to_owned(), "/fork".to_owned());
        assert!(
            contradicts(&build, "account.commands.fork"),
            "commands.fork"
        );
        let mut build = build_of("kalareach/kimi-code-cli");
        build.account.as_mut().expect("an account").image_line = Some("\"image\"".to_owned());
        assert!(contradicts(&build, "account.image_line"), "image_line");
        let mut build = build_of("kalareach/kimi-code-cli");
        list(&mut build, "composer");
        assert!(contradicts(&build, "composer"), "composer");
        let mut build = build_of("kalareach/codex");
        list(&mut build, "newer.isolated");
        let probes = build.account.as_ref().expect("an account").isolated.clone();
        build.newer.as_mut().expect("a newer build").isolated = probes;
        assert!(contradicts(&build, "newer.isolated"), "newer.isolated");
        let alone = build_of("kalareach/gemini-cli");
        assert!(
            !check(&alone)
                .refusals
                .iter()
                .any(|refusal| matches!(refusal, Refusal::Contradiction(_))),
            "an entry that lists fields it does not give is not contradictory"
        );
    }

    /// A real start is refused for an entry that lacks the isolation contract, naming what it lacks:
    /// the trees and the startup controls for an entry with an account, and every member for one
    /// with none. The Codex entry keeps its own.
    #[test]
    fn a_real_start_is_refused_for_an_entry_with_no_isolation_contract() {
        let mut opencode = build_of("kalareach/opencode");
        opencode.isolation = None;
        assert_eq!(
            check(&opencode).refusals,
            vec![Refusal::NoIsolation(vec!["person_trees", "startup"])]
        );
        let mut attach = build_of("kalareach/opencode-attach");
        attach.isolation = None;
        assert_eq!(
            check(&attach).refusals,
            vec![Refusal::NoIsolation(vec![
                "person_trees",
                "installs_off",
                "absent",
                "startup"
            ])]
        );
        let mut codex = build_of("kalareach/codex");
        codex.isolation = None;
        assert_eq!(check(&codex).refusals, Vec::new());
    }

    /// A real start is refused for a non-Codex entry that gives no startup controls, unless the
    /// entry states why in `missing`: the stated reason is accepted, and an empty one is not.
    #[test]
    fn a_real_start_is_refused_for_an_entry_with_no_startup_controls_unless_it_states_why() {
        let mut opencode = build_of("kalareach/opencode");
        opencode
            .isolation
            .as_mut()
            .expect("isolation")
            .startup
            .clear();
        assert_eq!(
            check(&opencode).refusals,
            vec![Refusal::NoIsolation(vec!["startup"])]
        );
        let stated = |reason: &str| {
            let mut build = opencode.clone();
            build
                .missing
                .as_mut()
                .expect("a missing member")
                .insert("isolation.startup".to_owned(), reason.to_owned());
            check(&build).refusals
        };
        assert_eq!(stated("the agent starts nothing of its own"), Vec::new());
        assert_eq!(
            stated("  "),
            vec![Refusal::NoIsolation(vec!["startup"])],
            "an empty reason is not one"
        );
        let mut both = build_of("kalareach/opencode");
        both.missing
            .as_mut()
            .expect("a missing member")
            .insert("isolation.startup".to_owned(), "no controls".to_owned());
        assert!(
            check(&both).refusals.iter().any(|refusal| matches!(
                refusal, Refusal::Contradiction(text) if text.contains("isolation.startup")
            )),
            "an entry that gives startup controls and lists them as missing contradicts itself"
        );
    }

    /// Whether the check refuses `build` for listing `key` as missing and giving `what`.
    fn contradicts_by_giving(build: &Build, key: &str, what: &str) -> bool {
        check(build).refusals.iter().any(|refusal| {
            matches!(refusal, Refusal::Contradiction(text)
                if *text == format!("the entry lists {key} as missing and gives {what}"))
        })
    }

    /// An entry that lists the person trees as missing and gives them contradicts itself.
    #[test]
    fn person_trees_listed_as_missing_and_given_are_refused() {
        let mut build = build_of("kalareach/opencode");
        build
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("isolation.person_trees".to_owned(), "listed".to_owned());
        assert!(contradicts_by_giving(
            &build,
            "isolation.person_trees",
            "person trees"
        ));
    }

    /// An entry with no account that lists its installs-off switches as missing and gives them
    /// contradicts itself.
    #[test]
    fn installs_off_listed_as_missing_and_given_are_refused_for_an_entry_with_no_account() {
        let mut build = build_of("kalareach/opencode-attach");
        build
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("isolation.installs_off".to_owned(), "listed".to_owned());
        assert!(contradicts_by_giving(
            &build,
            "isolation.installs_off",
            "installs-off switches"
        ));
    }

    /// An entry with no account that lists its absent files as missing and gives them contradicts
    /// itself.
    #[test]
    fn absent_files_listed_as_missing_and_given_are_refused_for_an_entry_with_no_account() {
        let mut build = build_of("kalareach/opencode-attach");
        build
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("isolation.absent".to_owned(), "listed".to_owned());
        assert!(contradicts_by_giving(
            &build,
            "isolation.absent",
            "absent files"
        ));
    }

    /// An isolation key that the entry lists as missing and does not give is no contradiction, and
    /// a real start is still refused for what the entry lacks. For an entry with an account, the
    /// keys of the installs-off switches and the absent files are keys that no part reads.
    #[test]
    fn an_isolation_key_listed_as_missing_is_known_to_the_check_where_it_applies() {
        let mut bare = build_of("kalareach/opencode");
        bare.isolation
            .as_mut()
            .expect("isolation")
            .person_trees
            .clear();
        bare.missing.as_mut().expect("a missing member").insert(
            "isolation.person_trees".to_owned(),
            "no tree was found".to_owned(),
        );
        assert_eq!(
            check(&bare).refusals,
            vec![Refusal::NoIsolation(vec!["person_trees"])],
            "listed and not given: no contradiction, and the start is refused for the lack"
        );
        let mut account = build_of("kalareach/opencode");
        account
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("isolation.installs_off".to_owned(), "listed".to_owned());
        assert!(
            check(&account).refusals.iter().any(|refusal| matches!(
                refusal, Refusal::Contradiction(text)
                    if text.contains("isolation.installs_off") && text.contains("no part reads it")
            )),
            "an entry with an account has its installs-off switches in the account"
        );
    }

    /// An entry of another package than Codex's with no `missing` member is refused for a real
    /// start, since a projection that dropped the member would make every missing field read as
    /// empty; the Codex entry, which lists none, is not.
    #[test]
    fn a_real_start_is_refused_for_a_non_codex_entry_with_no_missing_member() {
        let mut opencode = build_of("kalareach/opencode");
        opencode.missing = None;
        let mut codex = build_of("kalareach/codex");
        codex.missing = None;
        for login in [false, true] {
            let why = refuse_real_start(&opencode, login)
                .expect_err("an entry that has no `missing` member is refused");
            assert!(why.contains("no `missing` member"), "{why}");
            assert_eq!(refuse_real_start(&codex, login), Ok(()));
        }
    }

    /// A case that reads a field the entry lists as missing is stopped, naming the field and the
    /// entry's reason; a case that reads none the entry lists, and one that no table names, is not.
    /// The probe-only run, which produces `newer.isolated`, is not stopped for that field.
    #[test]
    fn a_case_that_reads_a_field_the_entry_lists_as_missing_is_stopped_naming_the_field_and_its_reason()
     {
        let listed: [(&str, &str, &[&str]); 5] = [
            (
                "kalareach/opencode",
                "account.draft",
                &[
                    "1",
                    "2a",
                    "3",
                    "4",
                    "6b",
                    "7",
                    "7f",
                    "gateway-1",
                    "gateway-2",
                    "gateway-3",
                    "gateway-4",
                    "gateway-5",
                ],
            ),
            (
                "kalareach/gemini-cli",
                "account.resume_refused",
                &["7", "7f"],
            ),
            ("kalareach/gemini-cli", "account.fork", &["7f"]),
            (
                "kalareach/gemini-cli",
                "account.commands.fork",
                &["gateway-3"],
            ),
            ("kalareach/qoder-cli", "composer", &["14.03a"]),
        ];
        for (package, field, cases) in listed {
            let build = build_of(package);
            let reason = build
                .missing
                .as_ref()
                .and_then(|missing| missing.get(field))
                .unwrap_or_else(|| panic!("{package} does not list {field} as missing"))
                .clone();
            for case in cases {
                let why = missing_for(&build, case, false).unwrap_or_else(|| {
                    panic!("{package}'s part {case} reads {field}, not stopped")
                });
                assert!(
                    why.starts_with(&format!(
                        "part {case} reads fields that the entry lists as missing"
                    )) && why.contains(&format!("{field} ({reason})")),
                    "{why}"
                );
            }
        }
        let opencode = build_of("kalareach/opencode");
        assert_eq!(
            missing_for(&opencode, "6a", false),
            None,
            "reads no listed field"
        );
        assert_eq!(
            missing_for(&opencode, "5b", false),
            None,
            "named by no table"
        );
        let mut upgrade = build_of("kalareach/codex");
        upgrade
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("newer.isolated".to_owned(), "no probe was found".to_owned());
        assert!(
            missing_for(&upgrade, "6a", false)
                .is_some_and(|why| why.contains("newer.isolated (no probe was found)")),
            "an upgrade case reads newer.isolated"
        );
        assert_eq!(
            missing_for(&upgrade, "6a", true),
            None,
            "the probe-only run produces newer.isolated"
        );
        upgrade
            .missing
            .as_mut()
            .expect("a missing member")
            .insert("account.draft".to_owned(), "none was found".to_owned());
        assert_eq!(missing_for(&upgrade, "6a", true), None, "6a reads no draft");
        assert!(
            missing_for(&upgrade, "6b", false)
                .is_some_and(|why| why.contains("account.draft (none was found)")),
            "6b stops on a listed draft"
        );
        assert_eq!(
            missing_for(&upgrade, "6b", true),
            None,
            "the probe-only run of 6b is not stopped for a listed draft"
        );
    }

    /// A real start is refused for a pinned or newer build that the entry does not digest.
    #[test]
    fn a_real_start_is_refused_for_a_build_the_entry_does_not_digest() {
        let mut pinned = build_of("kalareach/opencode");
        pinned.sha256 = "00".to_owned();
        assert_eq!(
            check(&pinned).refusals,
            vec![Refusal::NotDigested("the pinned build")]
        );
        let mut newer = build_of("kalareach/opencode");
        newer.newer.as_mut().expect("a newer build").sha256 = String::new();
        assert_eq!(
            check(&newer).refusals,
            vec![Refusal::NotDigested("the newer build")]
        );
        let mut unnamed = build_of("kalareach/opencode");
        unnamed.newer.as_mut().expect("a newer build").pinned = String::new();
        assert_eq!(
            check(&unnamed).refusals,
            vec![Refusal::NoPinnedFile("the newer build")]
        );
        for login in [false, true] {
            let why =
                refuse_real_start(&unnamed, login).expect_err("a newer build with no pinned file");
            assert_eq!(
                why,
                "the entry names no pinned file for the newer build, so a real start of it is \
                 refused"
            );
        }
    }

    /// A build the entry names no pinned file for is refused, whichever build it is.
    #[test]
    fn a_build_the_entry_names_no_pinned_file_for_is_refused_whichever_build_it_is() {
        let mut pinned = build_of("kalareach/opencode");
        pinned.pinned = String::new();
        assert_eq!(
            check(&pinned).refusals,
            vec![Refusal::NoPinnedFile("the pinned build")],
            "the pinned build has no pinned file"
        );
        for login in [false, true] {
            assert_eq!(
                refuse_real_start(&pinned, login),
                Err(
                    "the entry names no pinned file for the pinned build, so a real start of it is \
                     refused"
                        .to_owned()
                )
            );
        }
    }

    /// The runtime of a script or a wheel has no digest in the entry; the report names it as placed,
    /// and a real start is not refused for it.
    #[test]
    fn a_runtime_the_entry_does_not_digest_is_reported_as_placed_and_not_refused() {
        let gemini = check(&build_of("kalareach/gemini-cli"));
        assert_eq!(gemini.placed, ["node"]);
        assert!(
            !gemini
                .refusals
                .iter()
                .any(|r| matches!(r, Refusal::NotDigested(_)))
        );
        let kimi = check(&build_of("kalareach/kimi-cli"));
        assert_eq!(kimi.placed, ["python3.12"]);
        assert_eq!(kimi.refusals, Vec::new());
    }

    /// Every gap the table of the driver's gaps names is a field that the list gives as missing for
    /// that package, so a change of the list that leaves the table behind fails here.
    #[test]
    fn every_harness_gap_names_a_field_the_list_gives_as_missing_for_that_package() {
        for (package, field, _) in HARNESS_GAPS {
            assert!(
                build_of(package)
                    .missing
                    .is_some_and(|missing| missing.contains_key(field)),
                "{package} does not list {field} as missing"
            );
        }
    }

    /// Every value the table of unreadable values names is one the list gives for that package.
    #[test]
    fn every_unreadable_value_names_a_field_the_list_gives_for_that_package() {
        for (package, _, field, _) in HARNESS_VALUES {
            assert!(
                has_members(&build_of(package), field),
                "{package} does not give {field}"
            );
        }
    }

    /// A real start is refused with every reason the check gives, and an entry with none is not.
    #[test]
    fn a_real_start_is_refused_with_every_reason_the_check_gives_and_a_complete_entry_is_not() {
        let claude = refuse_real_start(&build_of("kalareach/claude-code"), true).expect_err(
            "a start with a login of an entry with an account and no turn_line is refused",
        );
        assert!(claude.contains("turn_line"), "{claude}");
        let mut both = build_of("kalareach/opencode");
        both.isolation = None;
        both.sha256 = "00".to_owned();
        for login in [false, true] {
            assert_eq!(
                refuse_real_start(&build_of("kalareach/codex"), login),
                Ok(())
            );
            assert_eq!(
                refuse_real_start(&build_of("kalareach/opencode"), login),
                Ok(())
            );
            let why = refuse_real_start(&both, login)
                .expect_err("an entry that lacks two things is refused");
            assert!(
                why.contains("person_trees") && why.contains("the pinned build"),
                "{why}"
            );
        }
    }

    /// A start that sends no prompt counts no turn, so an entry with an account and no `turn_line`
    /// is not refused for that alone; a start with a login is, since its turns are counted.
    #[test]
    fn a_start_with_no_login_of_an_entry_with_no_turn_line_is_not_refused_for_it() {
        let claude = build_of("kalareach/claude-code");
        assert_eq!(refuse_real_start(&claude, false), Ok(()));
        let why = refuse_real_start(&claude, true).expect_err("a start with a login is refused");
        assert!(why.contains("turn_line"), "{why}");
    }

    /// A start with no login is still refused for every other reason the check gives: the missing
    /// `turn_line` is the only one it drops.
    #[test]
    fn a_start_with_no_login_is_still_refused_for_what_else_the_entry_lacks() {
        let mut claude = build_of("kalareach/claude-code");
        claude.isolation = None;
        let why = refuse_real_start(&claude, false)
            .expect_err("an entry with no isolation contract is refused with no login too");
        assert!(why.contains("person_trees"), "{why}");
        assert!(!why.contains("turn_line"), "{why}");
    }
}
