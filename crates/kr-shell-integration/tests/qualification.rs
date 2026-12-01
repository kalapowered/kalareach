//! The shell-integration qualification: every managed package against the startup customisations
//! people actually run.
//!
//! Section 7 names the set — zsh-autosuggestions, zsh-syntax-highlighting, Powerlevel10k with its
//! instant prompt, starship, oh-my-zsh, fzf's widgets, atuin and ordinary distribution
//! customisations — and says what has to hold under each of them: the person's bindings and the
//! normal profile order survive, a PowerShell profile runs exactly once, a buffer a plugin has
//! rewritten is never read as an empty prompt, and a native module this build cannot load is
//! diagnosed rather than loaded silently.
//!
//! The corpus under `tests/shells/` is that set as data, and this suite reads it the way
//! `tests/harness.rs` reads `fixtures/shell-bridge/`: one directory per shell and stack with the
//! startup files it installs, and one list per shell of the combinations that do not exist, each
//! with its reason. Nothing here is substituted: a stack the fetcher could not reach is reported
//! as one this run did not qualify.
//!
//! The checks that drive a package need this tree's built packages, and the ones that install a
//! customisation need the fetched customisations; an ordinary run has neither, so it leaves those
//! checks out. A run that built the packages and fetched the customisations runs them with
//! `--include-ignored`, as continuous integration's shell-packages job and `scripts/e2e-fence.sh`
//! do, and there a package or a customisation that is not here fails the check that needed it.

// The corpus drives built Unix shells over a Unix socket in a pseudo-terminal. The Windows leg of
// the PowerShell module — its named pipe and its configured chord — is qualified on Windows.
#![cfg(unix)]

mod shellpkg;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use kr_protocol::root::{
    DETACH_HINT, FENCE_EXCHANGE_TIMEOUT, FenceCause, LaunchCommand, RootEditorFenceParams,
    RootEditorFenceResult,
};
use kr_shell_integration::contract::events::{BridgeEvent, ConsumeReason, EofGesture};
use kr_shell_integration::contract::qualification::{BridgeAbi, DetachExclusion, ShellKind};
use kr_shell_integration::contract::requests::{
    BridgeAnswer, CancelKeyWait, LaunchDecision, LaunchMailboxRequest, LaunchRejectionReason,
    LaunchTransactionId, WorkerRequest,
};

use shellpkg::{
    CaseOutcome, CaseSetup, DriveObservation, Package, QualificationCase, Session, StackIndex,
    StackLock, cases, corpus_root, in_each_locale, raise_again, record_outcomes, repository_root,
    settle, unsupported,
};

/// Every check a case may claim. A name outside this set is a corpus that says something this
/// runner does not do, which is worse than a check that fails.
/// They run in this order whatever order a case lists them in: a probe that runs a command ends
/// the prompt the checks before it were asked at.
const KNOWN_CHECKS: &[&str] = &[
    "identity",
    "profile_order",
    "profile_once",
    "native_module",
    "plugin_active",
    "plugin_writes_buffer",
    "plugin_buffer",
    "user_bindings",
    "gesture_detaches",
    "gesture_is_native_outside_the_condition",
    "every_exclusion_accounted_for",
    "escape_then_gesture_is_native",
    "unattributable_gesture_hints",
    "gesture_follows_the_line_discipline",
    "takeover_under_the_stack",
    "launch_deadline_installs_nothing",
    "instant_prompt",
];

/// The customisations a case may name that are not pinned archives.
const UNPINNED_STACKS: &[&str] = &["none", "distribution", "native-module"];

#[test]
fn every_combination_of_a_shell_and_a_startup_customisation_is_accounted_for() {
    let lock = StackLock::read();
    let corpus = cases();
    let lists = unsupported();
    assert!(
        corpus.len() >= 20,
        "the corpus has shrunk to {} cases",
        corpus.len()
    );

    let mut identifiers = BTreeSet::new();
    for case in &corpus {
        assert!(
            identifiers.insert(case.id.clone()),
            "two cases are called {}",
            case.id
        );
        assert!(
            !case.covers.is_empty(),
            "{} names no requirement row",
            case.id
        );
        assert!(
            case.supported == case.reason.is_none(),
            "{} is supported and gives a reason, or is not and gives none",
            case.id
        );
        for check in &case.checks {
            assert!(
                KNOWN_CHECKS.contains(&check.as_str()),
                "{} claims {check}, which this suite does not run",
                case.id
            );
        }
        if case.supported {
            for required in [
                "identity",
                "profile_order",
                "user_bindings",
                "gesture_detaches",
            ] {
                assert!(
                    case.checks.iter().any(|check| check == required),
                    "{} is a supported combination and does not claim {required}",
                    case.id
                );
            }
            // A case that names the plugin-stack row has to be about a customisation: one the
            // pinned set carries, an ordinary distribution one, or a native module.
            if case.covers.iter().any(|row| row == "KR-REQ-07.87") {
                assert!(
                    !case.requires.is_empty()
                        || ["distribution", "native-module"].contains(&case.stack.as_str()),
                    "{} claims the plugin-stack row and installs no customisation",
                    case.id
                );
            }
        }
        assert!(
            case.checks.contains(&"identity".to_owned()),
            "{} does not say which package it qualified",
            case.id
        );
        if case.checks.contains(&"native_module".to_owned()) {
            assert!(
                case.native_module.is_some(),
                "{} drives a native module and describes none",
                case.id
            );
        }
        assert!(
            UNPINNED_STACKS.contains(&case.stack.as_str())
                || lock.stacks.iter().any(|pinned| pinned.id == case.stack),
            "{} names the stack {}, which is not pinned",
            case.id,
            case.stack
        );
        for required in &case.requires {
            assert!(
                lock.stacks.iter().any(|pinned| pinned.id == *required),
                "{} needs {required}, which is not pinned",
                case.id
            );
        }
        for file in &case.home {
            let path = case.directory.join("home").join(&file.file);
            assert!(
                path.is_file(),
                "{} names {}, which is not there",
                case.id,
                path.display()
            );
        }
    }

    // Section 7 names the set once. Every pinned stack is therefore either driven on a shell or
    // recorded as one that shell does not have, with the reason, and nothing is silently absent.
    for shell in ShellKind::ALL {
        assert!(
            corpus_root().join(shell.as_str()).is_dir(),
            "{} has no cases at all",
            shell.as_str()
        );
        let list = lists
            .iter()
            .find(|list| list.shell == *shell)
            .unwrap_or_else(|| {
                panic!(
                    "{} has no record of what it does not support",
                    shell.as_str()
                )
            });
        for entry in &list.unsupported {
            assert!(
                lock.stacks.iter().any(|pinned| pinned.id == entry.stack),
                "{} records {} as unsupported, and it is not pinned",
                shell.as_str(),
                entry.stack
            );
            assert!(
                entry.reason.split_whitespace().count() >= 8,
                "{} records {} as unsupported without saying why",
                shell.as_str(),
                entry.stack
            );
        }
        for pinned in &lock.stacks {
            if !pinned.shells.iter().any(|named| named == shell.as_str()) {
                assert!(
                    list.unsupported
                        .iter()
                        .any(|entry| entry.stack == pinned.id),
                    "{} is not pinned for {} and no reason is recorded",
                    pinned.id,
                    shell.as_str()
                );
                continue;
            }
            // A case recorded as unsupported is not coverage: it would let a stack be taken out
            // of the qualification by marking it unsupported and still satisfy the rule that says
            // the stack is covered.
            let driven = corpus.iter().any(|case| {
                case.shell == *shell && case.supported && case.requires.contains(&pinned.id)
            });
            let excused = list
                .unsupported
                .iter()
                .any(|entry| entry.stack == pinned.id);
            assert!(
                driven || excused,
                "{} is pinned for {} and neither driven nor recorded as unsupported",
                pinned.id,
                shell.as_str()
            );
            assert!(
                !(driven && excused),
                "{} is both driven and recorded as unsupported on {}",
                pinned.id,
                shell.as_str()
            );
        }
    }

    // The specification names these by name, so the corpus has to carry all of them.
    for named in [
        "zsh-autosuggestions",
        "zsh-syntax-highlighting",
        "powerlevel10k",
        "starship",
        "oh-my-zsh",
        "fzf",
        "atuin",
    ] {
        assert!(
            corpus
                .iter()
                .any(|case| case.supported && case.requires.iter().any(|id| id == named)),
            "no case drives {named}"
        );
    }
    assert!(
        corpus
            .iter()
            .any(|case| case.supported && case.stack == "distribution"),
        "no case drives an ordinary distribution startup customisation"
    );
    // A case that says a customisation is loaded has to ask the shell, or it proves only that a
    // startup file ran.
    for case in &corpus {
        assert_eq!(
            case.supported && !case.requires.is_empty(),
            case.plugin.is_some(),
            "{} installs a customisation and asks the shell nothing about it, or the other way \
             round",
            case.id
        );
        if let Some(plugin) = case.plugin.as_ref() {
            assert_eq!(
                plugin.operation.is_some(),
                plugin.operation_marker.is_some(),
                "{} gives the customisation something to do and does not say what it should \
                 print, or the other way round",
                case.id
            );
        }
        assert_eq!(
            case.checks.contains(&"plugin_active".to_owned()),
            case.plugin.is_some(),
            "{} claims a customisation is active and asks the shell nothing, or the other way \
             round",
            case.id
        );
        // The whole invoking sequence being the gesture is a rule of the two patched readers
        // that have an escape prefix and a setting of the person's own for the native answer.
        assert_eq!(
            case.checks
                .contains(&"escape_then_gesture_is_native".to_owned()),
            case.supported && shellpkg::dialect(case.shell).ignore_eof_on.is_some(),
            "{} claims the escape rule for a reader that has no such prefix or no setting to \
             make the native answer observable, or the other way round",
            case.id
        );
        for skipped in &case.skip_exclusions {
            assert!(
                DetachExclusion::ALL
                    .iter()
                    .any(|exclusion| exclusion.as_str() == skipped),
                "{} skips {skipped}, which is not one of the excluded states",
                case.id
            );
        }
        assert!(
            !case.checks.contains(&"takeover_under_the_stack".to_owned())
                || shellpkg::pending_wait(case.shell).is_some(),
            "{} claims a takeover for a reader this session cannot leave inside a key wait",
            case.id
        );
        if case.checks.contains(&"instant_prompt".to_owned()) {
            assert!(
                case.warm_order.is_some(),
                "{} drives a second start and does not say what it should record",
                case.id
            );
        }
    }
}

#[test]
#[ignore = "needs the fetched customisations; it runs with --include-ignored where they have been fetched, as continuous integration's shell-packages job and scripts/e2e-fence.sh do"]
fn the_stacks_installed_here_are_the_ones_the_corpus_pins() {
    let lock = StackLock::read();
    let index = installed_stacks();
    let committed = std::fs::read(repository_root().join("fixtures/shells/stacks.lock"))
        .expect("the pinned set is committed");
    let digest = {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(&committed);
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    assert_eq!(
        index.lock_sha256, digest,
        "the installed stacks were fetched from another pinned set; run \
         scripts/fetch-shell-stacks.sh"
    );
    assert_eq!(
        index.platform,
        host_platform(),
        "the installed stacks were fetched for another platform"
    );
    for stack in &index.stacks {
        let pinned = lock
            .stacks
            .iter()
            .find(|pinned| pinned.id == stack.id)
            .unwrap_or_else(|| panic!("{} is installed and is not pinned", stack.id));
        assert_eq!(
            stack.version, pinned.version,
            "{} is installed at another version than the one pinned",
            stack.id
        );
        if stack.installed() {
            let digest = stack.sha256.as_deref().unwrap_or_default();
            assert!(
                pinned.sources.iter().any(|source| source.sha256 == digest
                    && (source.platform == "any" || source.platform == index.platform)),
                "{} was installed from an archive this set does not pin for {}",
                stack.id,
                index.platform
            );
            let root = std::path::PathBuf::from(
                stack
                    .root
                    .as_deref()
                    .expect("an installed stack has a root"),
            );
            if let Some(entry) = pinned.entry.as_deref() {
                assert!(
                    root.join(entry).is_file(),
                    "{} is recorded as installed and {entry} is not in its tree",
                    stack.id
                );
            }
            if let Some(program) = pinned.program.as_deref() {
                assert!(
                    root.join(program).is_file(),
                    "{} is recorded as installed and holds no {program}",
                    stack.id
                );
            }
            // The archive's digest says which bytes were unpacked here. This says that what was
            // unpacked is still what is there: the fetcher takes it over every path in the tree
            // when it unpacks, and checks it against the tree on every run afterwards, so a run
            // that unpacked nothing has still read what it is about to qualify against.
            let recorded = stack.tree_sha256.as_deref().unwrap_or_else(|| {
                panic!(
                    "{} is recorded as installed with no digest of its tree; run \
                     scripts/fetch-shell-stacks.sh",
                    stack.id
                )
            });
            let taken = std::fs::read_to_string(format!("{}.tree", root.display())).unwrap_or_else(
                |error| {
                    panic!(
                        "{} kept no digest of the tree it unpacked: {error}",
                        stack.id
                    )
                },
            );
            assert_eq!(
                recorded,
                taken.trim(),
                "{} is recorded under a digest that is not the one beside its tree",
                stack.id
            );
        }
    }
}

/// How many cases are driven at once.
///
/// Every case drives shells of its own, in a home, a runtime directory and a terminal of its own,
/// so cases do not meet one another, and most of a case is spent waiting for what a shell draws.
/// `KR_QUALIFICATION_JOBS` sets how many run together, and `1` runs them in the corpus's order. By
/// default it is half the cores, at least one and at most eight: more shells starting at once than
/// a machine has cores for would make the prompts they draw late, which is the machine's
/// measurement and not the package's.
///
/// # Panics
///
/// Panics when `KR_QUALIFICATION_JOBS` is set to anything but a whole number above nought, so a run
/// that asked for one case at a time does not go on at the default.
fn jobs() -> usize {
    match std::env::var_os("KR_QUALIFICATION_JOBS") {
        Some(asked) => match asked.to_str().map(str::parse::<usize>) {
            Some(Ok(jobs)) if jobs > 0 => jobs,
            _ => panic!(
                "KR_QUALIFICATION_JOBS is {asked:?}, which is not a whole number above nought"
            ),
        },
        None => std::thread::available_parallelism()
            .map_or(1, |cores| cores.get() / 2)
            .clamp(1, 8),
    }
}

/// Drives a case under a byte locale and under a UTF-8 locale, each named in the log, and says what
/// the reader reported from it.
///
/// The editor draws differently in the two (Readline moves over unchanged characters with a
/// control sequence in a multibyte locale), and a customisation's own bindings draw through the
/// editor, so a check that waits for what a binding drew is made in both. What the reader reports
/// is the package's own and does not depend on how the editor draws, so a case that narrows it
/// differently under the second locale is a difference this run reports.
///
/// # Panics
///
/// Panics when the case does not hold under one of them (a line of the log names the locale), or
/// when the two runs report different exclusions.
fn run_case_in_each_locale(case: &QualificationCase, package: &Package) -> Vec<DetachExclusion> {
    let mut narrowed: Option<Vec<DetachExclusion>> = None;
    in_each_locale(case.shell, &case.id, || {
        let reported = run_case(case, package);
        match &narrowed {
            None => narrowed = Some(reported),
            Some(first) => assert_eq!(
                first, &reported,
                "the reader reported other exclusions than under the byte locale"
            ),
        }
    });
    narrowed.expect("the byte locale is a run of every case")
}

/// A log that takes `room` bytes and then fails, as a pipe does once its reader has gone.
struct LogThatEnds {
    room: usize,
    kept: Vec<u8>,
}

impl std::io::Write for LogThatEnds {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.room == 0 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let taken = bytes.len().min(self.room);
        self.room -= taken;
        self.kept.extend_from_slice(&bytes[..taken]);
        Ok(taken)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The panic of a failed run comes out of the helper as its body raised it, whether the log that
/// names the run takes the whole line, part of it or none: a second panic for the log's own failure
/// would replace what the body said failed.
#[test]
fn a_failed_runs_panic_is_raised_again_as_it_was_when_the_log_cannot_take_the_line() {
    struct Own(&'static str);
    let line = "a case (Bash) failed under the byte locale C: a panic that carries no message\n";
    for room in [0, 9, 4096] {
        let mut log = LogThatEnds {
            room,
            kept: Vec::new(),
        };
        let raised = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            raise_again(
                &mut log,
                ShellKind::Bash,
                "a case",
                "byte",
                "C",
                Box::new(Own("its own words")),
            );
        }));
        let payload = raised.expect_err("a failed run raises its panic again");
        let own = payload.downcast::<Own>().expect(
            "the panic that comes out is the body's own: the log's failure raised no other",
        );
        assert_eq!(own.0, "its own words");
        assert_eq!(
            log.kept,
            line.as_bytes()[..room.min(line.len())],
            "the log keeps what it had room for of the line that names the run, with room for {room}"
        );
    }
}

/// What one case of the corpus came to.
struct Qualified {
    outcome: CaseOutcome,
    /// What failed, for the run's report, where the case did not hold.
    failure: Option<String>,
    /// Whether the case was driven at all.
    ran: bool,
}

/// Drives one case against the package it names and the customisations it requires, and says what
/// came of it. A supported case this run cannot drive, for want of its package or of a
/// customisation it requires, is a case it did not qualify, so it is a failure.
fn qualify(case: &QualificationCase, index: &StackIndex) -> Qualified {
    if !case.supported {
        return Qualified {
            outcome: CaseOutcome::skipped(
                case,
                &format!(
                    "not supported: {}",
                    case.reason.as_deref().unwrap_or("no reason recorded")
                ),
            ),
            failure: None,
            ran: false,
        };
    }
    let package = match Package::find(case.shell) {
        Ok(package) => package,
        Err(reason) => {
            let reason = format!("no package: {reason}");
            return Qualified {
                failure: Some(format!("{}: {reason}", case.id)),
                outcome: CaseOutcome::skipped(case, &reason),
                ran: false,
            };
        }
    };
    let mut missing = Vec::new();
    let mut versions = BTreeMap::new();
    for required in &case.requires {
        match index.get(required) {
            Some(stack) if stack.installed() => {
                versions.insert(required.clone(), stack.version.clone());
            }
            Some(stack) => missing.push(format!(
                "{required} is {} ({})",
                stack.status,
                stack.reason.as_deref().unwrap_or("no reason recorded")
            )),
            None => missing.push(format!("{required} is not in the index")),
        }
    }
    if !missing.is_empty() {
        let reason = missing.join("; ");
        return Qualified {
            failure: Some(format!("{}: {reason}", case.id)),
            outcome: CaseOutcome::skipped(case, &reason),
            ran: false,
        };
    }

    let mut outcome = CaseOutcome::skipped(case, "not run");
    outcome.package_identity = Some(package.identity.clone());
    outcome.stack_versions = versions;
    outcome.checks = case.checks.clone();
    let mut failure = None;
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_case_in_each_locale(case, &package)
    })) {
        Ok(narrowed) => outcome.verdict = qualified(&narrowed),
        Err(reason) => {
            let message = reason
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| reason.downcast_ref::<&str>().map(|text| (*text).to_owned()))
                .unwrap_or_else(|| "the case panicked".to_owned());
            outcome.verdict = format!("failed: {message}");
            failure = Some(format!("{}: {message}", case.id));
        }
    }
    Qualified {
        outcome,
        failure,
        ran: true,
    }
}

#[test]
#[ignore = "needs this tree's built shell packages and the fetched customisations; it runs with --include-ignored where both are there, as continuous integration's shell-packages job and scripts/e2e-fence.sh do"]
fn every_case_holds_against_the_package_it_names() {
    let corpus = cases();
    let index = installed_stacks();

    // One case alone, for a run that is looking at one of them. A name that is not a case of the
    // corpus would select nothing, and a run that selected nothing has qualified nothing.
    let only = std::env::var("KR_QUALIFICATION_CASE").ok();
    if let Some(wanted) = only.as_deref() {
        assert!(
            corpus.iter().any(|case| case.id == wanted),
            "KR_QUALIFICATION_CASE names {wanted:?}, which is not a case of the corpus"
        );
    }
    let chosen: Vec<&QualificationCase> = corpus
        .iter()
        .filter(|case| only.as_deref().is_none_or(|wanted| wanted == case.id))
        .collect();

    // The cases are driven by a few workers taking the next one in turn, and each answer is kept
    // under its case's place in the corpus, so the record and the failures read in the corpus's
    // order whichever case finished first.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let answers = std::sync::Mutex::new(Vec::with_capacity(chosen.len()));
    std::thread::scope(|scope| {
        for _ in 0..jobs().min(chosen.len()) {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some(case) = chosen.get(at) else {
                        return;
                    };
                    let answer = qualify(case, &index);
                    answers
                        .lock()
                        .expect("the answers are kept")
                        .push((at, answer));
                }
            });
        }
    });
    let mut answers = answers.into_inner().expect("the answers are kept");
    answers.sort_by_key(|(at, _)| *at);

    let mut outcomes = Vec::new();
    let mut failures = Vec::new();
    let mut ran = 0;
    for (_, answer) in answers {
        ran += usize::from(answer.ran);
        failures.extend(answer.failure);
        outcomes.push(answer.outcome);
    }
    record_outcomes("qualification-cases.tsv", &outcomes);
    // Every case that did not hold is named, with what it said, after every other case has had its
    // turn.
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    // A run that drove no case qualified nothing, whatever it selected: a selected case that is
    // not supported is one this run cannot qualify either.
    assert!(
        ran > 0,
        "no case of the corpus ran, so nothing was qualified"
    );
}

/// The platform triple the fetcher records, for the host this run is on.
fn host_platform() -> String {
    let architecture = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "unknown"
    };
    let system = if cfg!(target_os = "macos") {
        "apple-darwin"
    } else if cfg!(target_os = "linux") {
        "unknown-linux-gnu"
    } else {
        "unknown"
    };
    format!("{architecture}-{system}")
}

/// Reads the index the fetcher wrote, for a check that needs the fetched customisations.
///
/// Such a check is left out of an ordinary run and runs with `--include-ignored` where the
/// customisations have been fetched, so an index that is not here fails it and says why.
fn installed_stacks() -> StackIndex {
    StackIndex::read().unwrap_or_else(|reason| {
        panic!("this check needs the fetched customisations, and none are here: {reason}")
    })
}

/// What a case that held says it qualified.
///
/// A drive that could not read the state it names proves the key it offered and what the shell did
/// with it, and nothing about the state. The case's own line says which states those were, so the
/// word the summary prints is never more than the drives observed.
fn qualified(narrowed: &[DetachExclusion]) -> String {
    if narrowed.is_empty() {
        "qualified".to_owned()
    } else {
        format!(
            "qualified, narrowed to what the reader reported: {}",
            narrowed
                .iter()
                .map(|exclusion| exclusion.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Drives one case through the checks it claims, a fresh shell for each group of them, and
/// returns the excluded states it could not read and so narrowed its claim about.
///
/// A group is a set of checks that can share one reader without one of them deciding what the
/// next one sees. Driving an excluded state leaves the editor somewhere — inside a listing, a
/// search, a pending sequence — and a check that started from there would be measuring the drive
/// before it rather than the package. A shell costs a second to start; a check that measured the
/// wrong thing costs a qualification that says nothing.
fn run_case(case: &QualificationCase, package: &Package) -> Vec<DetachExclusion> {
    let index = StackIndex::read().expect("the index was read before this case was chosen");
    let setup = CaseSetup::prepare(case, package, &index);
    let claimed = |name: &str| case.checks.iter().any(|check| check == name);
    let mut narrowed = Vec::new();

    the_startup_and_the_customisation(case, package, &setup);

    if claimed("gesture_detaches") || claimed("unattributable_gesture_hints") {
        let mut session = fresh(case, package, &setup);
        if claimed("gesture_detaches") {
            the_gesture_detaches_at_an_eligible_prompt(case, &mut session);
        }
        if claimed("unattributable_gesture_hints") {
            an_unattributable_gesture_is_consumed_with_one_hint(case, &mut session);
        }
    }

    if claimed("gesture_is_native_outside_the_condition") {
        narrowed = outside_the_condition_the_editor_keeps_the_key(
            case,
            package,
            &setup,
            claimed("every_exclusion_accounted_for"),
        );
    }

    if claimed("escape_then_gesture_is_native") {
        let mut session = fresh(case, package, &setup);
        the_whole_invoking_sequence_is_the_gesture(case, &mut session);
    }

    if claimed("gesture_follows_the_line_discipline") {
        let mut session = fresh(case, package, &setup);
        the_gesture_follows_the_terminals_own_character(case, &mut session);
    }

    if claimed("takeover_under_the_stack") {
        let mut session = fresh(case, package, &setup);
        a_takeover_ends_a_wait_the_customisation_left_the_reader_in(case, &mut session);
    }

    if claimed("launch_deadline_installs_nothing") {
        let mut session = fresh(case, package, &setup);
        a_launch_past_its_reader_budget_installs_nothing(case, &mut session);
    }

    if claimed("instant_prompt") {
        a_second_start_draws_from_the_cache_the_first_wrote(case, package, &setup);
    }
    narrowed
}

/// A shell of this case's own, at its first prompt and reading.
fn fresh(case: &QualificationCase, package: &Package, setup: &CaseSetup) -> Session {
    setup.forget_order();
    let mut session = Session::start_for(package, case, setup);
    session.first_prompt_within(STARTUP);
    settle(&mut session, Duration::from_millis(300), REPLY);
    session.ensure_reading();
    session
}

/// What the startup files did, and what the customisation does to the line the reader holds.
fn the_startup_and_the_customisation(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
) {
    let claimed = |name: &str| case.checks.iter().any(|check| check == name);
    let mut session = Session::start_for(package, case, setup);
    let mut enter = session.first_prompt_within(STARTUP);
    // Several of these prompts are drawn by a program that runs at every prompt, so the reader is
    // given until its drawing stops before anything is typed at it.
    settle(&mut session, Duration::from_millis(300), REPLY);
    session.ensure_reading();

    if claimed("identity") {
        the_package_is_the_one_the_record_names(case, &session, package);
    }

    if claimed("profile_order") {
        let recorded = setup.recorded_order();
        assert_eq!(
            recorded,
            case.order,
            "{} ran its startup in another order; the terminal showed:\n{}",
            case.id,
            session.terminal_output()
        );
    }

    if claimed("profile_once") {
        let recorded = setup.recorded_order();
        for marker in &case.order {
            assert_eq!(
                recorded.iter().filter(|line| *line == marker).count(),
                1,
                "{} ran the profile that records {marker} more than once",
                case.id
            );
        }
    }

    if claimed("native_module") {
        the_module_this_build_cannot_load_is_diagnosed(case, &mut session, setup, &enter);
    }

    if claimed("plugin_active") {
        let probe = case
            .plugin
            .as_ref()
            .expect("the corpus check refused a case without one");
        if let Err(reason) = session.plugin_is_active(probe) {
            panic!(
                "{}: the customisation this case is about did not answer: {reason}; the terminal \
                 showed:\n{}",
                case.id,
                session.terminal_output()
            );
        }
        enter = session.next_prompt();
        settle(&mut session, Duration::from_millis(300), REPLY);
        session.ensure_reading();
    }

    if claimed("plugin_writes_buffer") {
        enter = plugin_writes_the_buffer(case, &mut session);
    }

    if claimed("plugin_buffer") {
        // A customisation that rewrites the line on every keystroke is exactly what section 7
        // says a prompt hook cannot tell from an empty prompt. The reader's own answer is what
        // the fence carries, so it is asked with the line held and again once it is cleared,
        // under the same customisation.
        session.ensure_reading();
        session.type_bytes(b"k");
        settle(&mut session, Duration::from_millis(200), REPLY);
        let held = session.fence_exchange(&enter, shellpkg::fence_id(1));
        assert!(
            !held.editor.buffer_empty,
            "{}: a line the customisation had drawn over was reported as an empty prompt",
            case.id
        );
        session.clear_line();
        settle(&mut session, Duration::from_millis(200), REPLY);
        let cleared = session.fence_exchange(&enter, shellpkg::fence_id(2));
        assert!(
            cleared.editor.buffer_empty,
            "{}: a cleared line was still reported as holding something",
            case.id
        );
    }

    if claimed("user_bindings") {
        session.ensure_reading();
        if let Err(reason) = session.user_binding_ran() {
            panic!(
                "{}: {reason}, so the person's own binding {} is not qualified here; the \
                 terminal showed:\n{}",
                case.id,
                case.binding,
                session.terminal_output()
            );
        }
        session.clear_line();
    }

    assert!(
        session.alive(),
        "{}: the shell did not survive its own startup",
        case.id
    );
}

/// The declaration against the identity record the build wrote beside the binary.
fn the_package_is_the_one_the_record_names(
    case: &QualificationCase,
    session: &Session,
    package: &Package,
) {
    assert_eq!(
        session.hello.shell.kind, case.shell,
        "{} declared another shell",
        case.id
    );
    assert_eq!(
        session.hello.abi,
        BridgeAbi::qualified(case.shell),
        "{} declared a mechanism this shell is not qualified for",
        case.id
    );
    // The handshake this harness answers takes the hello's own editor ABI as supported, so the
    // record beside the binary is what makes this an identity rather than a declaration about
    // itself.
    let record = &package.record["shell"];
    for (field, declared) in [
        ("executable", session.hello.shell.executable.clone()),
        ("editor_abi", session.hello.shell.editor_abi.clone()),
        (
            "integration_version",
            session.hello.shell.integration_version.clone(),
        ),
        (
            "upstream_version",
            session.hello.shell.upstream_version.clone(),
        ),
    ] {
        let recorded = record[field]
            .as_str()
            .unwrap_or_else(|| panic!("{} has no {field} in its identity record", case.id));
        assert_eq!(
            declared, recorded,
            "{} declared a {field} the installed package does not record",
            case.id
        );
    }
    // Every field of every patch and every module, not the names alone: a patch whose revision
    // moved, or a module whose search path did, is another package.
    let declared: Vec<(String, String, String)> = session
        .hello
        .shell
        .patches
        .iter()
        .map(|patch| {
            (
                patch.name.clone(),
                patch.revision.clone(),
                patch.upstream_revision.clone(),
            )
        })
        .collect();
    let recorded: Vec<(String, String, String)> = record["patches"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|patch| {
                    (
                        patch["name"].as_str().unwrap_or_default().to_owned(),
                        patch["revision"].as_str().unwrap_or_default().to_owned(),
                        patch["upstream_revision"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        declared, recorded,
        "{} declared patches the installed package does not record",
        case.id
    );
    let modules: Vec<(String, String, String)> = session
        .hello
        .shell
        .modules
        .iter()
        .map(|module| {
            (
                module.name.clone(),
                module.search_path.clone(),
                module.editor_abi.clone(),
            )
        })
        .collect();
    let recorded: Vec<(String, String, String)> = record["modules"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|module| {
                    (
                        module["name"].as_str().unwrap_or_default().to_owned(),
                        module["search_path"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        module["editor_abi"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        modules.len(),
        recorded.len(),
        "{} declared a module tree of another size than the installed package records",
        case.id
    );
    for (declared, recorded) in modules.iter().zip(recorded.iter()) {
        assert_eq!(
            (&declared.0, &declared.2),
            (&recorded.0, &recorded.2),
            "{} declared a module the installed package does not record",
            case.id
        );
        // One package records where the shell searches and the module declares where it is, and
        // the two are the same tree read from different ends. A module that moved out of the
        // recorded tree fails here; which end of it a package names does not.
        let declared_path = std::path::Path::new(&declared.1);
        let recorded_path = std::path::Path::new(&recorded.1);
        assert!(
            !declared.1.is_empty()
                && (declared_path.starts_with(recorded_path)
                    || recorded_path.starts_with(declared_path)),
            "{}: {} is declared at {} and recorded under {}",
            case.id,
            declared.0,
            declared.1,
            recorded.1
        );
    }
}

/// A module this build cannot load, diagnosed rather than loaded silently.
fn the_module_this_build_cannot_load_is_diagnosed(
    case: &QualificationCase,
    session: &mut Session,
    setup: &CaseSetup,
    enter: &kr_protocol::root::RootEditorEnterParams,
) {
    let module = case
        .native_module
        .as_ref()
        .expect("the corpus check refused a case without one");
    let recorded = setup.recorded_order();
    assert!(
        recorded.contains(&module.marker),
        "{}: {} was not diagnosed; the startup recorded {recorded:?}",
        case.id,
        module.name
    );
    assert!(
        !recorded.iter().any(|line| line == "kr-module-loaded"),
        "{}: {} was loaded",
        case.id,
        module.name
    );
    assert!(
        recorded.iter().any(|line| line == "kr-module-absent"),
        "{}: {} is in the shell's own list of loaded modules",
        case.id,
        module.name
    );
    let diagnosis = std::fs::read_to_string(setup.home.join("module-error")).unwrap_or_default();
    assert!(
        diagnosis.contains(&module.name),
        "{}: what was said about {} does not name it: {diagnosis:?}",
        case.id,
        module.name
    );
    // The integration is what it was before: the reader is there and answers.
    let acknowledgement = session.fence_exchange(enter, shellpkg::fence_id(3));
    assert_eq!(acknowledgement.prompt_generation, enter.prompt_generation);
}

/// A character at the end of a longer sequence is part of that sequence, so the editor keeps it.
fn the_whole_invoking_sequence_is_the_gesture(case: &QualificationCase, session: &mut Session) {
    // The person's own end-of-file setting is what makes the editor's own answer observable
    // without ending the session, and it is left exactly as they set it.
    let speech = shellpkg::dialect(case.shell);
    let ready = speech
        .ignore_eof_on
        .expect("the corpus check refused this claim for a shell with no such setting");
    assert!(
        session.run(ready, "kr-ready"),
        "{}: the shell did not answer before the sequence was driven",
        case.id
    );
    let _ = session.fenced_after_a_command(16);
    settle(session, Duration::from_millis(200), REPLY);
    session.ensure_reading();
    session.type_bytes(shellpkg::ESCAPE);
    std::thread::sleep(Duration::from_millis(120));
    session.type_bytes(shellpkg::CTRL_D);
    assert!(
        !session.saw_event(Duration::from_millis(600), |event| matches!(
            event,
            BridgeEvent::EofDetach(_) | BridgeEvent::PreEofConsumed(_)
        )),
        "{}: a gesture at the end of a longer sequence was taken as a detach",
        case.id
    );
    assert!(
        session.alive(),
        "{}: a gesture at the end of a longer sequence ended the shell",
        case.id
    );
}

/// An eligible gesture at a fenced empty primary prompt is an attributable detach.
///
/// The customisation the case installs is live while this runs, which is the point: a plugin that
/// wrapped the reader's widgets, redrew the line or bound the key itself would take the gesture
/// somewhere else, and the decision section 7 asks for is made before any of that.
fn the_gesture_detaches_at_an_eligible_prompt(
    case: &QualificationCase,
    session: &mut Session,
) -> kr_protocol::root::RootEditorEnterParams {
    let (enter, fence) = session.fenced_after_a_command(11);
    settle(session, Duration::from_millis(200), REPLY);
    // The command this fence follows ended a prompt, and the gesture belongs to the reader at the
    // one after it: it is offered once that reader has said it is inside its read.
    session.ensure_reading();
    session.type_bytes(shellpkg::CTRL_D);

    let (id, event) = session.expect_event("eof_detach", |event| {
        matches!(event, BridgeEvent::EofDetach(_))
    });
    let BridgeEvent::EofDetach(detach) = event else {
        unreachable!()
    };
    assert_eq!(detach.fence_id, fence.fence_id, "{}", case.id);
    assert_eq!(
        detach.prompt_generation, enter.prompt_generation,
        "{}",
        case.id
    );
    assert_eq!(detach.input_epoch, fence.input_epoch, "{}", case.id);
    session.answer_event(id, shellpkg::detached(shellpkg::attachment_id(1)));
    assert!(
        !session.saw_event(Duration::from_millis(400), |event| matches!(
            event,
            BridgeEvent::PreEofConsumed(_)
        )),
        "{}: an attributable gesture was consumed rather than submitted",
        case.id
    );
    assert!(
        session.alive(),
        "{}: the gesture ended the shell instead of detaching an attachment",
        case.id
    );

    // After a detach the bridge drops its fence, so a repeated gesture cannot take on the next
    // attachment's identity. The reader that reported the detach reported it from inside its own
    // read, and nothing since has taken it out of one, so this key needs no probe of its own.
    session.type_bytes(shellpkg::CTRL_D);
    let (_, repeated) = session.expect_event("pre_eof_consumed", |event| {
        matches!(event, BridgeEvent::PreEofConsumed(_))
    });
    let BridgeEvent::PreEofConsumed(repeated) = repeated else {
        unreachable!()
    };
    assert_eq!(repeated.reason, ConsumeReason::FenceMissing, "{}", case.id);
    assert!(session.alive(), "{}", case.id);
    enter
}

/// Every state section 7 excludes, driven where this reader has it and recorded where it does not,
/// returning the states whose drives narrowed their claim.
///
/// Every drive gets a shell of its own. A drive that ran where another had already been would be
/// measuring what that one left behind: a keymap one drive changed is the keymap the next starts
/// in, a macro binding stays bound, and a gesture offered inside a search leaves the editor in a
/// listing. A shell costs a second to start, and a drive that starts its own says what it proves
/// without a recovery gesture standing between the claim and the evidence.
fn outside_the_condition_the_editor_keeps_the_key(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
    exhaustive: bool,
) -> Vec<DetachExclusion> {
    let mut seen: Vec<DriveObservation> = Vec::new();
    let mut skipped = Vec::new();
    for drive in shellpkg::exclusion_drives(case.shell) {
        if case
            .skip_exclusions
            .iter()
            .any(|named| named == drive.exclusion.as_str())
        {
            // The customisation this case installs takes the key this state is reached through,
            // so what the key reaches is its own reader rather than the managed one.
            skipped.push(drive.exclusion);
            continue;
        }
        seen.push(one_excluded_state_keeps_the_key(
            case, package, setup, &drive,
        ));
    }

    if exhaustive {
        seen.extend(the_states_that_need_a_command_first(case, package, setup));
    }
    let driven: Vec<DetachExclusion> = seen
        .iter()
        .filter(|drive| drive.proved)
        .map(|drive| drive.exclusion)
        .collect();
    // A drive whose reader reported no such state of its own proves the keys it typed and nothing
    // more. The exclusion is accounted for by that observation rather than counted as driven.
    let narrowed: Vec<&DriveObservation> = seen.iter().filter(|drive| !drive.proved).collect();

    // What is not driven here is recorded with its reason rather than left out, so nothing is
    // quietly absent from the qualification.
    let mut accounted: Vec<String> = shellpkg::exclusions_accounted_for(case.shell)
        .into_iter()
        .map(|(exclusion, reason)| format!("{}: {reason}", exclusion.as_str()))
        .collect();
    for exclusion in DetachExclusion::ALL {
        if let Some(reason) = shellpkg::not_driven_by_the_qualification(case.shell, *exclusion) {
            accounted.push(format!("{}: {reason}", exclusion.as_str()));
        }
    }
    if exhaustive {
        for exclusion in DetachExclusion::ALL
            .iter()
            .copied()
            .chain(std::iter::once(DetachExclusion::NotManagedRootEditor))
        {
            assert!(
                driven.contains(&exclusion)
                    || narrowed.iter().any(|drive| drive.exclusion == exclusion)
                    || skipped.contains(&exclusion)
                    || shellpkg::not_constructible_here(case.shell, exclusion).is_some()
                    || shellpkg::not_driven_by_the_qualification(case.shell, exclusion).is_some(),
                "{}: {} is neither driven here nor recorded as one this reader cannot be put \
                 into",
                case.id,
                exclusion.as_str()
            );
        }
    }
    // Every line of this record is something a drive read off the reader or watched the shell do.
    // Nothing is added beside them. The states whose drives narrowed go back to the case as well,
    // whose own line in the summary names them.
    shellpkg::record(
        &format!("exclusions-{}.txt", case.id),
        &format!(
            "skipped, the customisation takes the key: {}\ndriven and observed:\n{}\nnarrowed \
             to what the reader reported:\n{}\naccounted for: {}\n",
            skipped
                .iter()
                .map(|exclusion| exclusion.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            seen.iter()
                .filter(|drive| drive.proved)
                .map(|drive| format!("  {}", drive.line()))
                .collect::<Vec<_>>()
                .join("\n"),
            narrowed
                .iter()
                .map(|drive| format!("  {}", drive.line()))
                .collect::<Vec<_>>()
                .join("\n"),
            accounted.join("; ")
        ),
    );
    narrowed.iter().map(|drive| drive.exclusion).collect()
}

/// One excluded state, in a shell of its own, from the state the reader reports to the answer the
/// editor gives the key.
///
/// Three things have to hold before this counts the exclusion as driven, and each is something
/// observed rather than arranged. The reader says it is inside its read, so the keys below reach
/// the editor rather than the terminal's own line discipline. The reader then says, in answer to
/// a fence exchange, that it is in the state this drive names — a reader waiting inside one of
/// these operations reaches no key boundary of its own, so it is asked rather than waited for.
/// And afterwards the editor's answer to the key is a positive one, which
/// [`the_editor_kept_the_key`] describes.
///
/// A reader that will not say it is in the named state leaves this drive with what it did see. The
/// observation is recorded either way and the exclusion is accounted for; it is only counted as
/// driven where the reader said so.
fn one_excluded_state_keeps_the_key(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
    drive: &shellpkg::ExclusionDrive,
) -> DriveObservation {
    let speech = shellpkg::dialect(case.shell);
    let mut session = fresh(case, package, setup);
    // Outside the condition the key is the editor's own, and at an empty prompt the editor's own
    // answer can be to end the shell. Where the shell has a setting of its own for that, the
    // person's setting is what makes the answer observable without ending this session.
    assert!(
        match speech.ignore_eof_on {
            Some(ready) => session.run(ready, "kr-ready"),
            None => session.answered("kr-ready"),
        },
        "{}: the shell did not answer before {} was driven",
        case.id,
        drive.exclusion.as_str()
    );
    if let Some((command, marker)) = drive.prepare {
        assert!(
            session.run(command, marker),
            "{}: {} could not be prepared",
            case.id,
            drive.exclusion.as_str()
        );
    }
    let (entered, _fence) = session.fenced_after_a_command(12);
    settle(&mut session, Duration::from_millis(200), REPLY);
    session.ensure_reading();
    let offered_to = session.reading_reader();
    session.forget_events();

    for bytes in drive.setup {
        session.type_bytes(bytes);
        std::thread::sleep(Duration::from_millis(80));
    }
    // What the reader says about itself, where it says anything. A startup customisation can put a
    // widget of its own on the key this drive types, and a widget that holds the terminal answers
    // no exchange while it does. That is an observation in its own right: the drive records it,
    // claims the key and what the shell did with it, and claims nothing about a state it never
    // read. The gesture still has to be kept, and the shell and the bridge still have to be
    // working afterwards, so the narrowing cannot turn a broken package into a pass.
    let read = session.reader_state_now(&entered, shellpkg::fence_id(30));
    if let Ok(held) = &read {
        assert!(
            offered_to.same_reader(held),
            "{}: the reader changed while {} was being set up, so the state it reported is not \
             the reader the key is about",
            case.id,
            drive.exclusion.as_str()
        );
    }
    let observed = read
        .as_ref()
        .ok()
        .and_then(|held| held.shows(drive.exclusion))
        .unwrap_or(false);
    let before = match &read {
        Ok(held) => format!(
            "{}, reporting {}",
            held.describe(),
            if observed {
                held.doing()
            } else {
                format!("{}, which is not the state this drive names", held.doing())
            }
        ),
        Err(why) => format!(
            "unobserved: {why}, with the {} customisation this case installs running in this \
             shell, so this drive claims the key it offered and what the shell did with it, and \
             nothing about the reader's state",
            case.stack
        ),
    };
    let after = the_editor_kept_the_key(
        case,
        &mut session,
        &offered_to,
        drive.exclusion.as_str(),
        drive.teardown,
        "kr-exclusion-served",
    );
    DriveObservation {
        exclusion: drive.exclusion,
        before,
        after,
        proved: observed,
    }
}

/// The excluded states that need a command run first: a continuation reader, the shell's own
/// `read` through the editor, a vi motion waiting for its target, and a macro being replayed.
///
/// Each is a state the reader is in rather than a key it is holding, so each needs the shell told
/// something first. Each also gets a shell of its own. A drive that ran in a shell another drive
/// had already used would be measuring what that one left behind: a gesture offered in a
/// continuation reader leaves one of these shells part way through a command it could not parse, a
/// macro binding stays bound, and a keymap the drive changed is the keymap the next one starts in.
/// A shell costs a second to start, and a drive that starts its own says what it proves.
fn the_states_that_need_a_command_first(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
) -> Vec<DriveObservation> {
    let speech = shellpkg::dialect(case.shell);
    let mut seen = Vec::new();

    if let Some((open, _)) = speech.continuation {
        seen.push(a_continuation_reader_keeps_the_key(
            case, package, setup, open,
        ));
    }
    if let Some(command) = shellpkg::read_builtin_command(case.shell) {
        seen.push(the_read_builtin_keeps_the_key(
            case, package, setup, command,
        ));
    }
    if let Some(command) = shellpkg::macro_binding(case.shell) {
        seen.push(a_replayed_character_never_reaches_the_decision(
            case, package, setup, command,
        ));
    }
    if let Some((vi_mode, _)) = shellpkg::vi_keymap_commands(case.shell) {
        seen.push(a_vi_motion_keeps_the_key(case, package, setup, vi_mode));
    }
    seen
}

/// The gesture offered to a reader that is reading the rest of an unfinished command.
fn a_continuation_reader_keeps_the_key(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
    open: &str,
) -> DriveObservation {
    let mut session = fresh(case, package, setup);
    session.forget_events();
    session.type_line(open);
    let (_, event) = session.expect_event("a continuation reader", |event| {
        matches!(
            event,
            BridgeEvent::EditorEnter(params)
                if params.reader_context == kr_protocol::root::ReaderContext::Continuation
        )
    });
    let BridgeEvent::EditorEnter(entered) = event else {
        unreachable!("the predicate accepted an entry")
    };
    // The continuation reader's own state, asked for rather than assumed: a reader that had
    // already gone back to the primary prompt would answer this with the primary prompt's context.
    let read = session.reader_state_now(&entered, shellpkg::fence_id(31));
    let held = read.unwrap_or_else(|why| {
        panic!(
            "{}: the continuation reader's own state could not be read: {why}; the terminal \
             showed:\n{}",
            case.id,
            session.terminal_output()
        )
    });
    assert_eq!(
        held.context,
        kr_protocol::root::ReaderContext::Continuation,
        "{}: the reader the gesture is about is not the continuation reader",
        case.id
    );
    let before = format!("{}, reporting {}", held.describe(), held.doing());
    let after = the_editor_kept_the_key(
        case,
        &mut session,
        &held,
        "the continuation reader",
        &[],
        "kr-continuation-served",
    );
    // The session ends here. This shell abandons the unfinished command on the gesture, so a line
    // that would close the continuation opens another one instead, and nothing after it is at the
    // prompt it was written for.
    drop(session);
    DriveObservation::proved(DetachExclusion::ContinuationInput, before, after)
}

/// The gesture offered to the shell's own `read`, reading through the same editor.
fn the_read_builtin_keeps_the_key(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
    command: &str,
) -> DriveObservation {
    let mut session = fresh(case, package, setup);
    session.forget_events();
    session.type_line(command);
    // The reader this gesture is for is the builtin's own, and its entry report is written from
    // inside it: waiting for that report is what says the gesture is being offered to that reader
    // rather than to the terminal, which would answer the key itself.
    let (_, event) = session.expect_event("the read builtin's own reader", |event| {
        matches!(
            event,
            BridgeEvent::EditorEnter(params)
                if params.reader_context == kr_protocol::root::ReaderContext::ReadBuiltin
        )
    });
    let BridgeEvent::EditorEnter(entered) = event else {
        unreachable!("the predicate accepted an entry")
    };
    let read = session.reader_state_now(&entered, shellpkg::fence_id(32));
    let held = read.unwrap_or_else(|why| {
        panic!(
            "{}: the read builtin's own reader state could not be read: {why}; the terminal \
             showed:\n{}",
            case.id,
            session.terminal_output()
        )
    });
    assert_eq!(
        held.context,
        kr_protocol::root::ReaderContext::ReadBuiltin,
        "{}: the reader the gesture is about is not the read builtin's own",
        case.id
    );
    let before = format!("{}, reporting {}", held.describe(), held.doing());
    let after = the_editor_kept_the_key(
        case,
        &mut session,
        &held,
        "the read builtin's reader",
        &[],
        "kr-read-served",
    );
    DriveObservation::proved(DetachExclusion::ReadBuiltin, before, after)
}

/// A character the reader replayed out of a macro is the editor's own, not the person's gesture.
///
/// One prompt, one buffer, one key, and the only thing that differs is where the character came
/// from. The first arrives from the reader's own replay and the managed decision is never reached:
/// what happens to it is whatever this editor's own binding does with it. The second is typed at
/// that same untouched buffer, and there the managed decision is reached.
///
/// What this drive is allowed to claim depends on what it saw, not on what the key would have
/// done. A shell that ends has given the native answer itself, and the exit status says the shell
/// ended rather than died. A reader that carries on has to have said, in its own answer to a
/// fence, that it was replaying at all: a binding that did nothing would otherwise look exactly
/// the same from outside. Where it says nothing of the kind, the drive records what it did see and
/// the claim is narrowed to that.
fn a_replayed_character_never_reaches_the_decision(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
    command: &str,
) -> DriveObservation {
    let mut session = fresh(case, package, setup);
    assert!(
        session.run(command, "kr-macro-bound"),
        "{}: the macro could not be bound",
        case.id
    );
    let entered = session.latest_prompt();
    settle(&mut session, Duration::from_millis(200), REPLY);
    session.ensure_reading();
    let offered_to = session.reading_reader();
    session.forget_events();
    let read = session.reader_state_now(&entered, shellpkg::fence_id(21));
    let held = read.unwrap_or_else(|why| {
        panic!(
            "{}: the buffer the replay goes into could not be read: {why}; the terminal \
             showed:\n{}",
            case.id,
            session.terminal_output()
        )
    });
    assert!(
        held.buffer_empty && held.pending == kr_protocol::root::PendingReaderInput::NONE,
        "{}: the macro drive started at a prompt that was not empty and idle: {}",
        case.id,
        held.doing()
    );
    assert!(
        offered_to.same_reader(&held),
        "{}: the reader changed between the probe and the fence, so the buffer the replay goes \
         into is not the one that was checked",
        case.id
    );
    let before = format!("{}, reporting {}", held.describe(), held.doing());
    session.forget_events();

    // The replay. From here to the end of this drive neither managed decision may be reached: a
    // detach would take the macro's character for the person's gesture, and a consume would take
    // it for one this reader could not attribute. The character came from the reader's own replay,
    // so the decision is never the worker's at all. The waits below take events off the queue, and
    // the state reads drop what stood in front of the report they wanted; the inbox counted every
    // decision as it arrived, so the checks read all of them whatever was taken since.
    session.type_bytes(shellpkg::CTRL_T);

    // The reader's own answer while the replay is in flight, which is the only thing that
    // separates a macro being replayed from a binding that did nothing. The replayed character can
    // be this editor's own end of file at an empty prompt, so the shell may already have ended,
    // as it is allowed to, by the time the question is written: the write says it may find the
    // bridge gone, and a reader that is gone was not seen replaying.
    let replaying = session.expecting_the_bridge_to_go(|session| {
        session.reader_replaying(&entered, shellpkg::fence_id(23))
    });

    let ended = session.ended_within(Duration::from_secs(5));
    let proved;
    let after = if ended {
        // The editor's own binding for that character at an empty prompt is this shell's end of
        // file, and the shell took it. Ending is the native answer and nothing else here could
        // have produced it, so the exit status is read too: a shell that died is not a shell that
        // answered.
        let status = session
            .exit_status()
            .expect("a shell that has ended has a status");
        assert!(
            status.success(),
            "{}: the shell did not end on its own end of file; it exited with {status:?}",
            case.id
        );
        // The whole of the replay, not a window inside it: everything this session was told
        // while it waited for the shell to end is read here.
        assert!(
            no_managed_decision(&mut session),
            "{}: a character a macro replayed reached the managed decision before the shell \
             ended; the terminal showed:\n{}",
            case.id,
            session.terminal_output()
        );
        proved = true;
        format!(
            "the shell ended with status {}, which is this editor's own answer to that key at an \
             empty prompt",
            status.exit_code()
        )
    } else {
        // This case's own binding answers the key without ending the shell, so the native answer
        // is shown the other way round: the same key at the same untouched buffer does reach the
        // managed decision. The buffer is read before the second key is offered, so nothing this
        // drive did to find out stands between the two offers.
        // Some of these editors answer the replayed character by redrawing the prompt, which is a
        // new reader at a new buffer. That is the editor's own answer rather than a false pass, so
        // what it costs this drive is the claim that both keys went to one reader: the drive
        // records the reader it found afterwards and narrows to the two offers it did make. What
        // is never allowed is the replayed character reaching the managed decision, and the check
        // below stays absolute whichever reader is there.
        let after_replay = session.reader_state_now(&entered, shellpkg::fence_id(22));
        let one_reader = after_replay
            .as_ref()
            .is_ok_and(|after| held.same_reader(after));
        let one_buffer = after_replay
            .as_ref()
            .is_ok_and(|after| after.buffer_empty && after.buffer_revision == held.buffer_revision);
        // Everything the replay produced is read before the second key goes anywhere near the
        // reader, so nothing that arrived late can be lost behind the offer that follows.
        assert!(
            no_managed_decision(&mut session),
            "{}: a character a macro replayed reached the managed decision; the terminal \
             showed:\n{}",
            case.id,
            session.terminal_output()
        );
        proved = replaying && one_reader && one_buffer;
        session.type_bytes(shellpkg::CTRL_D);
        let (_, reached) = session.expect_event("the managed decision", |event| {
            matches!(
                event,
                BridgeEvent::EofDetach(_) | BridgeEvent::PreEofConsumed(_)
            )
        });
        format!(
            "the reader {}, {}, and the same key typed afterwards reached the managed decision \
             as {}",
            if replaying {
                "carried on and reported the replay as its own input"
            } else {
                "carried on and reported no replay of its own, so this drive claims the two \
                 offers and nothing more"
            },
            match &after_replay {
                Ok(after) if one_reader && one_buffer => format!(
                    "the same reader held the same untouched buffer at revision {}",
                    after.buffer_revision
                ),
                Ok(after) => format!(
                    "the reader afterwards was {}, so the second key went to a reader or a buffer \
                     the first offer was not at",
                    after.describe()
                ),
                Err(why) => format!(
                    "the reader afterwards was unobserved: {why}, so this drive says nothing \
                     about the buffer the second key was offered at"
                ),
            },
            shellpkg::name_of_event(&reached)
        )
    };

    DriveObservation {
        exclusion: DetachExclusion::MacroInput,
        before,
        after,
        proved,
    }
}

/// Whether neither managed decision arrived since the drive drew its boundary.
///
/// A drive that rejects a decision for a window rejects it for that window only, and one that
/// reads the queue misses a decision a wait has since taken off it. This reads the inbox's count,
/// which takes every decision in as it arrives and drops it only at the drive's own boundary, so
/// the rejection covers everything from the key to here.
fn no_managed_decision(session: &mut Session) -> bool {
    session.no_managed_decision_before(0)
}

/// The gesture offered to a vi motion that is waiting for the text it is to act on.
///
/// The keymap and the wait are both read out of the reader's own reports rather than assumed from
/// the keys that were typed: a setup that went wrong would otherwise pass through some other
/// exclusion and record this one as proved. Where a package reports no wait of its own, the drive
/// says so in its record instead of claiming one.
fn a_vi_motion_keeps_the_key(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
    vi_mode: &str,
) -> DriveObservation {
    let mut session = fresh(case, package, setup);
    assert!(
        session.run(vi_mode, "kr-vi-on"),
        "{}: the editor did not take vi bindings",
        case.id
    );
    let _ = session.latest_prompt();
    settle(&mut session, Duration::from_millis(300), REPLY);
    session.ensure_reading();

    session.forget_events();
    session.type_bytes(shellpkg::ESCAPE);
    let commanding = session
        .reader_said(REPLY)
        .unwrap_or_else(|| panic!("{}: the reader said nothing after the keymap key", case.id));
    assert_eq!(
        commanding.idle.editor.keymap,
        kr_protocol::root::EditorKeymap::ViCommand,
        "{}: the reader is not in its command keymap, so what follows is not a vi motion",
        case.id
    );

    session.forget_events();
    session.type_bytes(b"d");
    // What the reader says here is what this drive gets to claim. One that reports the operator
    // wait proves the state the exclusion names; one that reports without it, and one that says
    // nothing at all while it waits, each leave the drive with the keymap and the keys it typed,
    // and the record says so.
    let waiting = session.reader_said(REPLY);
    let pending = waiting
        .as_ref()
        .is_some_and(|report| report.mark.pending.vi_motion);
    // Whichever of the two it was, the drive is about the reader that reported the keymap: a
    // reader that had been replaced between the keymap key and the gesture would make every
    // observation here an observation of something that is gone.
    let one_reader = waiting
        .as_ref()
        .is_none_or(|report| commanding.mark.same_reader(&report.mark));
    assert!(
        one_reader,
        "{}: the reader was replaced between the keymap key and the operator key",
        case.id
    );
    let before = match &waiting {
        Some(report) => format!(
            "{}, and the reader {}",
            report.mark.describe(),
            if pending {
                "reported a vi motion waiting for its target"
            } else {
                "reported no wait of its own, so this drive claims the keymap and nothing more"
            }
        ),
        None => format!(
            "{} after the keymap key, and the reader said nothing at all while it waited for the \
             operator's target, so this drive claims the keymap and nothing more",
            commanding.mark.describe()
        ),
    };

    // The editor is in its command keymap, where a typed line is motions rather than text, so the
    // keys that put it back into insertion come before anything is asked of the shell. The
    // operator this drive left waiting takes the key after it as the target it wants, so the
    // cancel comes first: offered on its own, the insertion key is the operator's target and the
    // keymap does not change at all.
    let after = the_editor_kept_the_key(
        case,
        &mut session,
        &commanding.mark,
        "the vi motion",
        &[shellpkg::ESCAPE, b"i"],
        "kr-vi-served",
    );
    DriveObservation {
        exclusion: DetachExclusion::ViMotion,
        before,
        // The state was read out of the reader's own report only where it reported one. Where it
        // did not, the native effect stands and the state does not, which is what narrows this.
        after,
        proved: pending,
    }
}

/// Offers the gesture and says what the editor did with it, or fails saying what it did not.
///
/// Silence is not an answer. A reader that had died, one that had been replaced and one that never
/// took the key at all are all equally silent, and each of them would satisfy a check that only
/// asked for no managed event. So three things are required of a reader that kept the key: neither
/// managed event arrived, the reader that is there afterwards is the one the key was offered to,
/// and the shell and the bridge are both still working — which is a command of this session's own
/// running and the reader's own events still arriving while it does.
///
/// # Panics
///
/// Panics when the managed decision was reached, when the reader was replaced under the gesture,
/// or when nothing is working afterwards.
fn the_editor_kept_the_key(
    case: &QualificationCase,
    session: &mut Session,
    offered_to: &shellpkg::ReaderMark,
    named: &str,
    teardown: &[&[u8]],
    marker: &str,
) -> String {
    session.type_bytes(shellpkg::CTRL_D);
    assert!(
        !session.saw_event(Duration::from_millis(600), |event| matches!(
            event,
            BridgeEvent::EofDetach(_) | BridgeEvent::PreEofConsumed(_)
        )),
        "{}: {named} did not keep the key; it reached the managed decision and the terminal \
         showed:\n{}",
        case.id,
        session.terminal_output()
    );
    // What the reader did with the key afterwards is the editor's own business: one editor redraws
    // its prompt, another finishes a listing and starts a fresh read. Which of the two happened is
    // recorded rather than judged. What is not allowed is a reader that had already gone before
    // the key, and that is settled before the key is offered, where the state is read.
    let carried_on = session.still_the_same_reader(offered_to);
    // Whatever state the drive left the reader in, the keys that get this editor out of it come
    // before the shell is asked to run anything, and nothing is typed until the reader has said
    // they worked: an editor left where a typed line is motions rather than text would swallow the
    // command, and the silence would read as the gesture having ended the shell.
    let ready = session
        .serving_after_teardown(teardown, marker)
        .unwrap_or_else(|why| {
            panic!(
                "{}: after {named} kept the key: {why}; the terminal showed:\n{}",
                case.id,
                session.terminal_output()
            )
        });
    // The rejection covers the whole drive, not the moment after the key. A decision that arrived
    // late, while the teardown ran or the shell was proving itself, is still one the key reached,
    // and the inbox counted it as it arrived whatever took it off the queue since. It is judged
    // with the endpoint and the shell, on the drive's last read.
    session
        .ended_whole_with_no_decision()
        .unwrap_or_else(|why| {
            panic!(
                "{}: at the end of the drive after {named}: {why}; the terminal showed:\n{}",
                case.id,
                session.terminal_output()
            )
        });
    format!(
        "neither managed event from the key to the end of the drive, {}, {ready}, and the shell \
         then ran a command of this session's own with the bridge reporting its reader",
        if carried_on {
            "the same reader was still the one running"
        } else {
            "the reader moved on afterwards, which this editor's own answer to the key can do"
        }
    )
}

/// A gesture no fence can attribute is consumed, with one short hint per prompt.
fn an_unattributable_gesture_is_consumed_with_one_hint(
    case: &QualificationCase,
    session: &mut Session,
) {
    session.recover();
    session.forget_events();
    assert!(
        session.answered("kr-hint-ready"),
        "{}: the shell did not reach a prompt with no fence",
        case.id
    );
    let enter = session.next_prompt();
    settle(session, Duration::from_millis(200), REPLY);
    session.forget_events();

    session.ensure_reading();
    let before_key = session.written();
    session.type_bytes(shellpkg::CTRL_D);
    let (_, first) = session.expect_event("pre_eof_consumed", |event| {
        matches!(event, BridgeEvent::PreEofConsumed(_))
    });
    let BridgeEvent::PreEofConsumed(first) = first else {
        unreachable!()
    };
    assert!(
        matches!(
            first.reason,
            ConsumeReason::FenceMissing | ConsumeReason::FenceStale
        ),
        "{}: a gesture no fence can attribute was consumed for {:?}",
        case.id,
        first.reason
    );
    assert!(first.hint_printed, "{}", case.id);
    assert_eq!(
        first.prompt_generation, enter.prompt_generation,
        "{}",
        case.id
    );
    // The hint is what the screen shows, so this reads the screen as a display observation and
    // claims nothing about a command having run.
    assert!(
        session
            .drew_after(before_key, DETACH_HINT, REPLY)
            .was_drawn(),
        "{}: the hint was not printed; the terminal showed:\n{}",
        case.id,
        session.terminal_output()
    );
    let after_first = session.terminal_output().matches(DETACH_HINT).count();

    session.type_bytes(shellpkg::CTRL_D);
    let (_, second) = session.expect_event("a second pre_eof_consumed", |event| {
        matches!(event, BridgeEvent::PreEofConsumed(_))
    });
    let BridgeEvent::PreEofConsumed(second) = second else {
        unreachable!()
    };
    // The reader answered the first gesture from inside its own read, and the second is offered
    // at that same read, so nothing needs to be established again between them.
    assert!(
        !second.hint_printed,
        "{}: the hint is printed at most once per prompt",
        case.id
    );
    assert_eq!(
        session.terminal_output().matches(DETACH_HINT).count(),
        after_first,
        "{}: a second gesture at one prompt printed the hint again",
        case.id
    );
    assert!(session.alive(), "{}", case.id);

    // A fence from an earlier prompt is as stale as none at all.
    let stale = shellpkg::fence_for(
        &enter,
        shellpkg::fence_id(13),
        shellpkg::attachment_id(2),
        shellpkg::epoch(6),
    );
    session.publish(&stale);
    assert!(
        session.answered("kr-stale-ready"),
        "{}: the shell did not reach the next prompt",
        case.id
    );
    let _ = session.next_prompt();
    settle(session, Duration::from_millis(200), REPLY);
    session.ensure_reading();
    session.type_bytes(shellpkg::CTRL_D);
    let (_, third) = session.expect_event("a stale-fence consume", |event| {
        matches!(event, BridgeEvent::PreEofConsumed(_))
    });
    let BridgeEvent::PreEofConsumed(third) = third else {
        unreachable!()
    };
    assert_eq!(third.reason, ConsumeReason::FenceStale, "{}", case.id);
    assert!(
        third.hint_printed,
        "{}: a new prompt prints the hint again",
        case.id
    );
}

/// The gesture moves with the terminal's own end-of-file character, at the next prompt.
///
/// One of these readers holds the terminal in the shell's own modes and refreshes them from the
/// terminal after every command, which is where a `stty eof` of the person's own lands. A command
/// is run between the change and the gesture for exactly that reason.
fn the_gesture_follows_the_terminals_own_character(
    case: &QualificationCase,
    session: &mut Session,
) {
    let speech = shellpkg::dialect(case.shell);
    let (Some(change), Some(disable)) = (speech.veof_change, speech.veof_disable) else {
        panic!(
            "{}: this case claims a gesture change its shell cannot be told to make",
            case.id
        );
    };
    session.forget_events();
    assert!(
        session.run(change, "kr-veof-set"),
        "{}: the terminal's end-of-file character was not changed",
        case.id
    );
    let (_, changed) = session.expect_event("gesture_changed", |event| {
        matches!(event, BridgeEvent::GestureChanged(_))
    });
    let BridgeEvent::GestureChanged(changed) = changed else {
        unreachable!()
    };
    assert_eq!(
        changed.gesture,
        EofGesture::TerminalEof {
            byte: kr_protocol::scalars::U64::new(0x07)
        },
        "{}: the gesture did not follow the terminal's own character",
        case.id
    );

    // A command runs between the change and the gesture: this reader takes the terminal back into
    // its own modes afterwards, and the change has to survive that rather than the first prompt.
    assert!(
        session.answered("kr-veof-between"),
        "{}: the shell did not run a command after the change",
        case.id
    );
    let (_, fence) = session.fenced_after_a_command(14);
    settle(session, Duration::from_millis(200), REPLY);
    // The character the gesture has moved to is the terminal's own end-of-file character now, so
    // a terminal still in its line mode would answer this key itself.
    session.ensure_reading();
    session.type_bytes(shellpkg::CTRL_G);
    let (id, event) = session.expect_event("eof_detach on the new gesture", |event| {
        matches!(event, BridgeEvent::EofDetach(_))
    });
    let BridgeEvent::EofDetach(detach) = event else {
        unreachable!()
    };
    assert_eq!(detach.fence_id, fence.fence_id, "{}", case.id);
    session.answer_event(id, shellpkg::detached(shellpkg::attachment_id(3)));
    assert!(session.alive(), "{}", case.id);

    // With no end-of-file character there is no gesture at all.
    assert!(
        session.run(disable, "kr-veof-undef"),
        "{}: the terminal's end-of-file character was not taken away",
        case.id
    );
    let (_, gone) = session.expect_event("gesture_changed to none", |event| {
        matches!(
            event,
            BridgeEvent::GestureChanged(change) if change.gesture == EofGesture::Disabled
        )
    });
    let BridgeEvent::GestureChanged(_) = gone else {
        unreachable!()
    };
    // A terminal with no end-of-file character has no gesture, so no character is one.
    let (_, _fence) = session.fenced_after_a_command(15);
    session.ensure_reading();
    session.type_bytes(shellpkg::CTRL_G);
    assert!(
        !session.saw_event(Duration::from_millis(500), |event| matches!(
            event,
            BridgeEvent::EofDetach(_) | BridgeEvent::PreEofConsumed(_)
        )),
        "{}: a terminal with no gesture still produced one",
        case.id
    );
    // A terminal with no gesture is the claim, so the shell and the bridge have to still be there
    // for that to mean anything: a session that had ended would produce no gesture either.
    session
        .still_serving("kr-veof-served")
        .unwrap_or_else(|why| {
            panic!(
                "{}: nothing was working after the gesture was taken away: {why}",
                case.id
            )
        });
    // And the absence holds for the whole drive, not only for the moment after the key, judged
    // with the endpoint and the shell on the drive's last read.
    session
        .ended_whole_with_no_decision()
        .unwrap_or_else(|why| {
            panic!(
                "{}: at the end of the drive with no gesture: {why}",
                case.id
            )
        });
}

/// The customisation itself writes the line, and the reader reports what it wrote.
///
/// Typing a character proves only that typing fills a buffer. This drives the customisation's own
/// operation: a line it remembered is offered as a suggestion for a prefix, the person accepts it
/// with the key the customisation bound, and what ends up in the reader's buffer is text nobody
/// typed.
fn plugin_writes_the_buffer(
    case: &QualificationCase,
    session: &mut Session,
) -> kr_protocol::root::RootEditorEnterParams {
    if case.stack == "fzf" {
        return the_widget_puts_its_own_choice_in_the_line(case, session);
    }
    // The line the customisation remembers prints something its own text does not contain, so a
    // run of it is the buffer having held the whole line rather than the editor having drawn one.
    const REMEMBERED: &str = "echo kr-sugg''estion-ran";
    const PREFIX: &str = "echo kr-sugg";
    const PRINTED: &str = "kr-suggestion-ran";
    const OFFERED: &str = "estion-ran";
    const ACCEPT: &[u8] = &[0x05];

    assert!(
        session.run(REMEMBERED, PRINTED),
        "{}: the line the customisation is to remember did not run",
        case.id
    );
    let entered = session.next_prompt();
    settle(session, Duration::from_millis(300), REPLY);
    session.ensure_reading();

    let before = session.written();
    session.type_bytes(PREFIX.as_bytes());
    settle(session, Duration::from_millis(250), REPLY);
    assert!(
        session
            .drew_after(before, OFFERED, Duration::from_secs(5))
            .was_drawn(),
        "{}: the customisation offered nothing for {PREFIX:?}; the terminal showed:\n{}",
        case.id,
        session.terminal_output()
    );

    session.type_bytes(ACCEPT);
    settle(session, Duration::from_millis(250), REPLY);
    let held = session.fence_exchange(&entered, shellpkg::fence_id(6));
    assert!(
        !held.editor.buffer_empty,
        "{}: the reader reported an empty prompt while holding a line the customisation wrote",
        case.id
    );
    assert!(
        held.editor.buffer_revision.get() > 0,
        "{}: the reader reported no edit at all",
        case.id
    );

    let accepted = session.written();
    session.type_bytes(b"\r");
    assert!(
        session.drew_after(accepted, PRINTED, REPLY).was_drawn(),
        "{}: what the customisation put in the buffer did not run; the terminal showed:\n{}",
        case.id,
        session.terminal_output()
    );
    let entered = session.next_prompt();
    settle(session, Duration::from_millis(300), REPLY);
    session.ensure_reading();
    entered
}

/// A takeover while the customisation has the reader waiting for the rest of a key sequence.
///
/// Section 7 says a takeover cancels the incomplete decoder and editor operations through the
/// native cancellation path, discards the old lease's unread input and keeps the edit buffer. A
/// plugin that binds a multi-key sequence is exactly how a reader ends up in such a wait in an
/// ordinary session, so the wait is entered through the customisation's own bindings where the
/// shell has them and through the reader's own escape prefix where it does not.
fn a_takeover_ends_a_wait_the_customisation_left_the_reader_in(
    case: &QualificationCase,
    session: &mut Session,
) {
    let wait = shellpkg::pending_wait(case.shell)
        .expect("the corpus check refused this claim for a reader with no such wait");
    let (mut enter, _fence) = session.fenced_after_a_command(17);
    settle(session, Duration::from_millis(200), REPLY);
    if let Some((command, marker)) = wait.prepare {
        assert!(
            session.run(command, marker),
            "{}: the wait could not be prepared",
            case.id
        );
        // The preparation ran a command, so the reader the fence was about has gone. The one this
        // takeover is about is the one running now.
        let (entered, _) = session.fenced_after_a_command(18);
        enter = entered;
        settle(session, Duration::from_millis(200), REPLY);
    }

    // A line of the person's, which the cancellation has to keep.
    session.ensure_reading();
    session.type_bytes(b"kr-kept");
    std::thread::sleep(Duration::from_millis(120));
    session.type_bytes(wait.enter);
    std::thread::sleep(Duration::from_millis(150));

    // A fence asked while the reader is inside that wait reports the queue that is holding it,
    // rather than a clear one.
    let held = session.ask(WorkerRequest::Fence(RootEditorFenceParams {
        session_id: session.session_id,
        fence_id: shellpkg::fence_id(18),
        prompt_generation: enter.prompt_generation,
        reader_revision: enter.reader_revision,
        deadline_ms: FENCE_EXCHANGE_TIMEOUT,
        cause: FenceCause::LeaseChange,
    }));
    match session.answer(held) {
        BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(acknowledgement)) => {
            if wait.partial_key_queue {
                assert!(
                    !acknowledgement.queues.partial_key_drained,
                    "{}: the reader reported every queue clear while it was waiting for a key",
                    case.id
                );
            }
        }
        BridgeAnswer::Fence(RootEditorFenceResult::Refused(_)) => {}
        other => panic!("{}: the reader answered a fence with {other:?}", case.id),
    }

    // The takeover's own cancellation ends that wait without taking the line away.
    let cancelled = session.ask(WorkerRequest::Cancel(CancelKeyWait {
        session_id: session.session_id,
        sequence: kr_protocol::scalars::U64::new(1),
        epoch: enter_epoch(),
        prompt_generation: enter.prompt_generation,
        reader_revision: enter.reader_revision,
    }));
    let BridgeAnswer::Cancel(report) = session.answer(cancelled) else {
        panic!(
            "{}: the reader answered a cancellation with something else",
            case.id
        )
    };
    assert_eq!(
        report.sequence,
        kr_protocol::scalars::U64::new(1),
        "{}",
        case.id
    );
    assert!(
        report.buffer_preserved,
        "{}: a cancellation took the person's line away",
        case.id
    );

    // The retried fence finds the reader out of its wait and its queues clear, with the line still
    // there: what was discarded was the key the wait was holding, not the edit buffer.
    let retried = session.fence_exchange(&enter, shellpkg::fence_id(19));
    assert!(
        retried.queues.partial_key_drained,
        "{}: the partial-key queue is still holding something after the cancellation",
        case.id
    );
    assert!(
        !retried.editor.buffer_empty,
        "{}: the line the person had typed did not survive the takeover",
        case.id
    );
}

/// A launch whose reader budget has already gone installs nothing.
///
/// Section 7 bounds the reservation at 250 ms and says that on timeout the launch is rejected with
/// `EDITOR_BUSY` and no command is installed. The reader is bound by the same budget, which is
/// what makes "no command is installed" true rather than a hope that the worker's own answer wins
/// the race: this asks for a launch whose budget is already spent and checks the editor.
fn a_launch_past_its_reader_budget_installs_nothing(
    case: &QualificationCase,
    session: &mut Session,
) {
    let (entered, fence) = session.fenced_after_a_command(20);
    settle(session, Duration::from_millis(200), REPLY);

    let id = session.ask(WorkerRequest::Launch(LaunchMailboxRequest {
        session_id: session.session_id,
        transaction: LaunchTransactionId::new(kr_protocol::scalars::Uuid::from_bytes([0x63; 16])),
        fence_id: fence.fence_id,
        command: LaunchCommand::Arguments(vec![
            "printf".to_owned(),
            "kr-launch-must-not-run".to_owned(),
        ]),
        expected_prompt_generation: entered.prompt_generation,
        expected_buffer_revision: entered.editor.buffer_revision,
        expected_cwd_revision: entered.cwd_revision,
        // Already spent: the reader measures it from when the request reached it.
        deadline_ms: kr_protocol::scalars::DurationMs::new(0),
    }));
    let BridgeAnswer::Launch(decision) = session.answer(id) else {
        panic!(
            "{}: the reader answered a launch with something else",
            case.id
        )
    };
    let rejected = match decision {
        LaunchDecision::Rejected(rejected) => rejected,
        LaunchDecision::Accepted(_) => {
            panic!("{}: a launch with no budget left was installed", case.id)
        }
    };
    assert_eq!(
        rejected.reason,
        LaunchRejectionReason::Timeout,
        "{}: a spent budget was refused for another reason",
        case.id
    );

    // Nothing is in the editor and nothing ran.
    let after = session.fence_exchange(&entered, shellpkg::fence_id(21));
    assert!(
        after.editor.buffer_empty,
        "{}: the editor is holding a command a refused launch did not install",
        case.id
    );
    assert!(
        !session.terminal_output().contains("kr-launch-must-not-run"),
        "{}: a refused launch ran",
        case.id
    );
}

/// The lease epoch the harness's own fences are published under.
fn enter_epoch() -> kr_protocol::ids::InputLeaseEpoch {
    shellpkg::epoch(4)
}

/// The customisation's own widget runs a program inside the reader and puts its choice in the line.
///
/// Two keys are sent and neither is a character: the chord the widget is bound to, and the return
/// that chooses. What is in the reader's buffer afterwards is the widget's, and the reader reports
/// it as a line rather than as an empty prompt — which is what section 7 says a prompt hook cannot
/// tell apart.
fn the_widget_puts_its_own_choice_in_the_line(
    case: &QualificationCase,
    session: &mut Session,
) -> kr_protocol::root::RootEditorEnterParams {
    const CHORD: &[u8] = &[0x14];
    const CHOICE: &str = "kr-fzf-choice";

    let (entered, _fence) = session.fenced_after_a_command(24);
    settle(session, Duration::from_millis(200), REPLY);
    let empty = session.fence_exchange(&entered, shellpkg::fence_id(25));
    assert!(
        empty.editor.buffer_empty,
        "{}: the prompt the widget is about was not empty",
        case.id
    );

    let before = session.written();
    session.ensure_reading();
    session.type_bytes(CHORD);
    assert!(
        session.drew_after(before, CHOICE, REPLY).was_drawn(),
        "{}: the widget drew nothing to choose from; the terminal showed:\n{}",
        case.id,
        session.terminal_output()
    );
    session.type_bytes(b"\r");
    settle(session, Duration::from_millis(400), REPLY);

    let held = session.fence_exchange(&entered, shellpkg::fence_id(26));
    assert!(
        !held.editor.buffer_empty,
        "{}: the widget's own choice did not reach the reader's buffer; the terminal showed:\n{}",
        case.id,
        session.terminal_output()
    );
    assert!(
        held.editor.buffer_revision.get() > empty.editor.buffer_revision.get(),
        "{}: the reader reported no edit between the empty prompt and the widget's choice",
        case.id
    );
    session.clear_line();
    settle(session, Duration::from_millis(200), REPLY);
    entered
}

/// A second start over the same home, which is the only one a cached early prompt exists for.
///
/// The theme draws a prompt from that cache before the startup file has finished, so what this
/// asserts is the order the warm start records and the reader that ends up running afterwards:
/// the early prompt is drawing, not a reader, and the managed one is what answers a fence.
fn a_second_start_draws_from_the_cache_the_first_wrote(
    case: &QualificationCase,
    package: &Package,
    setup: &CaseSetup,
) {
    let warm = case
        .warm_order
        .as_ref()
        .expect("the corpus check refused a case without one");
    setup.forget_order();
    let mut session = Session::start_for(package, case, setup);
    let enter = session.first_prompt_within(STARTUP);
    settle(&mut session, Duration::from_millis(300), REPLY);
    session.ensure_reading();
    assert_eq!(
        &setup.recorded_order(),
        warm,
        "{}: a second start over the same home did not draw from the cache the first wrote; the \
         terminal showed:\n{}",
        case.id,
        session.terminal_output()
    );
    let acknowledgement = session.fence_exchange(&enter, shellpkg::fence_id(7));
    assert_eq!(acknowledgement.prompt_generation, enter.prompt_generation);
    assert!(
        acknowledgement.editor.buffer_empty,
        "{}: the reader that came out of the early prompt was holding something",
        case.id
    );
    assert!(
        session.alive(),
        "{}: the shell did not survive its warm start",
        case.id
    );
}

/// How long a reader is given before a case calls it a failure.
const REPLY: Duration = Duration::from_secs(20);

/// How long a person's own startup is given to finish and draw its first prompt.
///
/// A framework that reads hundreds of files and builds a completion cache is slow on a machine
/// running several of these at once, and being slow there is not a package that failed.
const STARTUP: Duration = Duration::from_secs(90);

#[test]
fn every_case_names_the_requirement_rows_it_closes() {
    let corpus = cases();
    let covered: BTreeSet<String> = corpus
        .iter()
        .flat_map(|case| case.covers.iter().cloned())
        .collect();
    assert!(
        covered.contains("KR-REQ-07.87"),
        "no case covers the plugin-stack qualification"
    );
    assert!(
        covered.contains("KR-REQ-07.85"),
        "no case covers the managed baselines"
    );
}

/// One row of a table in the upstream register.
fn register_rows(body: &str, marker: &str) -> Vec<Vec<String>> {
    let open = format!("<!-- kr:{marker} -->");
    let close = format!("<!-- /kr:{marker} -->");
    let start = body
        .find(&open)
        .unwrap_or_else(|| panic!("docs/shell-integration/upstream.md has no {open}"))
        + open.len();
    let end = body[start..]
        .find(&close)
        .unwrap_or_else(|| panic!("docs/shell-integration/upstream.md has no {close}"))
        + start;
    body[start..end]
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_owned())
                .collect::<Vec<_>>()
        })
        // The header and the separator under it are not rows.
        .skip(2)
        .collect()
}

/// Today, as the register writes its dates.
fn today() -> (i64, u32, u32) {
    let days = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a clock after 1970")
            .as_secs()
            / 86_400,
    )
    .expect("a date inside this era");
    // Days from the civil epoch to the year, month and day, by Howard Hinnant's algorithm.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).expect("a day");
    let month = u32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .expect("a month");
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Reads a `YYYY-MM-DD` cell.
fn as_date(cell: &str) -> (i64, u32, u32) {
    let mut parts = cell.split('-');
    let mut next = |what: &str| -> i64 {
        parts
            .next()
            .and_then(|part| part.parse().ok())
            .unwrap_or_else(|| panic!("{cell:?} is not a date: no {what}"))
    };
    let year = next("year");
    let month = u32::try_from(next("month")).expect("a month");
    let day = u32::try_from(next("day")).expect("a day");
    assert!(
        parts.next().is_none(),
        "{cell:?} has more than a year, a month and a day"
    );
    assert!(
        (2020..=2100).contains(&year),
        "{cell:?} is not a date this register could carry"
    );
    assert!((1..=12).contains(&month), "{cell:?} names no month");
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let longest = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if leap => 29,
        _ => 28,
    };
    assert!(
        (1..=longest).contains(&day),
        "{cell:?} names a day that month does not have"
    );
    (year, month, day)
}

/// The day number of a date, counted from the civil epoch: the inverse of [`today`]'s arithmetic.
fn day_number((year, month, day): (i64, u32, u32)) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// A number written as a word or as digits.
fn number_word(word: &str) -> Option<u32> {
    const WORDS: [&str; 31] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
        "twenty-one",
        "twenty-two",
        "twenty-three",
        "twenty-four",
        "twenty-five",
        "twenty-six",
        "twenty-seven",
        "twenty-eight",
        "twenty-nine",
        "thirty",
    ];
    let word = word
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_ascii_lowercase();
    WORDS
        .iter()
        .position(|known| *known == word)
        .and_then(|number| u32::try_from(number).ok())
        .or_else(|| word.parse().ok())
}

/// The figure in the first "within <figure> <unit>" of `text`: "within fourteen days" is 14 for the
/// unit "days". Line breaks count as spaces.
fn figure_within(text: &str, unit: &str) -> Option<u32> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut rest = flat.as_str();
    while let Some(at) = rest.find("within ") {
        rest = &rest[at + "within ".len()..];
        let Some((word, after)) = rest.split_once(' ') else {
            break;
        };
        if after.starts_with(unit)
            && let Some(figure) = number_word(word)
        {
            return Some(figure);
        }
    }
    None
}

/// The text between a pair of the register's markers.
fn marked_block(body: &str, marker: &str) -> String {
    let open = format!("<!-- kr:{marker} -->");
    let close = format!("<!-- /kr:{marker} -->");
    let start = body
        .find(&open)
        .unwrap_or_else(|| panic!("docs/shell-integration/upstream.md has no {open}"))
        + open.len();
    let end = body[start..]
        .find(&close)
        .unwrap_or_else(|| panic!("docs/shell-integration/upstream.md has no {close}"))
        + start;
    body[start..end].to_owned()
}

/// The day the triage record started: a row of this date is an assessment of what was already out.
const REGISTER_STARTED: (i64, u32, u32) = (2026, 9, 20);

/// The date after `label` in `text`, written `YYYY-MM-DD`.
fn dated_after(text: &str, label: &str) -> Option<(i64, u32, u32)> {
    let at = text.find(label)? + label.len();
    let token = text.get(at..at + 10)?;
    token
        .chars()
        .all(|c| c.is_ascii_digit() || c == '-')
        .then(|| as_date(token))
}

/// What is wrong with the register's figures, as lines to print: the update target it states, the
/// release page's statement of the same target, the date every new row counts its target from,
/// and the advisories the PowerShell package refuses.
///
/// A phrase such as "within fourteen days" proves nothing about a row, so this reads the figures.
/// The target is the number of days after the upstream release (the date in a row's change cell
/// after "released"), not after the day a row was written, so a late assessment cannot move its own
/// deadline. Rows of the day the record started are assessments of what was already out, and a row
/// that names an advisory of the fish lock by its RustSec identifier is an audit of the lock.
fn register_problems(
    register: &str,
    page: &str,
    powershell_advisories: &serde_json::Value,
) -> Vec<String> {
    let mut problems = Vec::new();

    let block = marked_block(register, "target");
    let triage_days = figure_within(&block, "working day");
    let requalify_days = figure_within(&block, "days");
    let section = page
        .split("## The shell packages' update target")
        .nth(1)
        .map(|rest| rest.split("\n## ").next().unwrap_or(rest).to_owned())
        .unwrap_or_default();
    if triage_days.is_none() || requalify_days.is_none() {
        problems.push(format!(
            "the register's target states no figures: {triage_days:?} working days to triage, {requalify_days:?} days to publish"
        ));
    }
    if figure_within(&section, "working day") != triage_days
        || figure_within(&section, "days") != requalify_days
    {
        problems.push(format!(
            "the release page and the register state different targets: the register {triage_days:?} working days and {requalify_days:?} days, the page {:?} and {:?}",
            figure_within(&section, "working day"),
            figure_within(&section, "days")
        ));
    }
    let from_register = dated_after(register, "published from ");
    let from_page = dated_after(&section, "published from ");
    if from_register != Some(REGISTER_STARTED) {
        problems.push(format!(
            "the register counts the fish build's advisories from {from_register:?}, and the day the record started is {REGISTER_STARTED:?}"
        ));
    }
    if from_register.is_none() || from_register != from_page {
        problems.push(format!(
            "the register and the release page count the fish build's advisories from different days: {from_register:?} and {from_page:?}"
        ));
    }

    let triage = register_rows(register, "triage");
    for row in &triage {
        let [
            date,
            change,
            _packages,
            _assessment,
            target_release,
            _status,
        ] = row.as_slice()
        else {
            continue;
        };
        let audit = change.contains("RUSTSEC-");
        if as_date(date) == REGISTER_STARTED || audit {
            continue;
        }
        let Some(released) = dated_after(change, "released ") else {
            problems.push(format!(
                "the triage row of {date} ({change}) names no upstream release date after \"released\""
            ));
            continue;
        };
        let due = day_number(as_date(target_release)) - day_number(released);
        if let Some(allowed) = requalify_days
            && due > i64::from(allowed)
        {
            problems.push(format!(
                "the triage row of {date} ({change}) targets {due} days after the upstream release and the register allows {allowed}"
            ));
        }
    }

    let pins = register_rows(register, "pins");
    let pin = pins.iter().find(|row| row[0] == "psreadline");
    let listed = powershell_advisories
        .as_array()
        .cloned()
        .unwrap_or_default();
    for advisory in listed {
        let id = advisory["id"].as_str().unwrap_or_default();
        if !triage
            .iter()
            .any(|row| row[1].contains(id) && row[2].split(", ").any(|p| p == "psreadline"))
        {
            problems.push(format!(
                "the PowerShell package refuses {id}, and the triage record has no row for it"
            ));
        }
        for fixed in advisory["first_fixed"]
            .as_object()
            .into_iter()
            .flat_map(serde_json::Map::values)
        {
            let fixed = fixed.as_str().unwrap_or_default();
            if !pin.is_some_and(|row| row[2].contains(fixed)) {
                problems.push(format!(
                    "the PowerShell pin row does not name {fixed}, the first fixed release of {id}"
                ));
            }
        }
    }
    problems
}

/// The name a triage row gives its change: the words of the change cell up to the first comma or
/// semicolon, which is where a row says which change it is about and starts to describe it.
fn change_name(change: &str) -> &str {
    change.split([',', ';']).next().unwrap_or(change).trim()
}

/// The identifiers of the change a triage row names: the words of its name that carry a digit and
/// a hyphen or a dot inside them, such as `CVE-2026-69806`, `GHSA-r9hj-j2rw-4q3m`, `zsh-5.9.3` or
/// `v7.4.21`. A name with none of them is its own identifier.
fn change_identifiers(change: &str) -> Vec<String> {
    let name = change_name(change);
    let found: Vec<String> = name
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|word| {
            word.chars().any(|c| c.is_ascii_digit()) && word.chars().any(|c| c == '-' || c == '.')
        })
        .map(str::to_owned)
        .collect();
    if found.is_empty() {
        vec![name.to_owned()]
    } else {
        found
    }
}

/// Whether `text` names `identifier` as a whole: not as part of a longer word or number, which is
/// what the daily check reads a row for.
fn mentions(text: &str, identifier: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(identifier).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let mut after = text[at + identifier.len()..].chars();
        let next = after.next();
        let behind_ok = before.is_none_or(|c| !(word(c) || c == '.' || c == '-'));
        let ahead_ok = match next {
            None => true,
            Some(c) if word(c) || c == '-' => false,
            Some('.') => !after.next().is_some_and(|d| d.is_ascii_digit()),
            Some(_) => true,
        };
        behind_ok && ahead_ok
    })
}

/// The rows that are still `scheduled` past their target release and are the newest assessment of
/// their change for a package, as lines to print.
///
/// One rule picks the assessment that stands, here and in the daily check of the upstreams: rows
/// are ordered by their date and, within one day, by their place in the table, and of the rows
/// that name a package and mention an identifier of a change the last is the assessment, while the
/// rows before it are the record of what was thought earlier. A row that names several packages
/// stands for each of them apart, so a later row for one package leaves the others waiting.
fn scheduled_past_their_target(triage: &[Vec<String>], now: (i64, u32, u32)) -> Vec<String> {
    let mut late = Vec::new();
    for (index, row) in triage.iter().enumerate() {
        let [date, change, packages, _assessment, target_release, status] = row.as_slice() else {
            continue;
        };
        if status != "scheduled" || as_date(target_release) >= now {
            continue;
        }
        let identifiers = change_identifiers(change);
        let waiting: Vec<&str> = packages
            .split(", ")
            .filter(|package| {
                !triage.iter().enumerate().any(|(other, later)| {
                    let [later_date, later_change, later_packages, ..] = later.as_slice() else {
                        return false;
                    };
                    (as_date(later_date), other) > (as_date(date), index)
                        && later_packages.split(", ").any(|own| own == *package)
                        && identifiers
                            .iter()
                            .any(|identifier| mentions(later_change, identifier))
                })
            })
            .collect();
        if !waiting.is_empty() {
            late.push(format!(
                "{date}: {} (target {target_release}) for {}",
                change_name(change),
                waiting.join(", ")
            ));
        }
    }
    late
}

/// KR-REQ-07.88: a row that is still scheduled after its target stands as a missed deadline only
/// when it is the newest assessment of its change for a package.
///
/// The newest assessment is the last row, by date and then by place in the table, that names the
/// package and mentions an identifier of the change, wherever it stands in the table and however
/// it is worded. A replacement replaces a row for the packages it names alone, and a row about
/// another change, another package or an earlier day replaces nothing. The deadline is read from
/// the table's own rows with a date as the caller's, so the case does not depend on the day it
/// runs.
#[test]
fn a_scheduled_row_past_its_target_is_a_missed_deadline_only_when_it_is_the_newest_for_its_change()
{
    let row = |date: &str, change: &str, packages: &str, target: &str, status: &str| {
        vec![
            date.to_owned(),
            change.to_owned(),
            packages.to_owned(),
            "an assessment of more than eight words".to_owned(),
            target.to_owned(),
            status.to_owned(),
        ]
    };
    let now = (2026, 10, 28);
    let scheduled = row(
        "2026-10-24",
        "PowerShell v7.4.21, a release of the 7.4 series; released 2026-10-13",
        "psreadline",
        "2026-10-27",
        "scheduled",
    );
    assert_eq!(
        scheduled_past_their_target(std::slice::from_ref(&scheduled), now).len(),
        1,
        "a scheduled row past its target and alone is a missed deadline"
    );
    let mut table = vec![scheduled.clone()];
    table.push(row(
        "2026-10-24",
        "PowerShell v7.4.21, read again; released 2026-10-13",
        "psreadline",
        "2026-10-27",
        "not-affected",
    ));
    assert!(
        scheduled_past_their_target(&table, now).is_empty(),
        "a later row about the same change replaces the scheduled one"
    );
    for (name, other) in [
        (
            "another change",
            row(
                "2026-10-24",
                "PowerShell v7.5.12; released 2026-10-13",
                "psreadline",
                "2026-10-27",
                "not-affected",
            ),
        ),
        (
            "a longer version number",
            row(
                "2026-10-24",
                "PowerShell v7.4.211; released 2026-10-13",
                "psreadline",
                "2026-10-27",
                "not-affected",
            ),
        ),
        (
            "another package",
            row(
                "2026-10-24",
                "PowerShell v7.4.21; released 2026-10-13",
                "zsh",
                "2026-10-27",
                "not-affected",
            ),
        ),
        (
            "an earlier day",
            row(
                "2026-10-23",
                "PowerShell v7.4.21; released 2026-10-13",
                "psreadline",
                "2026-10-27",
                "not-affected",
            ),
        ),
    ] {
        let table = vec![scheduled.clone(), other];
        assert_eq!(
            scheduled_past_their_target(&table, now).len(),
            1,
            "a row about {name} replaced the scheduled one"
        );
    }

    // One rule for "the newest row" here and in the daily check: wording and place in the table do
    // not matter, the date and then the order do.
    let worded_otherwise = row(
        "2026-10-25",
        "The 7.4 series' release (v7.4.21), assessed again; released 2026-10-13",
        "psreadline",
        "2026-10-27",
        "not-affected",
    );
    assert!(
        scheduled_past_their_target(&[scheduled.clone(), worded_otherwise.clone()], now).is_empty(),
        "a row that mentions the identifier in other words replaces the scheduled one"
    );
    assert!(
        scheduled_past_their_target(&[worded_otherwise, scheduled.clone()], now).is_empty(),
        "a row of a later day replaces the scheduled one from above it in the table"
    );
    let same_day_above = row(
        "2026-10-24",
        "PowerShell v7.4.21, read again; released 2026-10-13",
        "psreadline",
        "2026-10-27",
        "not-affected",
    );
    assert_eq!(
        scheduled_past_their_target(&[same_day_above, scheduled.clone()], now).len(),
        1,
        "of two rows of one day the lower one stands, so a row above does not replace it"
    );

    // A row stands for each package it names apart.
    let two_packages = row(
        "2026-10-24",
        "PowerShell v7.4.21, a release of the 7.4 series; released 2026-10-13",
        "psreadline, zsh",
        "2026-10-27",
        "scheduled",
    );
    let for_psreadline = row(
        "2026-10-25",
        "PowerShell v7.4.21, read again; released 2026-10-13",
        "psreadline",
        "2026-10-27",
        "not-affected",
    );
    let late = scheduled_past_their_target(&[two_packages.clone(), for_psreadline.clone()], now);
    assert_eq!(
        late.len(),
        1,
        "a later row for one package leaves the other waiting"
    );
    assert!(
        late[0].ends_with("for zsh"),
        "the line names the package still waiting: {late:?}"
    );
    let for_zsh = row(
        "2026-10-25",
        "PowerShell v7.4.21, read again; released 2026-10-13",
        "zsh",
        "2026-10-27",
        "not-affected",
    );
    assert!(
        scheduled_past_their_target(&[two_packages, for_psreadline, for_zsh], now).is_empty(),
        "a row for each package replaces a row that names both"
    );

    let mut table = vec![scheduled.clone()];
    table.push(row(
        "2026-10-25",
        "PowerShell v7.4.21, read again; released 2026-10-13",
        "psreadline",
        "2026-10-27",
        "scheduled",
    ));
    assert_eq!(
        scheduled_past_their_target(&table, now).len(),
        1,
        "a newest row that is itself scheduled past its target is the missed deadline"
    );
    assert!(
        scheduled_past_their_target(std::slice::from_ref(&scheduled), (2026, 10, 27)).is_empty(),
        "a row is on time on the day of its target"
    );
}

/// KR-REQ-07.88: the register and the pins are one thing, and the release page carries its target.
///
/// What is installed is checked against the same pins by
/// [`the_packages_built_here_were_built_from_the_registers_pins`], where packages are built.
#[test]
fn the_upstream_register_agrees_with_the_pins() {
    let path = repository_root().join("docs/shell-integration/upstream.md");
    let body = std::fs::read_to_string(&path).expect("the register is committed");
    let pins = register_rows(&body, "pins");
    assert!(
        pins.len() >= 4,
        "the register names {} packages",
        pins.len()
    );

    let target = {
        let open = "<!-- kr:target -->";
        let close = "<!-- /kr:target -->";
        let start = body.find(open).expect("the register states its target") + open.len();
        let end = body[start..].find(close).expect("the target block closes") + start;
        body[start..end].to_owned()
    };
    for phrase in [
        "within one working day",
        "within fourteen days",
        "requalified",
        "already running",
    ] {
        assert!(
            target.contains(phrase),
            "the published update target does not say {phrase:?}"
        );
    }
    // The people who consume a release read the release page, so the target is published there as
    // well as here, and the two say the same thing.
    let releases = std::fs::read_to_string(repository_root().join("docs/releases/packages.md"))
        .expect("the release page is committed");
    for phrase in [
        "within one working day",
        "within fourteen days",
        "native_compat",
        "docs/shell-integration/upstream.md",
    ] {
        assert!(
            releases.contains(phrase),
            "the release page does not carry the update target: no {phrase:?}"
        );
    }

    // The figures the register states, and the dates its rows count from, are read rather than
    // looked for.
    let psreadline_manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repository_root().join("shells/psreadline/manifest.json"))
            .expect("the PowerShell manifest"),
    )
    .expect("the PowerShell manifest decodes");
    let problems = register_problems(
        &body,
        &releases,
        &psreadline_manifest["qualified"]["powershell_advisories"],
    );
    assert!(
        problems.is_empty(),
        "the register does not hold its figures:\n{}",
        problems.join("\n")
    );

    // Every pin the register names is the pin the builder uses.
    for row in &pins {
        let [package, _upstream, revision, source, digest, watched] = row.as_slice() else {
            panic!("a pin row has {} cells", row.len());
        };
        assert!(
            !watched.is_empty(),
            "{package} names no source of advisories"
        );
        let manifest_path = repository_root().join(format!("shells/{package}/manifest.json"));
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("a manifest"))
                .expect("the manifest decodes");
        if package == "psreadline" {
            // This package fetches nothing: what it pins is the range it was qualified against.
            let qualified = &manifest["qualified"];
            for version in [
                qualified["psreadline_from"].as_str().unwrap_or_default(),
                qualified["psreadline_before"].as_str().unwrap_or_default(),
            ] {
                assert!(
                    revision.contains(version.trim_end_matches(".0")) || revision.contains(version),
                    "the register's range for psreadline does not carry {version}"
                );
            }
            continue;
        }
        let upstream = &manifest["upstream"];
        assert_eq!(
            revision,
            upstream["revision"].as_str().unwrap_or_default(),
            "the register and {package}'s manifest name different revisions"
        );
        assert_eq!(
            source,
            upstream["url"].as_str().unwrap_or_default(),
            "the register and {package}'s manifest name different sources"
        );
        assert_eq!(
            digest,
            upstream["sha256"].as_str().unwrap_or_default(),
            "the register and {package}'s manifest name different archives"
        );
    }

    // Every package has been triaged, every row has a target date, and a row past its date that
    // has not been released says so rather than leaving a stale package as a silent default.
    let triage = register_rows(&body, "triage");
    assert!(!triage.is_empty(), "the triage record is empty");
    let now = today();
    for row in &triage {
        let [date, change, packages, assessment, target_release, status] = row.as_slice() else {
            panic!("a triage row has {} cells", row.len());
        };
        let _ = as_date(date);
        assert!(!change.is_empty() && assessment.split_whitespace().count() >= 8);
        assert!(
            ["released", "scheduled", "flagged", "not-affected"].contains(&status.as_str()),
            "{status:?} is not one of the statuses the register defines"
        );
        if status == "released" {
            // A package was published, so the record says which one: an identity is sixteen
            // hexadecimal characters, and a claim that names none is a claim with no evidence.
            assert!(
                assessment.split_whitespace().any(|word| {
                    let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
                    word.len() == 16 && word.chars().all(|c| c.is_ascii_hexdigit())
                }),
                "the triage row of {date} says a package was released and names no identity"
            );
        }
        let _ = as_date(target_release);
        for package in packages.split(", ") {
            assert!(
                pins.iter().any(|pin| pin[0] == package),
                "the triage record names {package}, which the register does not pin"
            );
        }
    }
    let late = scheduled_past_their_target(&triage, now);
    assert!(
        late.is_empty(),
        "a row is past its target release and still scheduled; a package that cannot meet its \
         target is flagged with its compatibility-mode choices:\n{}",
        late.join("\n")
    );
    for pin in &pins {
        assert!(
            triage
                .iter()
                .any(|row| row[2].split(", ").any(|package| package == pin[0])),
            "{} has never been triaged",
            pin[0]
        );
    }
    // A row that is flagged has to say what was chosen, and the choices have to be there to
    // choose from: a package past its target with nothing said is the silent stale default
    // section 7 rules out.
    for row in &triage {
        if row[5] == "flagged" {
            assert!(
                [
                    "keep the pinned package",
                    "native_compat",
                    "a different managed shell"
                ]
                .iter()
                .any(|choice| row[3].to_lowercase().contains(choice)),
                "the triage row of {} is flagged and names none of the choices",
                row[0]
            );
        }
    }
    for choice in [
        "Keep the pinned package",
        "native_compat",
        "Run a different managed shell",
    ] {
        assert!(
            body.contains(choice),
            "the register does not offer {choice:?} as a compatibility-mode choice"
        );
    }
}

/// KR-REQ-07.88: the register's figures are read, so a target that is too far from the upstream
/// release, a row that names no release date, a release the PowerShell pin row leaves out and an
/// advisory the package refuses that has no row each fail by name, and the committed register passes.
#[test]
fn the_register_check_reads_the_figures_it_states() {
    let register =
        std::fs::read_to_string(repository_root().join("docs/shell-integration/upstream.md"))
            .expect("the register is committed");
    let page = std::fs::read_to_string(repository_root().join("docs/releases/packages.md"))
        .expect("the release page is committed");
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repository_root().join("shells/psreadline/manifest.json"))
            .expect("the PowerShell manifest"),
    )
    .expect("the PowerShell manifest decodes");
    let advisories = manifest["qualified"]["powershell_advisories"].clone();

    assert_eq!(
        register_problems(&register, &page, &advisories),
        Vec::<String>::new(),
        "the committed register holds its figures"
    );

    // A target 30 days after the release it answers, in a row written after the record started.
    let late = register.replace(
        "| 2026-09-25 | not-affected |",
        "| 2026-10-11 | not-affected |",
    );
    assert_ne!(late, register, "the register has a row to move");
    let problems = register_problems(&late, &page, &advisories);
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("targets 30 days after the upstream release")),
        "a target 30 days after the release passed: {problems:?}"
    );

    // A row after the record started that names no release date.
    let undated = register.replace("; released 2026-09-11", "");
    assert_ne!(undated, register, "the register has a row to change");
    let problems = register_problems(&undated, &page, &advisories);
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("names no upstream release date")),
        "a row with no release date passed: {problems:?}"
    );

    // A first fixed release the PowerShell pin row leaves out.
    let unpinned = register.replace("7.4.20, 7.5.11 and 7.6.6", "7.4.20 and 7.6.6");
    assert_ne!(unpinned, register, "the register has a pin row to change");
    let problems = register_problems(&unpinned, &page, &advisories);
    assert!(
        problems.iter().any(|problem| problem.contains("7.5.11")),
        "a pin row without a first fixed release passed: {problems:?}"
    );

    // An advisory the package refuses that the triage record never assessed.
    let mut more = advisories.clone();
    more.as_array_mut()
        .expect("a list")
        .push(serde_json::json!({
            "id": "CVE-2099-00001",
            "url": "https://example.invalid/advisory",
            "first_fixed": { "7.6": "7.6.99" },
        }));
    let problems = register_problems(&register, &page, &more);
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("CVE-2099-00001") && problem.contains("no row")),
        "an advisory with no triage row passed: {problems:?}"
    );

    // The release page states another target than the register.
    let slower = page.replace(
        "within fourteen days of that release",
        "within twenty days of that release",
    );
    assert_ne!(slower, page, "the release page states the target");
    let problems = register_problems(&register, &slower, &advisories);
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("different targets")),
        "a page that states another target passed: {problems:?}"
    );
}

/// KR-REQ-07.88: each package built here was built from the pin the register names for it.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_packages_built_here_were_built_from_the_registers_pins() {
    let path = repository_root().join("docs/shell-integration/upstream.md");
    let body = std::fs::read_to_string(&path).expect("the register is committed");
    for row in &register_rows(&body, "pins") {
        let [package, _upstream, _revision, source, digest, _watched] = row.as_slice() else {
            panic!("a pin row has {} cells", row.len());
        };
        // This package fetches nothing, so there is no archive for a build of it to name.
        if package == "psreadline" {
            continue;
        }
        let manifest_path = repository_root().join(format!("shells/{package}/manifest.json"));
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("a manifest"))
                .expect("the manifest decodes");
        let upstream = &manifest["upstream"];
        let kind = match package.as_str() {
            "zsh" => ShellKind::Zsh,
            "bash" => ShellKind::Bash,
            "fish" => ShellKind::Fish,
            other => panic!("the register names a package called {other}"),
        };
        let installed = Package::built(kind);
        let record = &installed.record;
        assert_eq!(
            record["build"]["upstream"]["url"]
                .as_str()
                .unwrap_or_default(),
            source,
            "the {package} package installed here was built from another source"
        );
        assert_eq!(
            record["build"]["upstream"]["sha256"]
                .as_str()
                .unwrap_or_default(),
            digest,
            "the {package} package installed here was built from another archive"
        );
        assert_eq!(
            record["shell"]["upstream_version"]
                .as_str()
                .unwrap_or_default(),
            upstream["version"].as_str().unwrap_or_default(),
            "the {package} package installed here records another upstream version"
        );
        let declared: Vec<String> = manifest["patches"]
            .as_array()
            .expect("a patch list")
            .iter()
            .filter_map(|patch| patch["name"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            installed.patch_names(),
            declared,
            "the {package} package installed here records another patch set"
        );
        let modules: Vec<String> = record["shell"]["modules"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|module| module["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let expected: Vec<String> = manifest["modules"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|module| module.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            modules, expected,
            "the {package} package installed here records another module tree"
        );
    }
}

/// KR-REQ-07.88: no unqualified binary is hot-swapped into a session that is already running.
///
/// The installation is what a new session resolves its package from, and the product's own
/// resolver is what reads it. This makes an installation of its own out of two builds this host
/// really has — the directories are the real ones, so each package's own record and its own
/// binary are what a session starts — starts a session from the first, and then points the
/// installation at the second while that session is running. The resolver a new session would use
/// answers the second, and the session that is running is still executing the first.
#[test]
#[ignore = "needs this tree's built Zsh package and a second build of it; it runs with --include-ignored where both are built, as continuous integration's shell-packages job and scripts/e2e-fence.sh do"]
fn a_live_session_keeps_the_package_it_started_with() {
    in_each_locale(
        ShellKind::Zsh,
        "a_live_session_keeps_the_package_it_started_with",
        a_live_session_keeps_the_package_it_started_with_in_this_locale,
    );
}

/// The body of [`a_live_session_keeps_the_package_it_started_with`], for the locale it is run in.
fn a_live_session_keeps_the_package_it_started_with_in_this_locale() {
    let installed = Package::built(ShellKind::Zsh);
    let case = cases()
        .into_iter()
        .find(|case| case.id == "zsh-plain")
        .expect("the plain Zsh case is committed");
    // The plain case installs no customisation, so it resolves against an index with none in it,
    // and it runs whether or not any customisation has been fetched here.
    assert!(
        case.requires.is_empty(),
        "the plain Zsh case requires {:?}, and this check starts it with no customisation",
        case.requires
    );
    let index = StackIndex {
        platform: host_platform(),
        lock_sha256: String::new(),
        stacks: Vec::new(),
    };

    // Two installations of one package is what a person has after an update, so this needs two
    // builds. They cannot be made by copying one under another name: a package declares the build
    // it is, and a copy declares the original, which the handshake refuses as another build.
    let Some(older) = another_build(&installed) else {
        let reason = format!(
            "this host holds one build of the {} package, so there is no second one to install \
             over it; build one from different inputs, as scripts/e2e-fence.sh does",
            ShellKind::Zsh.as_str()
        );
        shellpkg::record("no-replacement-to-install.txt", &format!("{reason}\n"));
        panic!("this check cannot run here: {reason}");
    };
    assert_ne!(
        installed.identity, older.identity,
        "the two builds carry one identity between them"
    );
    assert_ne!(
        std::fs::read(&installed.executable).expect("a binary"),
        std::fs::read(&older.executable).expect("a binary"),
        "the two builds produced the same binary, so neither could be told from the other"
    );

    let root = tempfile::Builder::new()
        .prefix("kr-installation-")
        .tempdir()
        .expect("an installation root on the internal disk");
    let shell = root.path().join(ShellKind::Zsh.as_str());
    std::fs::create_dir_all(&shell).expect("an installation directory");
    for build in [&installed, &older] {
        let directory = build.directory();
        std::os::unix::fs::symlink(directory, shell.join(&build.identity))
            .expect("an installed build");
    }
    std::fs::write(shell.join("current"), &installed.identity).expect("the pointer");
    // The installation reaches each build through a directory of its own, so what the resolver
    // answers is compared as the kernel spells it rather than as this root writes it.
    assert_eq!(
        canonical(&resolved_executable(root.path())),
        canonical(&installed.executable)
    );

    let setup = CaseSetup::prepare(&case, &installed, &index);
    let mut session = Session::start_for(&installed, &case, &setup);
    session.first_prompt_within(STARTUP);
    settle(&mut session, Duration::from_millis(300), REPLY);
    // What the operating system says this process is executing, rather than what it was invoked
    // as: an invocation name can be anything, and the question is which image is running.
    assert_eq!(
        running_image(&mut session),
        canonical(&installed.executable),
        "the session did not start the build it was given"
    );

    // A newer package is installed while that session is running.
    std::fs::write(shell.join("current"), &older.identity).expect("the pointer");
    assert_eq!(
        canonical(&resolved_executable(root.path())),
        canonical(&older.executable),
        "a new session would still resolve the installation that was replaced"
    );
    assert_eq!(
        running_image(&mut session),
        canonical(&installed.executable),
        "the live session took up the build that replaced it"
    );

    // A session started now takes the installation the pointer names, and the package it starts
    // from is the product resolver's own answer rather than one this test chose.
    assert_eq!(
        canonical(&resolved_executable(root.path())),
        canonical(&older.executable)
    );
    let second = CaseSetup::prepare(&case, &older, &index);
    let mut next = Session::start_for(&older, &case, &second);
    next.first_prompt_within(STARTUP);
    settle(&mut next, Duration::from_millis(300), REPLY);
    assert_eq!(
        running_image(&mut next),
        canonical(&older.executable),
        "the session started after the update is running the build it replaced"
    );
    assert!(next.alive());
    assert!(session.alive());

    // A replacement that reads perfectly well and is not this package is refused rather than
    // launched: the record names a binary outside the package it is in.
    let intruder = shell.join("cccccccccccccccc");
    std::fs::create_dir_all(&intruder).expect("an installation directory");
    let mut record = installed.record.clone();
    record["identity"] = serde_json::Value::String("cccccccccccccccc".to_owned());
    record["shell"]["executable"] = serde_json::Value::String("/bin/zsh".to_owned());
    std::fs::write(
        intruder.join("kr-shell-identity.json"),
        serde_json::to_string_pretty(&record).expect("the record encodes"),
    )
    .expect("the record");
    std::fs::write(shell.join("current"), "cccccccccccccccc").expect("the pointer");
    assert!(
        offered(root.path(), ShellKind::Zsh).is_none(),
        "an installation that names a binary outside itself was offered anyway"
    );

    // And one whose record cannot be read at all.
    std::fs::write(intruder.join("kr-shell-identity.json"), "{").expect("the record");
    assert!(
        offered(root.path(), ShellKind::Zsh).is_none(),
        "an installation whose record cannot be read was offered anyway"
    );
    // An installation is read shell by shell, so a record that cannot be read refuses the shell it
    // belongs to and leaves the packages beside it alone. The Bash package is put into this same
    // installation to check that, rather than to say it.
    let beside = Package::built(ShellKind::Bash);
    let directory = beside.directory();
    let bash = root.path().join(ShellKind::Bash.as_str());
    std::fs::create_dir_all(&bash).expect("an installation directory");
    std::os::unix::fs::symlink(directory, bash.join(&beside.identity)).expect("an installed build");
    std::fs::write(bash.join("current"), &beside.identity).expect("the pointer");
    assert_eq!(
        offered(root.path(), ShellKind::Bash)
            .as_deref()
            .and_then(canonical),
        canonical(&beside.executable),
        "a Zsh record that cannot be read took the Bash package beside it with it"
    );
}

/// KR-REQ-07.87, KR-REQ-07.88: a package binds into the editor it was qualified against, and says
/// so about any other.
/// KR-REQ-07.85, the part about the qualified PSReadLine: a PowerShell package is bound to the
/// PSReadLine it was qualified with, and one whose record names another module directory or
/// another version is refused as not the qualified editor, while the same directory reached by
/// another path is the editor it was qualified against.
///
/// The PowerShell package builds no editor. It binds into the PSReadLine the person installed, so
/// what makes its qualification true of a running session is that editor being the one the
/// qualification ran against. A supported version range does not say that: two installations can
/// both be inside one range, and only one of them was qualified. The package records which one,
/// and this drives that record against the module itself.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn the_package_binds_into_the_editor_it_was_qualified_against() {
    let package = Package::built(ShellKind::PowerShell);
    let directory = package.directory().to_owned();

    // A copy of the package, because what is driven here is its own record and the installed one
    // is what every other case in this run qualifies against.
    let root = tempfile::Builder::new()
        .prefix("kr-qualified-editor-")
        .tempdir()
        .expect("a root on the internal disk");
    let copy = root.path().join("package");
    let copied = std::process::Command::new("cp")
        .arg("-R")
        .arg(&directory)
        .arg(&copy)
        .status()
        .expect("a copy of the package");
    assert!(copied.success(), "the package did not copy");
    let record_path = copy.join("kr-shell-identity.json");
    let published: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&record_path).expect("the record"))
            .expect("the record reads");
    let qualified = published["qualified"].clone();
    assert!(
        qualified["psreadline_module_base"].is_string(),
        "the package published no editor to be qualified against: {published}"
    );

    assert_eq!(
        refusal(&package, &copy),
        "",
        "the package refused the editor it was qualified against"
    );

    // The same version somewhere else: an editor a person moved, or a second installation of it,
    // is not the one this package was qualified against.
    let mut elsewhere = published.clone();
    elsewhere["qualified"]["psreadline_module_base"] = serde_json::Value::String(format!(
        "{}-elsewhere",
        qualified["psreadline_module_base"]
            .as_str()
            .expect("the published module base")
    ));
    write_record(&record_path, &elsewhere);
    assert_eq!(
        refusal(&package, &copy),
        "psreadline_not_the_qualified_editor",
        "a package bound into an editor it was never qualified against"
    );

    // And the same place at another version, which is what an update to the editor leaves behind.
    let mut updated = published.clone();
    updated["qualified"]["psreadline_found"] = serde_json::Value::String("0.0.1".to_owned());
    write_record(&record_path, &updated);
    assert_eq!(
        refusal(&package, &copy),
        "psreadline_not_the_qualified_editor",
        "a package bound into an editor whose version it never qualified"
    );

    // A directory that is not the qualified editor, refused for being another directory rather
    // than for how its name is spelt: this one exists and reads perfectly well.
    let base = qualified["psreadline_module_base"]
        .as_str()
        .expect("the published module base");
    let another = root.path().join("another-editor");
    std::fs::create_dir_all(&another).expect("a directory that is not the qualified editor");
    let mut other_directory = published.clone();
    other_directory["qualified"]["psreadline_module_base"] =
        serde_json::Value::String(another.display().to_string());
    write_record(&record_path, &other_directory);
    assert_eq!(
        refusal(&package, &copy),
        "psreadline_not_the_qualified_editor",
        "a package bound into a directory that is not the editor it was qualified against"
    );

    // A name whose case is turned over is another directory on a filesystem that keeps both, and
    // another spelling of one directory on a filesystem that does not. Which of the two this host
    // has is the filesystem's answer rather than this test's, so it is asked, and the package has
    // to say what it says: refusing a spelling of the very directory the package is holding would
    // refuse the installation itself.
    let flipped = flip_case(base);
    let one_and_the_same = one_directory(&flipped, base);
    let mut spelled = published.clone();
    spelled["qualified"]["psreadline_module_base"] = serde_json::Value::String(flipped.clone());
    write_record(&record_path, &spelled);
    assert_eq!(
        refusal(&package, &copy),
        if one_and_the_same {
            ""
        } else {
            "psreadline_not_the_qualified_editor"
        },
        "this filesystem makes {flipped} and {base} {}, and the package said otherwise",
        if one_and_the_same {
            "one directory"
        } else {
            "two directories"
        }
    );

    // One directory reached by two paths is one editor, whether the link is the last name in the
    // path or one of the directories above it. Both are how a module search path reaches an
    // installed editor, and refusing either would refuse the installation this package holds.
    let through = root.path().join("through-a-link");
    std::os::unix::fs::symlink(base, &through).expect("a link to the qualified editor");
    let mut linked = published.clone();
    linked["qualified"]["psreadline_module_base"] =
        serde_json::Value::String(through.display().to_string());
    write_record(&record_path, &linked);
    assert_eq!(
        refusal(&package, &copy),
        "",
        "the package refused the editor it was qualified against, reached through a link"
    );
    let editor = std::path::Path::new(base);
    let above = root.path().join("through-a-parent");
    std::os::unix::fs::symlink(
        editor
            .parent()
            .expect("the editor's own directory has a parent"),
        &above,
    )
    .expect("a link to the directory the qualified editor is in");
    let mut linked_above = published.clone();
    linked_above["qualified"]["psreadline_module_base"] = serde_json::Value::String(
        above
            .join(editor.file_name().expect("the editor's own name"))
            .display()
            .to_string(),
    );
    write_record(&record_path, &linked_above);
    assert_eq!(
        refusal(&package, &copy),
        "",
        "the package refused the editor it was qualified against, reached through a link above it"
    );

    // A record that names no editor decides nothing, whether it holds no qualification at all,
    // one that is empty, or one that is missing either half of the answer.
    let mut silent = published.clone();
    silent
        .as_object_mut()
        .expect("the record is an object")
        .remove("qualified");
    write_record(&record_path, &silent);
    assert_eq!(
        refusal(&package, &copy),
        "package_qualification_unreadable",
        "a package that says nothing about its editor bound into one anyway"
    );
    let mut empty = published.clone();
    empty["qualified"] = serde_json::json!({});
    write_record(&record_path, &empty);
    assert_eq!(
        refusal(&package, &copy),
        "package_qualification_unreadable",
        "a package whose qualification holds nothing bound into an editor anyway"
    );
    let mut half = published.clone();
    half["qualified"] = serde_json::json!({ "psreadline_module_base": base });
    write_record(&record_path, &half);
    assert_eq!(
        refusal(&package, &copy),
        "package_qualification_unreadable",
        "a package that named no version bound into an editor anyway"
    );
    std::fs::write(&record_path, "{").expect("the record");
    assert_eq!(
        refusal(&package, &copy),
        "package_qualification_unreadable",
        "a package whose record cannot be read bound into an editor anyway"
    );
}

/// KR-REQ-07.88, KR-REQ-07.85: a PowerShell release that a published advisory affects is named and
/// refused, with the first fixed release of its series, and a release at or above it is not.
///
/// The package qualifies the editor against the PowerShell the person runs, and it is not the
/// package's to update that host. What it can do is refuse to bind into one that an advisory
/// names. The module's own list of advisories is asked about the releases around each series'
/// first fixed release, including a pre-release of it and a series the advisory does not list, and
/// the list the package publishes in its record is the one the manifest holds. A preview of a series
/// the advisory does not list passes whether it was released before the fix or after it, so the
/// first and the last preview that came before the fixed releases are in the table with the one
/// that came after.
#[test]
#[ignore = "drives this tree's qualified PSReadLine package; it runs with --include-ignored where the packages are built and qualified, as continuous integration's shell-packages job does"]
fn a_powershell_release_an_advisory_affects_is_named_and_refused() {
    let package = Package::built(ShellKind::PowerShell);
    let directory = package.directory().to_owned();

    // Release, then the advisory and the first fixed release it names, or nothing.
    let table: [(&str, Option<(&str, &str)>); 13] = [
        ("7.4.19", Some(("CVE-2026-62801", "7.4.20"))),
        ("7.4.20", None),
        ("7.4.20-preview.1", Some(("CVE-2026-62801", "7.4.20"))),
        ("7.5.10", Some(("CVE-2026-62801", "7.5.11"))),
        ("7.5.11", None),
        ("7.6.5", Some(("CVE-2026-62801", "7.6.6"))),
        ("7.6.6", None),
        ("7.6.6-rc.1", Some(("CVE-2026-62801", "7.6.6"))),
        ("7.6.10", None),
        ("7.7.0-preview.1", None),
        ("7.7.0-preview.4", None),
        ("7.7.0-preview.5", None),
        ("8.0.0", None),
    ];
    let versions = table
        .iter()
        .map(|(version, _)| format!("'{version}'"))
        .collect::<Vec<_>>()
        .join(",");
    let module = directory
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module '{module}'; \
         & (Get-Module KalaReach.ShellBridge) {{ foreach ($v in @({versions})) {{ \
           $r = Test-KrPowerShellRelease ([System.Management.Automation.SemanticVersion]$v); \
           if ($r) {{ Write-Output \"kr-release=[$v|$($r.Id)|$($r.FirstFixed)]\" }} \
           else {{ Write-Output \"kr-release=[$v||]\" }} }} }}"
    );
    let asked = package.ask(&script);
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    for (version, expected) in table {
        let prefix = format!("kr-release=[{version}|");
        let line = said
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| {
                panic!(
                    "the module said nothing of {version}:\n{said}\n{}",
                    String::from_utf8_lossy(&asked.stderr)
                )
            });
        let found = line
            .trim_start_matches(&prefix)
            .trim_end_matches(']')
            .to_owned();
        let wanted = expected.map_or_else(
            || "|".to_owned(),
            |(advisory, fixed)| format!("{advisory}|{fixed}"),
        );
        assert_eq!(
            found, wanted,
            "PowerShell {version}: the advisory and the first fixed release the module names"
        );
    }

    // The .NET runtime, on a platform, and the advisory and the first fixed runtime it names, or
    // nothing. A runtime is judged whatever PowerShell release carries it, so a preview built on
    // .NET 11 and a framework-dependent host on an old shared runtime are named as well.
    type RuntimeCase = (
        &'static str,
        &'static str,
        Option<(&'static str, &'static str)>,
    );
    let runtimes: [RuntimeCase; 15] = [
        ("8.0.31", "linux", Some(("CVE-2026-96225", "8.0.32"))),
        ("8.0.32", "linux", None),
        ("9.0.20", "macos", Some(("CVE-2026-96225", "9.0.21"))),
        ("9.0.21", "macos", None),
        ("10.0.12", "linux", Some(("CVE-2026-96225", "10.0.13"))),
        ("10.0.13", "linux", None),
        ("10.0.14", "macos", None),
        (
            "11.0.0-rc.1.26425.128",
            "linux",
            Some(("CVE-2026-96225", "11.0.0-rc.2")),
        ),
        ("11.0.0-rc.2", "linux", None),
        ("11.0.0", "macos", None),
        ("8.0.31", "windows", None),
        ("10.0.12", "windows", None),
        ("6.0.36", "linux", None),
        ("12.0.0-preview.1", "linux", None),
        ("8.0.0", "macos", Some(("CVE-2026-96225", "8.0.32"))),
    ];
    let pairs = runtimes
        .iter()
        .map(|(runtime, platform, _)| format!("@('{runtime}','{platform}')"))
        .collect::<Vec<_>>()
        .join(",");
    let described = [
        (".NET 10.0.13", "10.0.13"),
        (".NET 11.0.0-rc.1.26425.128", "11.0.0-rc.1.26425.128"),
        (".NET Framework 4.8", ""),
        ("", ""),
    ];
    let texts = described
        .iter()
        .map(|(text, _)| format!("'{text}'"))
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module '{module}'; \
         & (Get-Module KalaReach.ShellBridge) {{ \
           foreach ($p in @({pairs})) {{ \
             $r = Test-KrRuntimeRelease ([System.Management.Automation.SemanticVersion]$p[0]) $p[1]; \
             if ($r) {{ Write-Output \"kr-runtime=[$($p[0])|$($p[1])|$($r.Id)|$($r.FirstFixed)]\" }} \
             else {{ Write-Output \"kr-runtime=[$($p[0])|$($p[1])||]\" }} }}; \
           foreach ($t in @({texts})) {{ \
             Write-Output \"kr-described=[$t|$(ConvertFrom-KrFrameworkDescription $t)]\" }}; \
           Write-Output \"kr-judged=[$((Test-KrQualifiedEditor).Reason)]\"; \
           function Read-KrFrame {{ [byte[]](255,255,255) }}; \
           try {{ Write-Output \"kr-handshake=[$(Wait-KrHandshake)]\" }} \
           catch {{ Write-Output \"kr-handshake=[error: $($_.Exception.Message)]\" }}; \
           function Get-KrFrameworkDescription {{ '.NET Framework 4.8' }}; \
           Write-Output \"kr-unreadable=[$((Test-KrQualifiedEditor).Reason)]\" }}"
    );
    let asked = package.ask(&script);
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    for (runtime, platform, expected) in runtimes {
        let prefix = format!("kr-runtime=[{runtime}|{platform}|");
        let line = said
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| {
                panic!(
                    "the module said nothing of .NET {runtime} on {platform}:\n{said}\n{}",
                    String::from_utf8_lossy(&asked.stderr)
                )
            });
        let found = line.trim_start_matches(&prefix).trim_end_matches(']');
        let wanted = expected.map_or_else(
            || "|".to_owned(),
            |(advisory, fixed)| format!("{advisory}|{fixed}"),
        );
        assert_eq!(
            found, wanted,
            ".NET {runtime} on {platform}: the advisory and the first fixed runtime the module names"
        );
    }
    for (text, version) in described {
        assert!(
            said.lines()
                .any(|line| line == format!("kr-described=[{text}|{version}]")),
            "the module read {text:?} as something other than {version:?}:\n{said}"
        );
    }

    // A runtime that describes itself in words the module cannot read is refused on the platforms an
    // advisory lists, and this run's own runtime, read, is not refused for it.
    let reason = |label: &str| -> String {
        let prefix = format!("{label}=[");
        said.lines()
            .find_map(|line| {
                line.strip_prefix(&prefix)
                    .and_then(|rest| rest.strip_suffix(']'))
            })
            .unwrap_or_else(|| panic!("the module said nothing for {label}:\n{said}"))
            .to_owned()
    };
    assert_eq!(
        reason("kr-unreadable"),
        "powershell_runtime_unreadable",
        "a runtime the module cannot read passed on a platform an advisory lists"
    );
    assert_ne!(
        reason("kr-judged"),
        "powershell_runtime_unreadable",
        "the runtime this run has was refused as unreadable"
    );

    // An answer that does not decode ends the handshake with a plain no, not with an error that the
    // host would show the person.
    assert_eq!(
        reason("kr-handshake"),
        "False",
        "the handshake over an answer that does not decode"
    );

    // The list the package publishes is the one the manifest pins.
    let record: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(directory.join("kr-shell-identity.json")).expect("the record"),
    )
    .expect("the record reads");
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repository_root().join("shells/psreadline/manifest.json"))
            .expect("the manifest"),
    )
    .expect("the manifest reads");
    assert!(
        manifest["qualified"]["powershell_advisories"]
            .as_array()
            .is_some_and(|list| !list.is_empty()),
        "the manifest names no advisory the package refuses"
    );
    assert_eq!(
        record["qualified"]["powershell_advisories"],
        manifest["qualified"]["powershell_advisories"],
        "the module and the manifest name different advisories"
    );

    // The host this run has is at or above every bound, so the package binds into it.
    assert_eq!(
        refusal(&package, &directory),
        "",
        "the package refused the PowerShell this run qualified it against"
    );
}

/// The same path with the case of its letters turned over, which is another directory wherever the
/// filesystem keeps one and another spelling wherever it does not.
fn flip_case(path: &str) -> String {
    path.chars()
        .map(|character| {
            if character.is_uppercase() {
                character.to_lowercase().to_string()
            } else {
                character.to_uppercase().to_string()
            }
        })
        .collect()
}

/// Whether two paths name one directory, as the filesystem this test runs on answers it.
///
/// The device and the inode, which is the same question the package asks and the only thing that
/// tells a second directory from a second spelling of one.
fn one_directory(left: &str, right: &str) -> bool {
    use std::os::unix::fs::MetadataExt;

    match (std::fs::metadata(left), std::fs::metadata(right)) {
        (Ok(one), Ok(other)) => one.dev() == other.dev() && one.ino() == other.ino(),
        _ => false,
    }
}

/// Writes one package record back the way a package holds it.
fn write_record(path: &std::path::Path, record: &serde_json::Value) {
    std::fs::write(
        path,
        serde_json::to_string_pretty(record).expect("the record encodes"),
    )
    .expect("the record");
}

/// What the module at `package_root` says about the editor in a host this package starts, as the
/// name of its refusal, or nothing when it accepts that editor.
fn refusal(package: &Package, package_root: &std::path::Path) -> String {
    let module = package_root
        .join("modules/KalaReach.ShellBridge/KalaReach.ShellBridge.psd1")
        .display()
        .to_string();
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Import-Module '{module}'; \
         $answer = & (Get-Module KalaReach.ShellBridge) {{ Test-KrQualifiedEditor }}; \
         Write-Output \"kr-editor=[$($answer.Reason)]\""
    );
    // The package's own launch, which is how a session starts this host: the runtime location the
    // host needs is the record's to give, not this test's to guess. Nothing of a session's is in
    // this environment, so the module answers the question and attempts no handshake.
    let asked = package
        .command()
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env_remove("KR_SHELL_BRIDGE")
        .env_remove("KR_SHELL_BRIDGE_SECRET")
        .env_remove("KR_SESSION")
        .output()
        .expect("the package's host runs");
    let said = String::from_utf8_lossy(&asked.stdout).into_owned();
    let told = String::from_utf8_lossy(&asked.stderr);
    let start = said
        .find("kr-editor=[")
        .unwrap_or_else(|| panic!("the module answered nothing:\n{said}\n{told}"))
        + "kr-editor=[".len();
    let end = said[start..]
        .find(']')
        .unwrap_or_else(|| panic!("the module's answer did not end:\n{said}"))
        + start;
    said[start..end].to_owned()
}

/// The package of one shell this installation offers a new session, where it offers one.
fn offered(root: &std::path::Path, kind: ShellKind) -> Option<std::path::PathBuf> {
    kr_shell_integration::host::package::PackageSet::discover(root)
        .ok()?
        .get(kind)
        .map(kr_shell_integration::host::package::ShellPackage::executable)
}

/// What the product's own resolver would launch for a new session at this installation.
fn resolved_executable(root: &std::path::Path) -> std::path::PathBuf {
    kr_shell_integration::host::package::PackageSet::discover(root)
        .expect("the installation reads")
        .get(ShellKind::Zsh)
        .expect("the installation holds a Zsh package")
        .executable()
}

/// Another identity of the same package this host has built before, where it has one.
///
/// The build keeps every identity it produces, so a machine that has rebuilt the package from
/// different inputs has two real builds of it. A host with one build has one, and the test that
/// uses this says so rather than copying the same bytes twice and calling them two packages.
fn another_build(current: &Package) -> Option<Package> {
    let root = current.directory().parent()?;
    let mut others: Vec<std::path::PathBuf> = std::fs::read_dir(root)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_dir()
                && path.join("kr-shell-identity.json").is_file()
                && path.file_name().map(std::ffi::OsStr::to_os_string)
                    != std::path::Path::new(&current.identity)
                        .file_name()
                        .map(std::ffi::OsStr::to_os_string)
        })
        .collect();
    others.sort();
    let chosen = others.into_iter().next_back()?;
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(chosen.join("kr-shell-identity.json")).ok()?)
            .ok()?;
    let executable = std::path::PathBuf::from(record["shell"]["executable"].as_str()?);
    if !executable.exists() {
        return None;
    }
    Some(Package {
        kind: current.kind,
        identity: chosen.file_name()?.to_string_lossy().into_owned(),
        executable,
        startup_entry: chosen
            .join("startup")
            .join(current.startup_entry.file_name()?),
        module_directory: chosen.join("modules"),
        record,
    })
}

/// A path as the kernel spells it, so a directory reached through a link compares equal.
fn canonical(path: &std::path::Path) -> Option<std::path::PathBuf> {
    Some(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
}

/// The image a session's shell is actually executing, as the kernel reports it.
///
/// Not what it was invoked as: a process can be started with any name in its argument vector, and
/// the question here is which file is executing. Each platform is asked the question it answers
/// exactly — the link the kernel keeps beside the process, or the call that reads its path.
#[cfg(target_os = "linux")]
fn running_image(session: &mut Session) -> Option<std::path::PathBuf> {
    let pid = session.child_pid()?;
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|path| canonical(&path))
}

#[cfg(target_os = "macos")]
fn running_image(session: &mut Session) -> Option<std::path::PathBuf> {
    // The open-file listing names the text file a process is executing. `ps` answers with the
    // first word of the argument vector instead, which a process chooses for itself, so a
    // different binary started under the expected name would satisfy it.
    let pid = session.child_pid()?;
    let listed = std::process::Command::new("lsof")
        .args(["-p", &pid.to_string(), "-a", "-d", "txt", "-Fn"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .find(|path| !path.starts_with("/usr/lib/"))
        .and_then(|path| canonical(std::path::Path::new(path)))
}

// ---------------------------------------------------------------------------------------------
// The worker's own race rules, on a clock this suite moves.
//
// The cases above drive a real reader in a real terminal. These drive the other half: the machine
// the worker runs, which decides what a hold releases, in what order, and what a caller is told.
// `FenceMachine::apply` takes the moment as an argument, so a deadline is reached by naming it
// rather than by waiting for it, and a rule that depends on 250 ms passing is checked without a
// test that is slower than the rule it is about.
// ---------------------------------------------------------------------------------------------

use kr_protocol::root::{
    CwdRevision, EditorBufferRevision, EditorKeymap, EditorLeaveReason, EditorState,
    KeyQueueSnapshot, PendingReaderInput, PromptGeneration, QueueDrainReport, ReaderContext,
    ReaderRevision, RootEditorEnterParams, RootEditorLeaveParams, ShellLaunchParams,
};
use kr_shell_integration::contract::events::ReaderIdle;
use kr_shell_integration::contract::fence::{
    ActionShape, ContinuousMs, EditorEntered, FenceMachine, InputArrived, InputRef,
    LaunchRequested, LeaseView, ReaderIdled, Stimulus,
};

fn race_session() -> kr_protocol::ids::SessionId {
    kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes([0x63; 16]))
}

fn race_process() -> kr_protocol::identity::ProcessStartIdentity {
    kr_protocol::identity::ProcessStartIdentity::new(
        4242,
        kr_protocol::identity::ProcessStartSource::LinuxProcStat,
        99,
    )
}

fn empty_reader(revision: u64) -> EditorState {
    EditorState {
        buffer_revision: EditorBufferRevision::new(revision),
        buffer_empty: true,
        keymap: EditorKeymap::Emacs,
        pending: PendingReaderInput::NONE,
    }
}

fn at(milliseconds: u64) -> ContinuousMs {
    ContinuousMs::new(milliseconds)
}

fn entered(prompt: u64, revision: u64, candidate: u8) -> Stimulus {
    Stimulus::EditorEntered(EditorEntered {
        params: RootEditorEnterParams {
            session_id: race_session(),
            root_process: race_process(),
            prompt_generation: PromptGeneration::new(prompt),
            reader_revision: ReaderRevision::new(revision),
            reader_context: ReaderContext::Primary,
            editor: empty_reader(1),
            cwd_revision: CwdRevision::new(2),
        },
        candidate_fence: shellpkg::fence_id(candidate),
    })
}

fn arrived(label: &str, bytes: u64) -> Stimulus {
    arrived_under(label, bytes, 1)
}

/// A batch from the attachment that holds one epoch of the lease.
fn arrived_under(label: &str, bytes: u64, epoch: u64) -> Stimulus {
    Stimulus::InputArrived(InputArrived {
        input: InputRef::new(label),
        attachment_id: shellpkg::attachment_id(u8::try_from(epoch).expect("a small epoch")),
        epoch: shellpkg::epoch(epoch),
        bytes: kr_protocol::scalars::U64::new(bytes),
    })
}

fn acknowledged(candidate: u8, prompt: u64, revision: u64, queues: QueueDrainReport) -> Stimulus {
    Stimulus::FenceAcknowledged(kr_protocol::root::FenceAcknowledgement {
        fence_id: shellpkg::fence_id(candidate),
        reader_context: ReaderContext::Primary,
        prompt_generation: PromptGeneration::new(prompt),
        reader_revision: ReaderRevision::new(revision),
        queues,
        snapshot: KeyQueueSnapshot::drained(),
        editor: empty_reader(1),
        cwd_revision: CwdRevision::new(2),
    })
}

fn idled(prompt: u64, revision: u64, candidate: u8) -> Stimulus {
    Stimulus::ReaderIdled(ReaderIdled {
        idle: ReaderIdle {
            session_id: race_session(),
            prompt_generation: PromptGeneration::new(prompt),
            reader_revision: ReaderRevision::new(revision),
            reader_context: ReaderContext::Primary,
            snapshot: KeyQueueSnapshot::drained(),
            editor: empty_reader(1),
            cwd_revision: CwdRevision::new(2),
        },
        candidate_fence: shellpkg::fence_id(candidate),
    })
}

/// One report of the reader's, as a package sends it at a key boundary or as it enters its read.
fn reported(prompt: u64, revision: u64, empty: bool, queued: u64, pending: u64) -> ReaderIdle {
    ReaderIdle {
        session_id: race_session(),
        prompt_generation: PromptGeneration::new(prompt),
        reader_revision: ReaderRevision::new(prompt),
        reader_context: ReaderContext::Primary,
        snapshot: KeyQueueSnapshot {
            keys: kr_protocol::scalars::Bytes::new(Vec::new()),
            pending_bytes: kr_protocol::scalars::U64::new(pending),
            queued_keys: kr_protocol::scalars::U64::new(queued),
        },
        editor: EditorState {
            buffer_revision: EditorBufferRevision::new(revision),
            buffer_empty: empty,
            keymap: EditorKeymap::Emacs,
            pending: PendingReaderInput::NONE,
        },
        cwd_revision: CwdRevision::new(2),
    }
}

/// Which reader a made-up report is from: the lifecycle count, the prompt, the revision and the
/// context, which together are what the rule compares.
#[derive(Clone, Copy)]
struct Who {
    lifetime: u64,
    prompt: u64,
    reader: u64,
    context: ReaderContext,
}

/// The reader every report in the test below is compared against.
fn probe_reader() -> Who {
    Who {
        lifetime: 4,
        prompt: 7,
        reader: 2,
        context: ReaderContext::Primary,
    }
}

/// One report as a session holds it: what the reader said, and which reader said it.
fn report(
    who: Who,
    revision: u64,
    empty: bool,
    queued: u64,
    pending: u64,
) -> shellpkg::ReaderReport {
    let mut idle = reported(who.prompt, revision, empty, queued, pending);
    idle.reader_revision = kr_protocol::root::ReaderRevision::new(who.reader);
    idle.reader_context = who.context;
    let mark = shellpkg::ReaderMark::of(&idle, who.lifetime);
    shellpkg::ReaderReport { mark, idle }
}

/// KR-REQ-07.87: a key is offered only after the reader says it is inside the read it is meant for.
///
/// Every report here is one a package really sends, put to the rule directly rather than waited
/// for from a shell. The one this exists for is the report a reader sends as it enters: it goes
/// out before the editor takes the terminal, it carries an empty line and empty queues, and it
/// belongs to a prompt this session has not probed. Read as readiness it offers the chord to an
/// editor that is not reading, which is the failure this qualification kept meeting under load.
/// The rule's answer to it is another probe at that prompt, never a longer wait at the old one.
///
/// The three after it are the same failure wearing the numbers of the probe's own reader: a reader
/// that left and one that came back in its place both report the prompt the probe was drawn at,
/// and a nested reader of the shell's own reports the primary reader's prompt as well. None of
/// them is the reader the probe found, and the rule says so by comparing the whole identity.
#[test]
fn a_report_the_probe_did_not_produce_never_says_the_reader_is_reading() {
    let probe = report(probe_reader(), 40, false, 0, 0).mark;

    // The report a reader sends as it enters the prompt after the probe's. It looks exactly like
    // readiness and proves none of it.
    assert_eq!(
        shellpkg::readiness_of(
            &probe,
            &report(
                Who {
                    lifetime: 4,
                    prompt: 8,
                    reader: 2,
                    context: ReaderContext::Primary
                },
                41,
                true,
                0,
                0
            )
        ),
        shellpkg::ReadinessStep::Moved,
        "a later prompt's first report was taken for the probe's reader being ready"
    );
    // A reader that entered or left since the probe. Everything it says about itself matches, and
    // it is still not the reader the probe was drawn at.
    assert_eq!(
        shellpkg::readiness_of(
            &probe,
            &report(
                Who {
                    lifetime: 5,
                    prompt: 7,
                    reader: 2,
                    context: ReaderContext::Primary
                },
                41,
                true,
                0,
                0
            )
        ),
        shellpkg::ReadinessStep::Moved,
        "a report from the other side of a reader coming or going was taken for readiness"
    );
    // A reader that replaced the probe's at the same prompt, under its own revision.
    assert_eq!(
        shellpkg::readiness_of(
            &probe,
            &report(
                Who {
                    lifetime: 4,
                    prompt: 7,
                    reader: 3,
                    context: ReaderContext::Primary
                },
                41,
                true,
                0,
                0
            )
        ),
        shellpkg::ReadinessStep::Moved,
        "a replacement reader at the probe's prompt was taken for the probe's own"
    );
    // A nested reader of the shell's own, which runs at the primary reader's prompt.
    assert_eq!(
        shellpkg::readiness_of(
            &probe,
            &report(
                Who {
                    lifetime: 4,
                    prompt: 7,
                    reader: 2,
                    context: ReaderContext::ReadBuiltin
                },
                41,
                true,
                0,
                0
            )
        ),
        shellpkg::ReadinessStep::Moved,
        "a nested reader's report was taken for the primary reader's"
    );
    // A prompt before the probe's, whatever it says about itself.
    assert_eq!(
        shellpkg::readiness_of(
            &probe,
            &report(
                Who {
                    lifetime: 4,
                    prompt: 6,
                    reader: 2,
                    context: ReaderContext::Primary
                },
                99,
                true,
                0,
                0
            )
        ),
        shellpkg::ReadinessStep::Behind
    );
    // The probe's own report, and one from before it at the same prompt.
    assert_eq!(
        shellpkg::readiness_of(&probe, &report(probe_reader(), 40, true, 0, 0)),
        shellpkg::ReadinessStep::Behind
    );
    assert_eq!(
        shellpkg::readiness_of(&probe, &report(probe_reader(), 39, true, 0, 0)),
        shellpkg::ReadinessStep::Behind
    );
    // At the probe's own prompt and after it, with the line or a queue still holding something.
    for (empty, queued, pending) in [(false, 0, 0), (true, 1, 0), (true, 0, 3)] {
        assert_eq!(
            shellpkg::readiness_of(&probe, &report(probe_reader(), 41, empty, queued, pending)),
            shellpkg::ReadinessStep::Busy,
            "a reader still holding something was called ready"
        );
    }
    // A reader still inside an operation of the person's is not at rest either, whatever its
    // queues say.
    let mut mid_operation = report(probe_reader(), 41, true, 0, 0);
    mid_operation.idle.editor.pending.multikey_sequence = true;
    mid_operation.mark.pending.multikey_sequence = true;
    assert_eq!(
        shellpkg::readiness_of(&probe, &mid_operation),
        shellpkg::ReadinessStep::Busy,
        "a reader waiting inside a sequence of the person's was called ready"
    );
    // The one report that says it: the clear ran, at the prompt the probe was drawn at, by the
    // reader that proved it was inside its read.
    assert_eq!(
        shellpkg::readiness_of(&probe, &report(probe_reader(), 41, true, 0, 0)),
        shellpkg::ReadinessStep::Ready
    );
}

/// KR-REQ-07.87: a marker the submitted line could draw by itself never says a command ran.
///
/// This is the rule the checked command API is built on, put to it directly. Every shell here
/// echoes the line typed at it and every one of these editors redraws that line as it is edited,
/// so a marker spelled out in the line is on the screen whether the command ran or not — and a
/// redraw can put the end of one copy of the line against the start of the next, which is a marker
/// the line does not contain and can still produce. A line submitted in two pieces is one line to
/// the terminal, so both pieces are what the rule is put.
#[test]
fn a_marker_the_typed_line_could_draw_is_refused_before_anything_waits_for_it() {
    // Spelled out in the line: the echo alone satisfies it.
    assert!(shellpkg::the_echo_could_draw(
        "[[ -o ignoreeof ]] && echo kr-ignoreeof=on",
        "kr-ignoreeof=on"
    ));
    // Not in the line, but in the join where the editor drew the line a second time.
    assert!(shellpkg::the_echo_could_draw("printf kr-", "kr-printf"));
    // An empty marker matches everything, so waiting for one is waiting for nothing.
    assert!(shellpkg::the_echo_could_draw("printf x", ""));
    // Submitted in two pieces, spelled out across the join between them: one line to the terminal.
    let (first, rest) = ("echo kr-ignoreeof", "=on");
    assert!(shellpkg::the_echo_could_draw(
        &format!("{first}{rest}"),
        "kr-ignoreeof=on"
    ));
    // The same two pieces put to the rule one at a time would pass, which is why they never are.
    assert!(!shellpkg::the_echo_could_draw(rest, "kr-ignoreeof=on"));

    // What a check may wait for: a word the shell puts together as it runs, out of pieces that are
    // in the line and a word that is not.
    for kind in [
        ShellKind::Zsh,
        ShellKind::Bash,
        ShellKind::Fish,
        ShellKind::PowerShell,
    ] {
        let command = shellpkg::print_assembled(kind, "kr-answering");
        assert!(
            !shellpkg::the_echo_could_draw(&command, "kr-answering"),
            "{kind:?} assembles its marker in a way the echo can draw: {command}"
        );
    }
    // And the arithmetic line, whose answer the shell works out and neither half of the typing
    // contains.
    for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        let line = shellpkg::dialect(kind).arithmetic;
        assert!(
            !shellpkg::the_echo_could_draw(&format!("{}{}", line.0, line.1), line.2),
            "{kind:?} spells its own answer out"
        );
    }
}

/// A fence answer from a reader that is holding what the three arguments say it is holding.
fn answered_with(
    macro_pending: bool,
    macro_drained: bool,
    queued_keys: u64,
) -> kr_protocol::root::FenceAcknowledgement {
    kr_protocol::root::FenceAcknowledgement {
        fence_id: shellpkg::fence_id(23),
        reader_context: ReaderContext::Primary,
        prompt_generation: PromptGeneration::new(7),
        reader_revision: ReaderRevision::new(2),
        queues: QueueDrainReport {
            macro_input_drained: macro_drained,
            ..QueueDrainReport::CLEAR
        },
        snapshot: KeyQueueSnapshot {
            queued_keys: kr_protocol::scalars::U64::new(queued_keys),
            ..KeyQueueSnapshot::drained()
        },
        editor: EditorState {
            pending: PendingReaderInput {
                macro_input: macro_pending,
                ..PendingReaderInput::NONE
            },
            ..empty_reader(9)
        },
        cwd_revision: CwdRevision::new(1),
    }
}

/// A binding that replays nothing is never recorded as a replay.
///
/// The macro exclusion is about a character the reader fed itself, and the only thing that tells
/// one apart from a binding that did nothing is the reader saying so. Three answers say it and any
/// one of them is enough: the replay reported as pending, a macro queue still undrained, keys
/// queued behind the one being read. A binding bound to nothing answers no to all three, and the
/// drive that gets that answer has to narrow its claim rather than record the exclusion as driven.
#[test]
fn a_binding_that_replays_nothing_is_never_taken_for_a_macro() {
    assert!(
        !shellpkg::replay_seen(&answered_with(false, true, 0)),
        "a reader holding nothing was read as replaying a macro of its own"
    );
    for (pending, drained, queued, what) in [
        (true, true, 0, "the replay reported as pending"),
        (false, false, 0, "a macro queue the reader had not drained"),
        (false, true, 3, "keys queued behind the one being read"),
    ] {
        assert!(
            shellpkg::replay_seen(&answered_with(pending, drained, queued)),
            "{what} was not read as a replay"
        );
    }
}

/// A managed decision is still counted after a wait has taken it off the queue.
///
/// A drive rejects the decision for the whole of its run, not for what happens to be left on the
/// queue when it looks. Every wait takes what it was waiting for and drops what stood in front of
/// it, and reading the reader's state is one of those waits: a consume that arrived just before
/// the reader's next report goes with the report. So the inbox counts each decision as it
/// arrives, and only a boundary a drive draws drops the count. Each step below is one a drive
/// takes, put to the inbox directly rather than waited for from a shell.
#[test]
fn a_managed_decision_a_wait_took_off_the_queue_is_still_counted() {
    let received = |id: u64, event: BridgeEvent| shellpkg::Received {
        id: kr_protocol::ids::RequestId::new(id),
        event,
        reader_lifetime: 4,
    };
    let quiet = |prompt: u64| {
        BridgeEvent::GestureChanged(kr_shell_integration::contract::events::EofGestureChange {
            session_id: race_session(),
            gesture: EofGesture::Disabled,
            effective_at: PromptGeneration::new(prompt),
        })
    };
    let detached = || {
        BridgeEvent::EofDetach(kr_protocol::root::RootEofDetachParams {
            session_id: race_session(),
            fence_id: shellpkg::fence_id(22),
            prompt_generation: PromptGeneration::new(9),
            input_epoch: enter_epoch(),
        })
    };
    let consumed = || {
        BridgeEvent::PreEofConsumed(kr_shell_integration::contract::events::PreEofConsumed {
            session_id: race_session(),
            prompt_generation: PromptGeneration::new(9),
            reason: ConsumeReason::FenceMissing,
            hint_printed: true,
        })
    };

    let mut inbox = shellpkg::Inbox::default();
    inbox.arrive(received(1, quiet(7)));
    inbox.arrive(received(2, quiet(8)));
    assert_eq!(
        inbox.managed_decisions(),
        0,
        "a run of events holding no decision was counted as holding one"
    );

    // A consume just in front of the reader's next report. The state read takes the report and
    // drops everything in front of it, the consume with the rest.
    inbox.arrive(received(3, consumed()));
    inbox.arrive(received(
        4,
        BridgeEvent::ReaderIdle(reported(9, 3, true, 0, 0)),
    ));
    assert!(
        inbox.take_reader_report().is_some(),
        "the reader's report was not taken"
    );
    assert!(
        inbox.waiting().is_empty(),
        "the report was taken without dropping what stood in front of it, so this is not the \
         read the check has to survive"
    );
    assert_eq!(
        inbox.managed_decisions(),
        1,
        "a consume that a state read took off the queue was lost"
    );

    // A detach in front of the event a wait was waiting for goes the same way.
    inbox.arrive(received(5, detached()));
    inbox.arrive(received(6, quiet(9)));
    assert!(
        inbox
            .take_first(|waiting| matches!(waiting.event, BridgeEvent::GestureChanged(_)))
            .is_some(),
        "the event the wait was waiting for was not taken"
    );
    assert!(
        inbox.waiting().is_empty(),
        "the wait left what stood in front of its event on the queue"
    );
    assert_eq!(
        inbox.managed_decisions(),
        2,
        "a detach that a wait took off the queue was lost"
    );

    // Only a boundary the drive draws drops the count, and what arrives after it counts again.
    inbox.boundary();
    assert_eq!(
        inbox.managed_decisions(),
        0,
        "the decisions before a boundary still counted against what came after it"
    );
    inbox.arrive(received(7, consumed()));
    assert_eq!(
        inbox.managed_decisions(),
        1,
        "a decision after the boundary was not counted"
    );
}

/// The reader's return from a command is the first primary entry after the leave that hands the
/// command's line back, never an entry that merely arrived late.
///
/// The keys that end a drive's state can cancel the line and redraw the prompt, and the frames
/// that say so can reach the session after it has started the command that proves the shell still
/// works. That entry is about a prompt drawn before the command was typed; taken for the return,
/// it would say the bridge carried the reader's events through a command it may have carried
/// nothing for. A nested reader's entry while the command runs is not the return either.
#[test]
fn a_prompt_redrawn_before_the_command_is_never_taken_for_its_return() {
    let received = |lifetime: u64, event: BridgeEvent| shellpkg::Received {
        id: kr_protocol::ids::RequestId::new(lifetime),
        event,
        reader_lifetime: lifetime,
    };
    let entry = |prompt: u64, context: ReaderContext| {
        BridgeEvent::EditorEnter(RootEditorEnterParams {
            session_id: race_session(),
            root_process: race_process(),
            prompt_generation: PromptGeneration::new(prompt),
            reader_revision: ReaderRevision::new(prompt),
            reader_context: context,
            editor: empty_reader(1),
            cwd_revision: CwdRevision::new(2),
        })
    };
    let leave = |prompt: u64, reason: EditorLeaveReason| {
        BridgeEvent::EditorLeave(RootEditorLeaveParams {
            session_id: race_session(),
            prompt_generation: PromptGeneration::new(prompt),
            reader_revision: ReaderRevision::new(prompt),
            reason,
        })
    };
    // The command was typed with the lifecycle count at 4. The cancellation that redrew the
    // prompt before it, and the entry of that prompt, reach the session only now.
    let started = 4;
    let mut inbox = shellpkg::Inbox::default();
    inbox.arrive(received(5, leave(7, EditorLeaveReason::Cancellation)));
    inbox.arrive(received(6, entry(8, ReaderContext::Primary)));
    let mut handed_back = false;
    assert!(
        inbox
            .take_command_return(started, &mut handed_back)
            .is_none(),
        "a prompt redrawn before the command was taken for the command's return"
    );
    assert!(
        !handed_back,
        "a cancellation was taken for the leave that hands a line back"
    );

    // The reader hands the command's line back, and a nested reader of the command's own enters
    // while it runs.
    inbox.arrive(received(7, leave(8, EditorLeaveReason::CommandAccepted)));
    inbox.arrive(received(8, entry(8, ReaderContext::ReadBuiltin)));
    assert!(
        inbox
            .take_command_return(started, &mut handed_back)
            .is_none(),
        "a nested reader was taken for the prompt the command returned to"
    );
    assert!(
        handed_back,
        "the leave that hands the line back was not taken"
    );

    // The prompt the command returned to.
    inbox.arrive(received(9, entry(9, ReaderContext::Primary)));
    let returned = inbox
        .take_command_return(started, &mut handed_back)
        .expect("the prompt the command returned to was not taken for its return");
    assert_eq!(
        shellpkg::as_enter(&returned.event).prompt_generation,
        PromptGeneration::new(9),
        "the return taken was not the prompt after the command"
    );
}

/// A teardown lets a command be typed only once the reader there now has said a typed line would
/// be text.
///
/// The command that proves the shell still works after a drive goes where the reader's keymap
/// sends it. In a vi command keymap a typed line is motions, so the command would be swallowed and
/// the silence read as the gesture having ended the shell; a reader that said nothing at all is no
/// better, because nothing says where it is, and neither is one whose last report came before a
/// reader entered or left, because that report is about a reader that has gone. The report of the
/// reader there now decides, each of those refuses the command, and the session types nothing
/// after a refusal.
#[test]
fn a_teardown_the_reader_did_not_confirm_lets_no_command_be_typed() {
    let now = probe_reader().lifetime;
    let mut commanding = report(probe_reader(), 40, true, 0, 0).mark;
    commanding.keymap = EditorKeymap::ViCommand;
    let refused = shellpkg::typed_text_verdict(Some(commanding), now, 3)
        .expect_err("a reader in its command keymap was given a command");
    assert!(
        refused.contains("vi_command"),
        "the refusal did not name the keymap the reader kept: {refused}"
    );
    let silent = shellpkg::typed_text_verdict(None, now, 3)
        .expect_err("a reader that said nothing was given a command");
    assert!(
        silent.contains("no report"),
        "the refusal did not say the reader reported nothing: {silent}"
    );
    // A report that says a typed line would be text, from a reader that a later entry or leave
    // has replaced.
    let gone = report(probe_reader(), 41, true, 0, 0).mark;
    let stale = shellpkg::typed_text_verdict(Some(gone), now + 2, 1)
        .expect_err("a report from a reader that had gone let a command be typed");
    assert!(
        stale.contains("entered or left after it"),
        "the refusal did not say the report was about a reader that had gone: {stale}"
    );
    for keymap in [EditorKeymap::Emacs, EditorKeymap::ViInsert] {
        let mut typing = report(probe_reader(), 41, true, 0, 0).mark;
        typing.keymap = keymap;
        assert_eq!(
            shellpkg::typed_text_verdict(Some(typing.clone()), now, 1),
            Ok(typing),
            "a reader in its {} keymap was refused a command",
            keymap.as_str()
        );
    }
}

/// A drive that saw no managed decision still fails where its endpoint closed or its shell went.
///
/// The drive's last read can bring a decision, the end of the stream or the shell's exit, and a
/// judgement of one does not stand in for another: a count of nothing from a bridge that has gone
/// is a bridge that sent nothing. So all three are judged together, on that one read.
#[test]
fn a_drive_that_saw_no_decision_still_fails_on_a_closed_endpoint_or_a_gone_shell() {
    assert_eq!(
        shellpkg::drive_end(0, None, true),
        Ok(()),
        "a drive that ended whole with no decision was refused"
    );
    let closed = shellpkg::drive_end(0, shellpkg::endpoint_break(false, false, true), true)
        .expect_err("a drive whose stream had ended passed on a count of nothing");
    assert!(
        closed.contains("the stream has ended"),
        "the refusal did not say how the endpoint closed: {closed}"
    );
    let gone = shellpkg::drive_end(0, None, false)
        .expect_err("a drive whose shell had gone passed on a count of nothing");
    assert!(
        gone.contains("no longer running"),
        "the refusal did not say the shell had gone: {gone}"
    );
    let reached = shellpkg::drive_end(1, None, true)
        .expect_err("a drive that reached the managed decision passed");
    assert!(
        reached.contains("managed decision"),
        "the refusal did not say the decision was reached: {reached}"
    );
}

/// An endpoint that has stopped being whole is never read as one that is serving.
///
/// The two directions answer separately. A write that found the bridge gone says nothing about the
/// stream, and a stream that has ended says nothing about the last write, so neither stands in for
/// the other: a check that asked only whether the stream had ended would keep writing into an
/// endpoint the bridge had already left, and read the silence after it as the shell answering
/// nothing. Each way of closing is named, so a failure says which one happened.
#[test]
fn an_endpoint_that_stopped_being_whole_is_never_read_as_serving() {
    assert_eq!(
        shellpkg::endpoint_break(false, false, false),
        None,
        "an endpoint with both directions open was read as closed"
    );
    assert_eq!(
        shellpkg::endpoint_break(false, true, false),
        Some("a write found the bridge gone"),
        "a failed write was not an endpoint that had stopped being whole"
    );
    assert_eq!(
        shellpkg::endpoint_break(false, false, true),
        Some("the stream has ended"),
        "a stream that had ended was not an endpoint that had stopped being whole"
    );
    assert_eq!(
        shellpkg::endpoint_break(false, true, true),
        Some("a write found the bridge gone and the stream has ended"),
        "an endpoint gone both ways named only one of them"
    );
    assert_eq!(
        shellpkg::endpoint_break(true, false, false),
        Some("this side shut it"),
        "an endpoint this side closed was read as still serving"
    );
}

/// A machine at a published fence, with the moment that fence was published.
fn fenced_machine() -> (FenceMachine, ContinuousMs) {
    let mut machine = FenceMachine::new(
        race_session(),
        LeaseView::held(shellpkg::epoch(1), shellpkg::attachment_id(1)),
    );
    machine.apply(at(0), &entered(1, 1, 1));
    let published = machine.apply(at(20), &acknowledged(1, 1, 1, QueueDrainReport::CLEAR));
    assert!(
        published
            .shapes()
            .iter()
            .any(|shape| matches!(shape, ActionShape::PublishFence { .. })),
        "an acknowledged exchange with clear queues did not publish: {:?}",
        published.shapes()
    );
    (machine, at(20))
}

/// KR-REQ-07.79, KR-REQ-07.83: the 250 ms release, in the order the input arrived, with one
/// `EDITOR_BUSY` attachment event and no refusal of the input itself.
#[test]
fn the_hold_releases_what_it_held_in_order_with_one_editor_busy_and_no_refusal() {
    let mut machine = FenceMachine::new(
        race_session(),
        LeaseView::held(shellpkg::epoch(1), shellpkg::attachment_id(1)),
    );
    let opened = machine.apply(at(0), &entered(1, 1, 1));
    assert!(
        opened
            .shapes()
            .iter()
            .any(|shape| matches!(shape, ActionShape::AskFence { .. })),
        "entry started no exchange: {:?}",
        opened.shapes()
    );

    for (index, label) in ["first", "second", "third"].iter().enumerate() {
        let held = machine.apply(at(10 + 10 * index as u64), &arrived(label, 4));
        assert!(
            held.shapes()
                .iter()
                .any(|shape| matches!(shape, ActionShape::Hold { .. })),
            "{label} was not held while the exchange was open: {:?}",
            held.shapes()
        );
    }
    assert_eq!(
        machine.held(),
        vec![
            InputRef::new("first"),
            InputRef::new("second"),
            InputRef::new("third")
        ],
        "the hold is not in arrival order"
    );
    assert_eq!(
        machine.deadline(),
        Some(at(250)),
        "the hold's deadline is not the 250 ms section 7 gives it"
    );

    let expired = machine.apply(at(250), &Stimulus::HoldExpired);
    let shapes = expired.shapes();
    let release = shapes
        .iter()
        .position(|shape| matches!(shape, ActionShape::Release { .. }))
        .unwrap_or_else(|| panic!("the hold released nothing: {shapes:?}"));
    let busy = shapes
        .iter()
        .position(|shape| matches!(shape, ActionShape::EmitEditorBusy { .. }))
        .unwrap_or_else(|| panic!("nothing told the attachment why: {shapes:?}"));
    assert!(
        release < busy,
        "the event that explains the release came before it: {shapes:?}"
    );
    assert_eq!(
        shapes
            .iter()
            .filter(|shape| matches!(shape, ActionShape::EmitEditorBusy { .. }))
            .count(),
        1,
        "the release explained itself more than once: {shapes:?}"
    );
    match expired
        .actions
        .iter()
        .find(|action| matches!(action.shape(), ActionShape::EmitEditorBusy { .. }))
    {
        Some(kr_shell_integration::contract::fence::Action::EmitEditorBusy(event)) => {
            assert_eq!(
                event.attachment_id,
                shellpkg::attachment_id(1),
                "the event went to an attachment that held nothing"
            );
            assert_eq!(
                event.input_epoch,
                shellpkg::epoch(1),
                "the event names another epoch than the one the input arrived under"
            );
        }
        other => panic!("the event is {other:?}"),
    }
    assert!(
        shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::WithholdFence { .. })),
        "the bridge was not told that no fence was published: {shapes:?}"
    );
    assert!(
        !shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::RefuseInput { .. })),
        "the release refused the input it was releasing: {shapes:?}"
    );
    assert!(
        !shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::Discard { .. })),
        "the release discarded input rather than delivering it: {shapes:?}"
    );
    match expired
        .actions
        .iter()
        .find(|action| matches!(action.shape(), ActionShape::Release { .. }))
    {
        Some(kr_shell_integration::contract::fence::Action::Release(batches)) => assert_eq!(
            batches,
            &vec![
                InputRef::new("first"),
                InputRef::new("second"),
                InputRef::new("third")
            ],
            "the held input was released out of its original order"
        ),
        other => panic!("the release is {other:?}"),
    }
    assert!(machine.held().is_empty(), "the hold still holds something");
}

/// KR-REQ-07.79, KR-REQ-07.82: a lease change inside a hold is acknowledged with what the worker
/// itself is holding, and it does not restart the hold.
///
/// The lease change stands whatever the reader says, so the acknowledgement is what the takeover
/// receipt is built from: the bytes the previous epoch lost and the batches behind them. The hold
/// belongs to the input rather than to the reader, so the deadline the first batch started is the
/// one the release happens at.
#[test]
fn a_lease_change_inside_a_hold_is_acknowledged_with_what_it_held() {
    let (mut machine, published) = fenced_machine();
    // Input arriving under a published fence is forwarded, so the hold this is about is the one a
    // second exchange opens. The lease change is what opens it.
    let opened = machine.apply(
        at(published.get() + 10),
        &Stimulus::LeaseChanged(kr_shell_integration::contract::fence::LeaseChanged {
            lease: LeaseView::held(shellpkg::epoch(2), shellpkg::attachment_id(2)),
            discarded_bytes: kr_protocol::scalars::U64::new(0),
            candidate_fence: shellpkg::fence_id(2),
        }),
    );
    assert!(
        opened
            .shapes()
            .iter()
            .any(|shape| matches!(shape, ActionShape::InvalidateFence { .. })),
        "the fence outlived the lease change: {:?}",
        opened.shapes()
    );
    machine.apply(at(published.get() + 20), &arrived_under("first", 4, 2));
    machine.apply(at(published.get() + 30), &arrived_under("second", 6, 2));

    let changed = machine.apply(
        at(published.get() + 40),
        &Stimulus::LeaseChanged(kr_shell_integration::contract::fence::LeaseChanged {
            lease: LeaseView::held(shellpkg::epoch(3), shellpkg::attachment_id(3)),
            discarded_bytes: kr_protocol::scalars::U64::new(3),
            candidate_fence: shellpkg::fence_id(3),
        }),
    );
    match changed
        .actions
        .iter()
        .find(|action| matches!(action.shape(), ActionShape::AcknowledgeLeaseChange { .. }))
    {
        Some(kr_shell_integration::contract::fence::Action::AcknowledgeLeaseChange(
            acknowledgement,
        )) => {
            assert_eq!(
                acknowledgement.lease,
                LeaseView::held(shellpkg::epoch(3), shellpkg::attachment_id(3)),
                "the acknowledgement names another lease than the one that took over"
            );
            assert_eq!(
                acknowledgement.discarded_bytes,
                kr_protocol::scalars::U64::new(13),
                "the receipt does not account for the worker's own queue and the batches it held"
            );
            assert_eq!(
                acknowledgement.discarded_input,
                vec![InputRef::new("first"), InputRef::new("second")],
                "the receipt does not name the batches the takeover cost"
            );
        }
        other => panic!("the lease change was acknowledged with {other:?}"),
    }
    // The change stands whatever the reader says, and the exchange it starts has a bound of its
    // own. What the receipt is about is the epoch that ended, which is what the count above says.
    assert!(
        machine.deadline().is_some(),
        "the exchange the lease change started has no bound"
    );
    assert!(
        machine.held().is_empty(),
        "input from the epoch that ended was kept rather than discarded: {:?}",
        machine.held()
    );
}

/// KR-REQ-07.79: a retried fence waits for mixed queues to drain rather than discarding them.
#[test]
fn a_retried_fence_waits_for_the_mixed_queues_rather_than_discarding_them() {
    let mut machine = FenceMachine::new(
        race_session(),
        LeaseView::held(shellpkg::epoch(1), shellpkg::attachment_id(1)),
    );
    machine.apply(at(0), &entered(1, 1, 1));
    machine.apply(at(10), &arrived("typed", 3));
    machine.apply(at(250), &Stimulus::HoldExpired);

    // The retry happens at the reader's own next idle report, which is one of the points section 7
    // names.
    let retried = machine.apply(at(300), &idled(1, 1, 2));
    let shapes = retried.shapes();
    assert!(
        shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::AskFence { .. })),
        "an idle reader did not retry the exchange: {shapes:?}"
    );
    assert!(
        !shapes.iter().any(|shape| matches!(
            shape,
            ActionShape::Discard { .. } | ActionShape::CancelNativeOperations { .. }
        )),
        "the retry threw away what the queues were holding: {shapes:?}"
    );

    // The queues the release left mixed are still holding something, so nothing is published and
    // nothing is thrown away.
    let mixed = machine.apply(
        at(310),
        &acknowledged(
            2,
            1,
            1,
            QueueDrainReport {
                tty_typeahead_drained: false,
                macro_input_drained: true,
                partial_key_drained: true,
            },
        ),
    );
    let shapes = mixed.shapes();
    assert!(
        shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::WithholdFence { .. })),
        "a fence was published over queues that had not drained: {shapes:?}"
    );
    assert!(
        !shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::PublishFence { .. })),
        "a fence was published over queues that had not drained: {shapes:?}"
    );
    assert!(
        !shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::Discard { .. })),
        "the retry discarded the mixed queues instead of waiting: {shapes:?}"
    );

    // They drain, and the next retry publishes.
    machine.apply(at(320), &idled(1, 1, 3));
    let published = machine.apply(at(330), &acknowledged(3, 1, 1, QueueDrainReport::CLEAR));
    assert!(
        published
            .shapes()
            .iter()
            .any(|shape| matches!(shape, ActionShape::PublishFence { .. })),
        "drained queues still published nothing: {:?}",
        published.shapes()
    );
}

/// KR-REQ-07.83: a launch that reaches its reservation timeout installs no command.
#[test]
fn a_launch_that_reaches_its_reservation_timeout_installs_no_command() {
    let (mut machine, published) = fenced_machine();
    let transaction = kr_shell_integration::contract::requests::LaunchTransactionId::new(
        kr_protocol::scalars::Uuid::from_bytes([0x17; 16]),
    );
    let fence = machine.fence().expect("a published fence").clone();
    let requested = machine.apply(
        at(published.get() + 5),
        &Stimulus::LaunchRequested(LaunchRequested {
            params: ShellLaunchParams {
                session_id: race_session(),
                command: kr_protocol::root::LaunchCommand::Arguments(vec![
                    "printf".to_owned(),
                    "kr-must-not-install".to_owned(),
                ]),
                expected_prompt_generation: fence.prompt_generation,
                expected_buffer_revision: EditorBufferRevision::new(1),
                after_input: None,
            },
            requester: shellpkg::attachment_id(1),
            transaction,
        }),
    );
    assert!(
        requested
            .shapes()
            .iter()
            .any(|shape| matches!(shape, ActionShape::SendLaunch { .. })),
        "the launch never reached the reader's mailbox: {:?}",
        requested.shapes()
    );
    let deadline = machine.deadline().expect("a reservation has a deadline");
    assert_eq!(
        deadline.get() - (published.get() + 5),
        250,
        "the reservation holds input for something other than the 250 ms section 7 gives it"
    );

    // Input that arrives while the reservation stands is held, and the reservation's own timeout
    // is what releases it.
    machine.apply(at(deadline.get() - 10), &arrived("during", 2));
    let expired = machine.apply(deadline, &Stimulus::HoldExpired);
    let shapes = expired.shapes();
    assert!(
        shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::Release { .. })),
        "the reservation's timeout released nothing: {shapes:?}"
    );
    assert!(
        shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::RevokeLaunch { .. })),
        "the bridge was not told the transaction was over: {shapes:?}"
    );
    assert!(
        !shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::InstallLaunch { .. })),
        "a command was installed at the reservation's timeout: {shapes:?}"
    );

    // The reader answers that it installed nothing, and that is what the caller is told, with the
    // code section 7 names.
    let answered = machine.apply(
        at(deadline.get() + 30),
        &Stimulus::LaunchDecided(
            kr_shell_integration::contract::requests::LaunchDecision::Rejected(
                kr_shell_integration::contract::requests::LaunchRejection {
                    transaction,
                    fence_id: fence.fence_id,
                    reason:
                        kr_shell_integration::contract::requests::LaunchRejectionReason::Timeout,
                    prompt_generation: fence.prompt_generation,
                    buffer_revision: EditorBufferRevision::new(1),
                },
            ),
        ),
    );
    let shapes = answered.shapes();
    assert!(
        !shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::InstallLaunch { .. })),
        "a refused launch installed a command: {shapes:?}"
    );
    match answered
        .actions
        .iter()
        .find(|action| matches!(action.shape(), ActionShape::RejectLaunch { .. }))
    {
        Some(kr_shell_integration::contract::fence::Action::RejectLaunch { code, .. }) => {
            assert_eq!(
                *code,
                kr_protocol::error::ErrorCode::EditorBusy,
                "the caller was refused with another code"
            );
        }
        other => panic!("the caller was answered with {other:?}"),
    }
}

/// KR-REQ-07.83: what a reader answers after its reservation ended is still the reader's word, and
/// the session records that it came late.
///
/// The revocation and the install cross on the wire, so the worker cannot make the answer arrive
/// sooner and cannot take a line out of an editor that already holds it. The published contract
/// therefore gives the caller the reader's own outcome and records the late installation beside
/// it: a caller told nothing was installed while the editor holds a command would be the worse
/// answer of the two.
#[test]
fn a_launch_answered_after_its_reservation_ended_is_recorded_as_late() {
    let (mut machine, published) = fenced_machine();
    let transaction = kr_shell_integration::contract::requests::LaunchTransactionId::new(
        kr_protocol::scalars::Uuid::from_bytes([0x18; 16]),
    );
    let fence = machine.fence().expect("a published fence").clone();
    machine.apply(
        at(published.get() + 5),
        &Stimulus::LaunchRequested(LaunchRequested {
            params: ShellLaunchParams {
                session_id: race_session(),
                command: kr_protocol::root::LaunchCommand::Arguments(vec!["printf".to_owned()]),
                expected_prompt_generation: fence.prompt_generation,
                expected_buffer_revision: EditorBufferRevision::new(1),
                after_input: None,
            },
            requester: shellpkg::attachment_id(1),
            transaction,
        }),
    );
    let deadline = machine.deadline().expect("a reservation has a deadline");
    machine.apply(deadline, &Stimulus::HoldExpired);

    let late = machine.apply(
        at(deadline.get() + 40),
        &Stimulus::LaunchDecided(
            kr_shell_integration::contract::requests::LaunchDecision::Accepted(
                kr_shell_integration::contract::requests::LaunchAccepted {
                    transaction,
                    installed: kr_protocol::root::LaunchCommand::Arguments(vec![
                        "printf".to_owned(),
                    ]),
                    fence_id: fence.fence_id,
                    prompt_generation: fence.prompt_generation,
                    buffer_revision: EditorBufferRevision::new(2),
                    reader_revision: fence.reader_revision,
                },
            ),
        ),
    );
    let shapes = late.shapes();
    assert!(
        shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::LateInstallation { .. })),
        "a command installed after the reservation ended was not recorded: {shapes:?}"
    );
    let late = shapes
        .iter()
        .position(|shape| matches!(shape, ActionShape::LateInstallation { .. }))
        .expect("the record is there");
    let installed = shapes
        .iter()
        .position(|shape| matches!(shape, ActionShape::InstallLaunch { .. }))
        .unwrap_or_else(|| panic!("the caller was told nothing at all: {shapes:?}"));
    assert!(
        late < installed,
        "the answer came before the record that it was late: {shapes:?}"
    );
    assert!(
        !shapes
            .iter()
            .any(|shape| matches!(shape, ActionShape::RejectLaunch { .. })),
        "the caller was both answered and refused: {shapes:?}"
    );
}

/// What this qualification cannot reach, recorded rather than left out.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Unreachable {
    description: String,
    unreachable: Vec<UnreachableBehaviour>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UnreachableBehaviour {
    id: String,
    what: String,
    why_here: String,
    owner: String,
    next_step: String,
}

/// KR-REQ-07.83, KR-REQ-07.79: the behaviours section 7 names that this suite cannot provoke are
/// named here with the reason and whose they are.
///
/// Both are conditions of the host rather than of a package: one needs a worker holding its own
/// session while a desktop reading is taken, the other needs a control daemon deciding whether the
/// machine may sleep. This suite drives a package against a bridge endpoint, so neither exists in
/// it. A qualification that simply left them out would read as though it had covered them.
#[test]
fn what_this_qualification_cannot_reach_is_recorded_with_its_reason_and_its_owner() {
    let path = corpus_root().join("unreachable.json");
    let body = std::fs::read_to_string(&path).expect("the record is committed beside the corpus");
    let record: Unreachable = serde_json::from_str(&body)
        .unwrap_or_else(|error| panic!("{} does not decode: {error}", path.display()));
    assert!(record.description.split_whitespace().count() >= 10);
    assert!(
        record.unreachable.len() >= 2,
        "the record names {} behaviours",
        record.unreachable.len()
    );
    for behaviour in &record.unreachable {
        assert!(!behaviour.id.is_empty());
        for (field, text) in [
            ("what", &behaviour.what),
            ("why_here", &behaviour.why_here),
            ("next_step", &behaviour.next_step),
        ] {
            assert!(
                text.split_whitespace().count() >= 12,
                "{}'s {field} does not say enough to act on",
                behaviour.id
            );
        }
        assert!(
            [
                "kr-worker",
                "kr-controller",
                "kr-shell-integration",
                "packaging"
            ]
            .contains(&behaviour.owner.as_str()),
            "{} belongs to {}, which is not a component of this build",
            behaviour.id,
            behaviour.owner
        );
    }
    let ids: Vec<&str> = record
        .unreachable
        .iter()
        .map(|behaviour| behaviour.id.as_str())
        .collect();
    for named in [
        "desktop-probe-outlasts-the-launch-hold",
        "the-sleep-demand-scan-cannot-see-an-outstanding-launch",
    ] {
        assert!(ids.contains(&named), "{named} is not recorded");
    }
}

/// KR-REQ-07.87, KR-REQ-07.16: an installation that holds every managed package still admits each
/// of them.
///
/// The installation is read shell by shell: a record the host cannot resolve refuses the shell it
/// belongs to and leaves the packages beside it alone. The package that builds no shell is
/// the one that can say something the rule refuses, because the host and the editor it qualifies
/// are the person's and live outside it. What it installs of its own — the launcher that starts
/// that host, the module that binds into that editor, the marked startup entry — is what it
/// records, and this is the case that says so for a whole installation rather than one package.
#[test]
#[ignore = "needs this tree's built shell packages; it runs with --include-ignored where the packages are built, as continuous integration's shell-packages job does"]
fn an_installation_holding_every_package_still_resolves_each_of_them() {
    let installed: Vec<Package> = ShellKind::ALL
        .iter()
        .map(|kind| Package::built(*kind))
        .collect();

    let set = kr_shell_integration::host::package::PackageSet::discover(&shellpkg::package_root())
        .unwrap_or_else(|fault| {
            panic!(
                "an installation holding every managed package could not be read, so no managed \
                 session could be created on it at all: {fault}"
            )
        });
    for package in &installed {
        let resolved = set.get(package.kind).unwrap_or_else(|| {
            panic!(
                "the installation holds a {} package and the host resolved none",
                package.kind.as_str()
            )
        });
        let executable = resolved.executable();
        assert!(
            executable.is_file(),
            "the {} package resolves to {}, which is not there",
            package.kind.as_str(),
            executable.display()
        );
        let directory = shellpkg::package_root()
            .join(package.kind.as_str())
            .join(&package.identity);
        if package.kind == ShellKind::PowerShell {
            // This package builds no shell: it names the PowerShell it qualified, by an absolute
            // path to a `pwsh`, and every other path it records is its own.
            assert!(
                executable.is_absolute()
                    && executable
                        .file_stem()
                        .is_some_and(|name| name.eq_ignore_ascii_case("pwsh")),
                "the powershell package would launch {}, which is not an absolute path to pwsh",
                executable.display()
            );
        } else {
            // Every path a package records is its own, so the one the host would launch is inside
            // the package it came from rather than in somebody else's installation.
            assert!(
                executable.starts_with(&directory),
                "the {} package would launch {}, which is outside {}",
                package.kind.as_str(),
                executable.display(),
                directory.display()
            );
        }
    }
}
