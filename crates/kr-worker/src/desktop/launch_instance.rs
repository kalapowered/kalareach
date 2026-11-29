//! The instance the launch check starts: how it is found among the processes of the machine, when
//! it counts as the one this check started, and what the answer says of it.
//!
//! Everything here is a function over data. The machine is reached through [`Processes`], which
//! only reads, so the rules run here against a recorder, and nothing in this module can reach a
//! real process: it has no way to signal one and no way to ask one to end. The instance is left
//! open and named.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use kr_ipc::identity::ProcessState;
use kr_protocol::hostinfo::export::{ContentClass, Sentence};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};

use super::probe::{Exit, Outcome, failed};

/// The start of every mark.
const MARK_PREFIX: &str = "kalareach-capability-check-";

/// The text this check passes to the instance it starts, so that the instance can be told apart
/// from one the person already had open.
///
/// It is made of the number of the process that made it and the instant it was made, and nothing
/// else: no space, no leading dash (the process lister takes its pattern as an argument of its own
/// and one that begins like an option is read as one) and no character a pattern gives a meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mark {
    process: u32,
    at_ms: u64,
}

impl Mark {
    /// The mark this process makes at an instant, in milliseconds since the epoch.
    pub(super) const fn new(process: u32, at_ms: u64) -> Self {
        Self { process, at_ms }
    }

    /// The text of the mark.
    pub(super) fn text(&self) -> String {
        format!("{MARK_PREFIX}{}-{}", self.process, self.at_ms)
    }

    /// The mark that `text` is the whole of: the prefix, a decimal number, a dash, a decimal
    /// number and nothing else, written exactly as [`Self::text`] writes it.
    ///
    /// An empty, a short or a longer text, a text with a space in it and a number written with a
    /// sign or with leading zeros are not whole.
    pub(super) fn whole(text: &str) -> Option<Self> {
        let (process, at_ms) = text.strip_prefix(MARK_PREFIX)?.split_once('-')?;
        let mark = Self::new(process.parse().ok()?, at_ms.parse().ok()?);
        (mark.text() == text).then_some(mark)
    }

    /// The mark in an answer's own words: the parts of it are this build's.
    fn said(&self) -> Sentence {
        Sentence::new()
            .stated(MARK_PREFIX)
            .number(u64::from(self.process))
            .stated("-")
            .number(self.at_ms)
    }
}

/// What the platform says a process runs and was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Facts {
    /// The path of the executable the process runs.
    pub(super) executable: String,
    /// The process's own arguments as the kernel keeps them, the first being the program's name,
    /// each one whole.
    pub(super) arguments: Vec<String>,
}

/// What reading one process's identity gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    /// A process holds the number, and this is its identity.
    Present(ProcessStartIdentity),
    /// The platform answered, and no process holds the number.
    Gone,
    /// The platform did not answer, or would not say when the process started. This is neither of
    /// the other answers and it is never read as one of them.
    Unknown(String),
}

/// The processes of the machine, as far as the launch check looks at them: it only reads.
pub(super) trait Processes {
    /// The numbers of the processes whose command line holds this check's mark, where the platform
    /// answered. `None` is a listing that could not be taken, which is not a listing that came back
    /// empty: one says nothing is there and the other says nobody looked.
    fn listed(&mut self) -> Option<Vec<u32>>;
    /// One process's identity.
    fn identity(&mut self, process: u32) -> Seen;
    /// What one process runs and was given, where the platform answered.
    fn facts(&mut self, process: u32) -> Option<Facts>;
    /// Whether the instance with this identity is still the one running.
    fn state(&mut self, instance: &ProcessStartIdentity) -> ProcessState;
    /// Whether the check's time is over.
    fn expired(&mut self) -> bool;
    /// Waits a moment before the next look.
    fn pause(&mut self);
}

/// An instance this check accepted and left running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Left {
    /// The instance, by process number and start.
    pub(super) instance: ProcessStartIdentity,
    /// What was last read of it: `None` where it was running, or the platform's words where it
    /// could not be read.
    pub(super) unread: Option<String>,
}

/// What the launch check found of the instance it started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// The instance is gone, as a read of its state says. This check did not end it.
    Gone {
        /// The instance.
        instance: ProcessStartIdentity,
    },
    /// One instance was accepted and it is still there.
    Left(Left),
    /// No process that is the instance this check started appeared.
    NeverAppeared,
    /// A listing or a process could not be read, and nothing else was found as the instance.
    Unreadable {
        /// The processes the last look that had any read as matching the rule, beside the one
        /// that could not be read. None of them is taken for the instance.
        observed: Vec<ProcessStartIdentity>,
    },
    /// More than one process was accepted as the instance, so none is taken for it. These are the
    /// processes read as matching the rule.
    Several(Vec<ProcessStartIdentity>),
}

/// Whether a process started no earlier than the instant its mark was made.
///
/// The start is in microseconds since the epoch where the platform gives it so, and the mark's
/// instant is in milliseconds since the epoch. A start the platform gave in other units cannot be
/// compared, so it is not accepted.
fn started_after(identity: &ProcessStartIdentity, mark: &Mark) -> bool {
    identity.source == ProcessStartSource::MacosProcBsdInfo
        && identity.start_value.get() >= mark.at_ms.saturating_mul(1000)
}

/// Whether the last of the arguments is the whole mark.
///
/// The arguments are the process's own, each one whole. A longer argument that contains the mark,
/// one that holds the mark after a space, a mark in the middle of the arguments and a mark inside
/// a quoted command are not the mark as the last argument of the process itself.
fn carries_the_mark(arguments: &[String], mark: &Mark) -> bool {
    arguments.last().is_some_and(|last| *last == mark.text())
}

/// Whether the executable is the application's own, as the platform installs it.
fn runs_the_application(executable: &str, application: &str) -> bool {
    !application.is_empty()
        && !application.contains('/')
        && executable
            .trim()
            .ends_with(&format!("/{application}.app/Contents/MacOS/{application}"))
}

/// Whether this process, as read, is the instance this check started.
pub(super) fn is_the_instance(
    identity: &ProcessStartIdentity,
    facts: &Facts,
    mark: &Mark,
    application: &str,
) -> bool {
    started_after(identity, mark)
        && carries_the_mark(&facts.arguments, mark)
        && runs_the_application(&facts.executable, application)
}

/// What reading one listed process came to.
enum Candidate {
    /// It is the instance this check started, with the identity it was read at.
    Instance(ProcessStartIdentity),
    /// It is something else, or it is gone.
    Another,
    /// It could not be read.
    Unread,
}

/// Reads one listed process: its identity, then what it runs and was given, then its identity
/// again, and accepts it only when the two identities are the same. A number that another process
/// took between the reads would otherwise give one process's arguments and another's start.
fn read_candidate(
    processes: &mut dyn Processes,
    process: u32,
    mark: &Mark,
    application: &str,
) -> Candidate {
    // An identity that carries another number, or one beyond the range of a process number, is
    // not the identity of the process that was listed, and no state read of it could be.
    let before = match processes.identity(process) {
        Seen::Present(identity) if identity.pid.get() == u64::from(process) => identity,
        Seen::Present(_) | Seen::Unknown(_) => return Candidate::Unread,
        Seen::Gone => return Candidate::Another,
    };
    let facts = processes.facts(process);
    // The same holds for the second read: an identity that carries another number is a read that
    // failed, and a start that changed under the same number is another process.
    match processes.identity(process) {
        Seen::Present(after) if after.pid.get() != u64::from(process) => return Candidate::Unread,
        Seen::Present(after) if after == before => {}
        Seen::Present(_) | Seen::Gone => return Candidate::Another,
        Seen::Unknown(_) => return Candidate::Unread,
    }
    match facts {
        Some(facts) if is_the_instance(&before, &facts, mark, application) => {
            Candidate::Instance(before)
        }
        Some(_) => Candidate::Another,
        None => Candidate::Unread,
    }
}

/// Looks for the instance this check started, and reads what became of it. Nothing is asked of it.
///
/// The listing chooses nothing: it is where candidates come from. A candidate is the instance only
/// when [`is_the_instance`] says so on a read that two reads of its identity enclose, and exactly one
/// is. With none, nothing is found. With two or more, or where one candidate could not be read, no
/// instance is known to be the only one, so none is taken for it.
///
/// The instance is gone only when a read of its state says so; a read that failed says nothing, and
/// the instance is left unresolved.
pub(super) fn find_instance_with(
    mark: &str,
    application: &str,
    processes: &mut dyn Processes,
) -> Found {
    let Some(mark) = Mark::whole(mark) else {
        return Found::NeverAppeared;
    };
    let mut unreadable = false;
    let mut observed = Vec::new();
    while !processes.expired() {
        match processes.listed() {
            None => unreadable = true,
            Some(listed) => {
                let mut instances = Vec::new();
                let mut unread = false;
                for process in listed {
                    match read_candidate(processes, process, &mark, application) {
                        Candidate::Instance(identity) => instances.push(identity),
                        Candidate::Another => {}
                        Candidate::Unread => unread = true,
                    }
                }
                match (instances.len(), unread) {
                    (1, false) => {
                        if let Some(instance) = instances.pop() {
                            return settle(processes, instance);
                        }
                    }
                    (several, _) if several > 1 => return Found::Several(instances),
                    (_, true) => {
                        unreadable = true;
                        if !instances.is_empty() {
                            observed = instances;
                        }
                    }
                    _ => {}
                }
            }
        }
        processes.pause();
    }
    if unreadable {
        Found::Unreadable { observed }
    } else {
        Found::NeverAppeared
    }
}

/// Reads, once, what became of the one accepted instance. A state this check could not read is not
/// a state that says it ended, so the instance is left with the platform's words.
fn settle(processes: &mut dyn Processes, instance: ProcessStartIdentity) -> Found {
    match processes.state(&instance) {
        ProcessState::Ended => Found::Gone { instance },
        ProcessState::Running => Found::Left(Left {
            instance,
            unread: None,
        }),
        ProcessState::Unknown { detail } => Found::Left(Left {
            instance,
            unread: Some(detail),
        }),
    }
}

/// How the instance is named in an answer.
fn named(instance: &ProcessStartIdentity, mark: &Mark) -> Sentence {
    Sentence::new()
        .stated("process ")
        .number(instance.pid.get())
        .stated(", started at ")
        .number(instance.start_value.get())
        .stated(", carrying the mark ")
        .sentence(&mark.said())
}

/// What every answer that names an instance says at its end: what this check does to processes.
const SAID_AT_THE_END: &str = "this check asks no application to end; no process it found was \
                               signalled, and only its own helper programs were ended, with \
                               their groups";

/// Every one of several processes, each named as one instance is.
fn named_all(instances: &[ProcessStartIdentity], mark: &Mark) -> Sentence {
    let mut words = Sentence::new();
    for (index, instance) in instances.iter().enumerate() {
        if index > 0 {
            words = words.stated("; ");
        }
        words = words.sentence(&named(instance, mark));
    }
    words
}

/// What the instance's standing is, where it was left.
fn left_words(left: &Left, mark: &Mark) -> Sentence {
    let mut words = Sentence::new()
        .stated("it left a hidden instance open (")
        .sentence(&named(&left.instance, mark))
        .stated(")");
    if let Some(said) = &left.unread {
        words = words
            .stated(", and whether it still runs could not be read: ")
            .withheld(ContentClass::Message, said);
    }
    words.stated("; ").stated(SAID_AT_THE_END)
}

/// What the check found of the instance, said after the launcher's own answer: `None` where nothing
/// is left to say.
fn found_words(found: &Found, mark: &Mark) -> Option<Sentence> {
    match found {
        Found::NeverAppeared => None,
        Found::Gone { instance } => Some(
            Sentence::new()
                .stated(
                    "it found the instance it started, which had ended when the check looked \
                     again (",
                )
                .sentence(&named(instance, mark))
                .stated("); this check did not end it; ")
                .stated(SAID_AT_THE_END),
        ),
        Found::Left(left) => Some(left_words(left, mark)),
        Found::Unreadable { observed } => {
            let mut words = Sentence::new().stated(
                "a process or a listing that could carry this check's mark could not be read",
            );
            if !observed.is_empty() {
                words = words
                    .stated(", and these were read as matching the rule (")
                    .sentence(&named_all(observed, mark))
                    .stated(")");
            }
            Some(
                words
                    .stated(": none is taken for the instance this check started; ")
                    .stated(SAID_AT_THE_END),
            )
        }
        Found::Several(several) => Some(
            Sentence::new()
                .number(u64::try_from(several.len()).unwrap_or(u64::MAX))
                .stated(" processes were read as matching the rule (")
                .sentence(&named_all(several, mark))
                .stated("): none is taken for the instance this check started; ")
                .stated(SAID_AT_THE_END),
        ),
    }
}

/// What the launcher's own answer says, without the verdict on it.
fn launcher_words(launcher: Exit) -> Sentence {
    match launcher {
        Exit::Succeeded(_) => Sentence::new().stated("the launcher accepted the request"),
        Exit::Failed(said) => failed(&said),
        Exit::Unfinished(Outcome::NotAnswered { waited, stopped }) => Sentence::new()
            .stated("the launcher had not answered after ")
            .number(waited.as_secs())
            .stated(" seconds, so it was asked to stop")
            .stated(if stopped {
                " and it did"
            } else {
                ", which it had not done when this check answered"
            }),
        Exit::Unfinished(Outcome::TimedOut) => {
            Sentence::new().stated("the check did not finish within its time limit")
        }
        Exit::Unfinished(Outcome::NotAttempted { detail }) => detail,
        Exit::Unfinished(_) => Sentence::new().stated("the launcher did not finish"),
    }
}

/// The numbers a process lister's answer gives, where it answered: `None` is a listing that could
/// not be taken, which is not a listing that came back empty.
///
/// The lister answers in two ways only: it succeeded and printed the numbers it matched, every
/// word of them a number and at least one, or it exited with status 1 and printed nothing, which is
/// its way of saying that it matched nothing. Any other failure status, a status the system gave no
/// number for, a failure that printed text, a success that printed nothing or a word that is not a
/// number, and a lister that did not finish, are no listing.
pub(super) fn listed_from(exit: &Exit, code: Option<i32>) -> Option<Vec<u32>> {
    match exit {
        Exit::Succeeded(said) => {
            let numbers = said
                .split_whitespace()
                .map(|word| word.parse().ok())
                .collect::<Option<Vec<u32>>>()?;
            (!numbers.is_empty()).then_some(numbers)
        }
        Exit::Failed(said) if said.trim().is_empty() && code == Some(1) => Some(Vec::new()),
        Exit::Failed(_) | Exit::Unfinished(_) => None,
    }
}

/// What the launch check answers, from the launcher's answer and what became of the instance.
///
/// This check does not end the instance it starts, so no answer of it is a launch that worked and
/// ended: an instance that stays, one that is gone when the check looks again and one that could
/// not be told from another process are all said as what was found, on every path, whether the
/// launcher answered, failed or did not finish in time.
pub(super) fn outcome(
    application: &'static str,
    mark: &Mark,
    launcher: Exit,
    found: &Found,
) -> Outcome {
    let Some(found_said) = found_words(found, mark) else {
        return match launcher {
            Exit::Succeeded(_) => Outcome::NotAttempted {
                detail: Sentence::new()
                    .stated("the launcher accepted a request to start ")
                    .stated(application)
                    .stated(
                        " and no process that this check could tell for the instance it started \
                         was found, so whether it starts here is not established",
                    ),
            },
            Exit::Failed(said) => Outcome::NotAttempted {
                detail: failed(&said),
            },
            Exit::Unfinished(outcome) => outcome,
        };
    };
    let before = match &launcher {
        Exit::Succeeded(_) => Sentence::new()
            .stated("the launcher accepted a request to start ")
            .stated(application),
        _ => launcher_words(launcher),
    };
    Outcome::NotAttempted {
        detail: before.stated(", and ").sentence(&found_said),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::time::Duration;

    use super::*;

    const APPLICATION: &str = "Calculator";
    /// What every answer that names an instance says at its end.
    const SAID_AT_THE_END: &str = "this check asks no application to end; no process it found was \
                                   signalled, and only its own helper programs were ended, with \
                                   their groups";
    const EXECUTABLE: &str = "/System/Applications/Calculator.app/Contents/MacOS/Calculator";
    /// The instant of the mark, in milliseconds, and the start that is later than it.
    const MARK_MS: u64 = 1_700_000_000_000;
    const LATER: u64 = MARK_MS * 1000 + 250_000;

    fn mark() -> Mark {
        Mark::new(4242, MARK_MS)
    }

    fn identity(process: u64, start: u64) -> ProcessStartIdentity {
        ProcessStartIdentity::new(process, ProcessStartSource::MacosProcBsdInfo, start)
    }

    fn calculator() -> Facts {
        Facts {
            executable: EXECUTABLE.to_owned(),
            arguments: vec![EXECUTABLE.to_owned(), mark().text()],
        }
    }

    /// A machine that is only a list the test writes: it answers from what it was given, records
    /// every question, and holds nothing that could reach a process.
    struct Recorder {
        listings: VecDeque<Option<Vec<u32>>>,
        identities: HashMap<u32, VecDeque<Seen>>,
        facts: HashMap<u32, Option<Facts>>,
        states: VecDeque<ProcessState>,
        looks: usize,
        events: Vec<String>,
    }

    impl Recorder {
        /// A machine with a clock that runs out after `looks` questions about the time.
        fn new(looks: usize) -> Self {
            Self {
                listings: VecDeque::new(),
                identities: HashMap::new(),
                facts: HashMap::new(),
                states: VecDeque::new(),
                looks,
                events: Vec::new(),
            }
        }

        fn lists(mut self, listing: Option<Vec<u32>>) -> Self {
            self.listings.push_back(listing);
            self
        }

        /// What reading the process's identity answers, in turn; the last answer repeats.
        fn reads(mut self, process: u32, answers: Vec<Seen>) -> Self {
            self.identities.insert(process, answers.into());
            self
        }

        fn runs(mut self, process: u32, facts: Option<Facts>) -> Self {
            self.facts.insert(process, facts);
            self
        }

        /// What the instance's state reads, in turn; the last answer repeats.
        fn then(mut self, states: Vec<ProcessState>) -> Self {
            self.states = states.into();
            self
        }

        /// One instance that is the whole of what a listing finds and that is read as the
        /// instance, twice, at the same identity.
        fn one_instance(process: u32, looks: usize) -> Self {
            let at = identity(u64::from(process), LATER);
            Self::new(looks)
                .lists(Some(vec![process]))
                .reads(process, vec![Seen::Present(at)])
                .runs(process, Some(calculator()))
        }
    }

    impl Processes for Recorder {
        fn listed(&mut self) -> Option<Vec<u32>> {
            self.events.push("listed".to_owned());
            match self.listings.len() {
                0 => Some(Vec::new()),
                1 => self.listings.front().cloned().flatten(),
                _ => self.listings.pop_front().flatten(),
            }
        }

        fn identity(&mut self, process: u32) -> Seen {
            self.events.push(format!("identity {process}"));
            let Some(answers) = self.identities.get_mut(&process) else {
                return Seen::Gone;
            };
            if answers.len() > 1 {
                answers.pop_front().unwrap_or(Seen::Gone)
            } else {
                answers.front().cloned().unwrap_or(Seen::Gone)
            }
        }

        fn facts(&mut self, process: u32) -> Option<Facts> {
            self.events.push(format!("facts {process}"));
            self.facts.get(&process).cloned().flatten()
        }

        fn state(&mut self, _: &ProcessStartIdentity) -> ProcessState {
            self.events.push("state".to_owned());
            if self.states.len() > 1 {
                self.states.pop_front().expect("a state")
            } else {
                self.states
                    .front()
                    .cloned()
                    .unwrap_or(ProcessState::Running)
            }
        }

        fn expired(&mut self) -> bool {
            if self.looks == 0 {
                return true;
            }
            self.looks -= 1;
            false
        }

        fn pause(&mut self) {
            self.events.push("pause".to_owned());
        }
    }

    /// Nothing could be read, and nothing was read as matching the rule.
    fn unreadable() -> Found {
        Found::Unreadable {
            observed: Vec::new(),
        }
    }

    fn run(recorder: &mut Recorder) -> Found {
        find_instance_with(&mark().text(), APPLICATION, recorder)
    }

    fn said(outcome: &Outcome) -> String {
        match outcome {
            Outcome::Performed { detail } | Outcome::NotAttempted { detail } => {
                detail.as_str().to_owned()
            }
            other => panic!("an outcome with no words of its own: {other:?}"),
        }
    }

    #[test]
    fn a_mark_is_whole_only_in_the_form_this_check_makes_it() {
        assert!(Mark::whole(&mark().text()).is_some());
        assert_eq!(Mark::whole(&mark().text()), Some(mark()));
        for text in [
            "",
            "kalareach-capability-check-",
            "kalareach-capability-check-1",
            "kalareach-capability-check-1-",
            "kalareach-capability-check--5",
            "kalareach-capability-check-a-5",
            "kalareach-capability-check-1-5x",
            "kalareach-capability-check-1-5 ",
            "kalareach-capability-check-1 -5",
            "kalareach-capability-check-+1-5",
            "kalareach-capability-check-01-5",
            "kalareach-capability-check-1-05",
            "kalareach-capability-check-1-5-6",
            "x-kalareach-capability-check-1-5",
            "capability-check-1-5",
        ] {
            assert_eq!(Mark::whole(text), None, "{text:?} is not a whole mark");
        }
    }

    #[test]
    fn a_process_is_accepted_only_when_every_part_of_the_rule_holds() {
        let at = identity(7, LATER);
        assert!(is_the_instance(&at, &calculator(), &mark(), APPLICATION));

        let launcher = Facts {
            executable: "/usr/bin/open".to_owned(),
            arguments: ["open", "-g", "-j", "-n", "-a", "Calculator", "--args"]
                .iter()
                .map(|word| (*word).to_owned())
                .chain([mark().text()])
                .collect(),
        };
        assert!(
            !is_the_instance(&at, &launcher, &mark(), APPLICATION),
            "the launcher carries the whole mark and is not the application"
        );
        let wrapped = Facts {
            executable: EXECUTABLE.to_owned(),
            arguments: vec![EXECUTABLE.to_owned(), format!("{}-1", mark().text())],
        };
        assert!(
            !is_the_instance(&at, &wrapped, &mark(), APPLICATION),
            "a longer word that holds the mark does not carry it"
        );
        let first = Facts {
            executable: EXECUTABLE.to_owned(),
            arguments: vec![EXECUTABLE.to_owned(), mark().text(), "--other".to_owned()],
        };
        assert!(
            !is_the_instance(&at, &first, &mark(), APPLICATION),
            "the mark is the last argument"
        );
        let another = Facts {
            executable: "/Applications/Calculator.app/Contents/MacOS/Other".to_owned(),
            arguments: calculator().arguments,
        };
        assert!(!is_the_instance(&at, &another, &mark(), APPLICATION));
        assert!(
            !is_the_instance(
                &identity(7, LATER - 400_000),
                &calculator(),
                &mark(),
                APPLICATION
            ),
            "an instance that started before the mark was made is not this check's"
        );
        let unit = ProcessStartIdentity::new(7, ProcessStartSource::LinuxProcStat, LATER);
        assert!(
            !is_the_instance(&unit, &calculator(), &mark(), APPLICATION),
            "a start in other units cannot be compared with the mark"
        );
    }

    #[test]
    fn a_listing_is_taken_only_from_a_success_or_the_no_match_status() {
        let said = |text: &str| text.to_owned();
        for (row, (exit, code, listed)) in [
            (Exit::Succeeded(said("12 34")), None, Some(vec![12, 34])),
            (Exit::Succeeded(said("12 x")), None, None),
            (Exit::Succeeded(said("")), None, None),
            (Exit::Failed(said("")), Some(1), Some(Vec::new())),
            (Exit::Failed(said("")), Some(2), None),
            (Exit::Failed(said("")), Some(3), None),
            (Exit::Failed(said("")), None, None),
            (Exit::Failed(said("text")), Some(1), None),
            (Exit::Unfinished(Outcome::TimedOut), None, None),
            (
                Exit::Unfinished(Outcome::NotAnswered {
                    waited: Duration::from_secs(9),
                    stopped: true,
                }),
                None,
                None,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                listed_from(&exit, code),
                listed,
                "row {row}, with status {code:?}"
            );
        }
    }

    #[test]
    fn a_last_argument_is_the_whole_mark_or_it_is_not_the_mark() {
        let text = mark().text();
        let arguments = |words: &[&str]| {
            words
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        assert!(carries_the_mark(&arguments(&[EXECUTABLE, &text]), &mark()));
        for not_the_mark in [
            arguments(&[EXECUTABLE, &format!("other text {text}")]),
            arguments(&[EXECUTABLE, &format!("{text} other")]),
            arguments(&[EXECUTABLE, &text, "x"]),
            arguments(&[EXECUTABLE]),
            Vec::new(),
        ] {
            assert!(
                !carries_the_mark(&not_the_mark, &mark()),
                "{not_the_mark:?} does not end in the whole mark"
            );
        }
    }

    #[test]
    fn one_accepted_instance_is_read_around_its_arguments_and_left_named() {
        let mut recorder = Recorder::one_instance(7, 20).then(vec![ProcessState::Running]);
        let found = run(&mut recorder);
        assert_eq!(
            found,
            Found::Left(Left {
                instance: identity(7, LATER),
                unread: None
            })
        );
        assert_eq!(
            recorder.events,
            ["listed", "identity 7", "facts 7", "identity 7", "state"],
            "the identity, the arguments, the identity again, and one read of the state, and nothing after"
        );
    }

    #[test]
    fn a_process_that_is_not_the_instance_is_never_accepted() {
        let at = identity(7, LATER);
        for facts in [
            Facts {
                executable: "/usr/bin/open".to_owned(),
                arguments: vec![
                    "open".to_owned(),
                    "-g".to_owned(),
                    "--args".to_owned(),
                    mark().text(),
                ],
            },
            Facts {
                executable: EXECUTABLE.to_owned(),
                arguments: vec![EXECUTABLE.to_owned(), format!("{}0", mark().text())],
            },
        ] {
            let mut recorder = Recorder::new(4)
                .lists(Some(vec![7]))
                .reads(7, vec![Seen::Present(at.clone())])
                .runs(7, Some(facts));
            assert_eq!(run(&mut recorder), Found::NeverAppeared);
            assert!(!recorder.events.contains(&"state".to_owned()));
        }
        let early = identity(7, LATER - 400_000);
        let mut recorder = Recorder::new(4)
            .lists(Some(vec![7]))
            .reads(7, vec![Seen::Present(early)])
            .runs(7, Some(calculator()));
        assert_eq!(run(&mut recorder), Found::NeverAppeared);
        assert!(
            !recorder.events.contains(&"state".to_owned()),
            "a start before the mark is not accepted"
        );
    }

    #[test]
    fn a_mark_that_is_not_whole_lists_nothing() {
        let mut recorder = Recorder::one_instance(7, 4);
        let found = find_instance_with("kalareach-capability-check-", APPLICATION, &mut recorder);
        assert_eq!(found, Found::NeverAppeared);
        assert!(recorder.events.is_empty(), "{:?}", recorder.events);
    }

    #[test]
    fn a_number_that_another_process_took_between_the_reads_is_not_accepted() {
        let first = identity(7, LATER);
        let second = identity(7, LATER + 9_000);
        // One look only: the number holds the second identity from then on, and a second look
        // would read it as the instance it then is.
        let mut recorder = Recorder::new(1)
            .lists(Some(vec![7]))
            .reads(7, vec![Seen::Present(first), Seen::Present(second)])
            .runs(7, Some(calculator()));
        assert_eq!(run(&mut recorder), Found::NeverAppeared);
        assert!(!recorder.events.contains(&"state".to_owned()));

        let mut recorder = Recorder::new(1)
            .lists(Some(vec![7]))
            .reads(7, vec![Seen::Present(identity(7, LATER)), Seen::Gone])
            .runs(7, Some(calculator()));
        assert_eq!(run(&mut recorder), Found::NeverAppeared);
        assert!(!recorder.events.contains(&"state".to_owned()));
    }

    #[test]
    fn two_accepted_instances_are_all_named_and_none_is_taken() {
        let mut recorder = Recorder::new(4)
            .lists(Some(vec![7, 8]))
            .reads(7, vec![Seen::Present(identity(7, LATER))])
            .runs(7, Some(calculator()))
            .reads(8, vec![Seen::Present(identity(8, LATER + 5))])
            .runs(8, Some(calculator()));
        let found = run(&mut recorder);
        assert_eq!(
            found,
            Found::Several(vec![identity(7, LATER), identity(8, LATER + 5)])
        );
        assert!(
            !recorder.events.contains(&"state".to_owned()),
            "no state is read of an instance that is not taken"
        );
        let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &found);
        assert!(matches!(answer, Outcome::NotAttempted { .. }), "{answer:?}");
        let words = said(&answer);
        assert!(words.contains("process 7, started at "), "{words}");
        assert!(words.contains("process 8, started at "), "{words}");
        assert!(words.contains(&mark().text()), "{words}");
        assert!(
            words.contains("none is taken for the instance this check started"),
            "{words}"
        );
        assert!(words.contains(SAID_AT_THE_END), "{words}");
    }

    #[test]
    fn an_unreadable_candidate_beside_an_accepted_one_keeps_what_was_read() {
        let mut recorder = Recorder::new(3)
            .lists(Some(vec![7, 8]))
            .reads(7, vec![Seen::Present(identity(7, LATER))])
            .runs(7, Some(calculator()))
            .reads(
                8,
                vec![Seen::Unknown("the platform did not answer".to_owned())],
            );
        let found = run(&mut recorder);
        assert_eq!(
            found,
            Found::Unreadable {
                observed: vec![identity(7, LATER)]
            }
        );
        assert!(!recorder.events.contains(&"state".to_owned()));
        let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &found);
        let words = said(&answer);
        assert!(words.contains("process 7, started at "), "{words}");
        assert!(words.contains(&mark().text()), "{words}");
        assert!(
            words.contains("none is taken for the instance this check started"),
            "{words}"
        );
        assert!(words.contains(SAID_AT_THE_END), "{words}");
    }

    #[test]
    fn a_listing_that_could_not_be_taken_is_not_a_listing_that_came_back_empty() {
        let mut recorder = Recorder::new(3).lists(None);
        assert_eq!(run(&mut recorder), unreadable());
        let mut recorder = Recorder::new(3).lists(Some(Vec::new()));
        assert_eq!(run(&mut recorder), Found::NeverAppeared);
    }

    #[test]
    fn a_candidate_that_cannot_be_read_is_not_a_candidate_that_was_not_there() {
        for recorder in [
            Recorder::new(3).lists(Some(vec![7])).reads(
                7,
                vec![Seen::Unknown("the platform did not answer".to_owned())],
            ),
            Recorder::new(3)
                .lists(Some(vec![7]))
                .reads(7, vec![Seen::Present(identity(7, LATER))])
                .runs(7, None),
        ] {
            let mut recorder = recorder;
            assert_eq!(run(&mut recorder), unreadable());
            assert!(!recorder.events.contains(&"state".to_owned()));
        }
    }

    #[test]
    fn an_identity_that_does_not_carry_the_number_it_was_read_for_is_unreadable() {
        // A number beyond the range of a process number, and another number: neither is the
        // identity of the process that was listed, so neither can be a state read of it.
        for pid in [u64::from(u32::MAX) + 8, 8] {
            let mut recorder = Recorder::new(3)
                .lists(Some(vec![7]))
                .reads(7, vec![Seen::Present(identity(pid, LATER))])
                .runs(7, Some(calculator()));
            assert_eq!(run(&mut recorder), unreadable(), "number {pid}");
            assert!(!recorder.events.contains(&"state".to_owned()));
        }
        // The first read alone carries the wrong number and the second read is right: the first
        // read is unreadable by itself, whatever the second read says.
        for pid in [u64::from(u32::MAX) + 8, 8] {
            let mut recorder = Recorder::new(1)
                .lists(Some(vec![7]))
                .reads(
                    7,
                    vec![
                        Seen::Present(identity(pid, LATER)),
                        Seen::Present(identity(7, LATER)),
                    ],
                )
                .runs(7, Some(calculator()));
            assert_eq!(run(&mut recorder), unreadable(), "first read, number {pid}");
            assert!(!recorder.events.contains(&"state".to_owned()));
        }
    }

    #[test]
    fn a_second_identity_that_does_not_carry_the_number_is_unreadable_alone_and_beside_an_instance()
    {
        // The second read of the listed process answers with another number, or one beyond the range
        // of a process number: that is a read that failed, and not a process that changed.
        for pid in [u64::from(u32::MAX) + 8, 8] {
            let mut recorder = Recorder::new(1)
                .lists(Some(vec![7]))
                .reads(
                    7,
                    vec![
                        Seen::Present(identity(7, LATER)),
                        Seen::Present(identity(pid, LATER)),
                    ],
                )
                .runs(7, Some(calculator()));
            assert_eq!(run(&mut recorder), unreadable(), "alone, number {pid}");
            assert!(!recorder.events.contains(&"state".to_owned()));

            // Beside an accepted candidate, the unread one keeps the answer from naming the other
            // as the only instance.
            let mut recorder = Recorder::new(1)
                .lists(Some(vec![7, 9]))
                .reads(7, vec![Seen::Present(identity(7, LATER))])
                .runs(7, Some(calculator()))
                .reads(
                    9,
                    vec![
                        Seen::Present(identity(9, LATER)),
                        Seen::Present(identity(pid, LATER)),
                    ],
                )
                .runs(9, Some(calculator()));
            assert_eq!(
                run(&mut recorder),
                Found::Unreadable {
                    observed: vec![identity(7, LATER)]
                },
                "beside an instance, number {pid}"
            );
            assert!(!recorder.events.contains(&"state".to_owned()));
        }
    }

    #[test]
    fn an_accepted_instance_that_stays_is_left_open_and_named() {
        let mut recorder = Recorder::one_instance(7, 12);
        let found = run(&mut recorder);
        let Found::Left(left) = &found else {
            panic!("an instance that stays is left: {found:?}");
        };
        assert_eq!(left.instance, identity(7, LATER));
        let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &found);
        assert!(matches!(answer, Outcome::NotAttempted { .. }), "{answer:?}");
        let words = said(&answer);
        assert!(words.contains("process 7, started at "), "{words}");
        assert!(words.contains(&mark().text()), "{words}");
        assert!(words.contains(SAID_AT_THE_END), "{words}");
    }

    #[test]
    fn an_accepted_instance_is_left_unless_a_read_says_it_ended() {
        let mut recorder = Recorder::one_instance(7, 6).then(vec![ProcessState::Running]);
        let found = run(&mut recorder);
        assert!(
            matches!(&found, Found::Left(left) if left.unread.is_none()),
            "{found:?}"
        );

        let mut recorder = Recorder::one_instance(7, 6).then(vec![ProcessState::Unknown {
            detail: "the platform did not answer".to_owned(),
        }]);
        let found = run(&mut recorder);
        assert!(
            matches!(&found, Found::Left(left) if left.unread.is_some()),
            "a state that could not be read is not an instance that went: {found:?}"
        );

        let mut recorder = Recorder::one_instance(7, 6).then(vec![ProcessState::Ended]);
        assert_eq!(
            run(&mut recorder),
            Found::Gone {
                instance: identity(7, LATER)
            }
        );
    }

    #[test]
    fn no_answer_of_the_launch_check_reads_as_a_launch_that_worked() {
        // This check does not end its instance, so an instance that is gone when it looks again is
        // not a launch and an end that it made: the answer establishes nothing.
        for found in [
            Found::Gone {
                instance: identity(7, LATER),
            },
            Found::NeverAppeared,
            unreadable(),
            Found::Several(vec![identity(7, LATER), identity(8, LATER)]),
            Found::Left(Left {
                instance: identity(7, LATER),
                unread: None,
            }),
        ] {
            let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &found);
            assert!(
                matches!(answer, Outcome::NotAttempted { .. }),
                "{found:?} gave {answer:?}"
            );
        }
    }

    #[test]
    fn an_instance_found_gone_is_named_and_the_words_say_the_check_did_not_end_it() {
        let gone = Found::Gone {
            instance: identity(7, LATER),
        };
        for launcher in [
            Exit::Succeeded(String::new()),
            Exit::Failed("it broke".to_owned()),
            Exit::Unfinished(Outcome::TimedOut),
        ] {
            let answer = outcome(APPLICATION, &mark(), launcher, &gone);
            assert!(matches!(answer, Outcome::NotAttempted { .. }), "{answer:?}");
            let words = said(&answer);
            assert!(words.contains("process 7, started at "), "{words}");
            assert!(words.contains(&mark().text()), "{words}");
            assert!(
                words.contains("had ended when the check looked again"),
                "{words}"
            );
            assert!(words.contains("this check did not end it"), "{words}");
            assert!(words.contains(SAID_AT_THE_END), "{words}");
        }
    }

    #[test]
    fn an_instance_the_launcher_did_not_report_is_still_named_when_the_launcher_failed_or_ran_out()
    {
        let left = Found::Left(Left {
            instance: identity(7, LATER),
            unread: None,
        });
        for launcher in [
            Exit::Failed("it broke".to_owned()),
            Exit::Unfinished(Outcome::TimedOut),
            Exit::Unfinished(Outcome::NotAnswered {
                waited: Duration::from_secs(9),
                stopped: true,
            }),
        ] {
            let answer = outcome(APPLICATION, &mark(), launcher, &left);
            assert!(matches!(answer, Outcome::NotAttempted { .. }), "{answer:?}");
            let words = said(&answer);
            assert!(words.contains("process 7, started at "), "{words}");
            assert!(words.contains(&mark().text()), "{words}");
            assert!(words.contains(SAID_AT_THE_END), "{words}");
            assert!(
                !words.contains("it broke"),
                "what the platform said is withheld: {words}"
            );
        }
        let words = said(&outcome(
            APPLICATION,
            &mark(),
            Exit::Unfinished(Outcome::NotAnswered {
                waited: Duration::from_secs(9),
                stopped: true,
            }),
            &left,
        ));
        assert!(words.contains("9 seconds"), "{words}");
        for (stopped, said_so) in [
            (true, "asked to stop and it did"),
            (false, "which it had not done when this check answered"),
        ] {
            let words = said(&outcome(
                APPLICATION,
                &mark(),
                Exit::Unfinished(Outcome::NotAnswered {
                    waited: Duration::from_secs(9),
                    stopped,
                }),
                &left,
            ));
            assert!(words.contains(said_so), "{words}");
        }
        let words = said(&outcome(
            APPLICATION,
            &mark(),
            Exit::Failed("it broke".to_owned()),
            &unreadable(),
        ));
        assert!(words.contains(SAID_AT_THE_END), "{words}");
    }

    #[test]
    fn a_launcher_that_did_not_answer_and_left_nothing_keeps_its_own_answer() {
        let answer = outcome(
            APPLICATION,
            &mark(),
            Exit::Unfinished(Outcome::TimedOut),
            &Found::NeverAppeared,
        );
        assert_eq!(answer, Outcome::TimedOut);
        let answer = outcome(
            APPLICATION,
            &mark(),
            Exit::Failed("it broke".to_owned()),
            &Found::NeverAppeared,
        );
        assert!(matches!(answer, Outcome::NotAttempted { .. }));
        assert!(said(&answer).starts_with("the facility exited with a failure"));
    }

    #[test]
    fn the_words_say_only_what_the_check_could_tell_of_the_instance() {
        // A launcher that accepted the request and a check that found nothing it could tell for the
        // instance: a hidden instance may stand that the check's rule did not accept, so the words
        // say what the check did not find and not that no process of the application appeared.
        let words = said(&outcome(
            APPLICATION,
            &mark(),
            Exit::Succeeded(String::new()),
            &Found::NeverAppeared,
        ));
        assert!(
            words.contains(
                "no process that this check could tell for the instance it started was found"
            ),
            "{words}"
        );
        assert!(!words.contains("no process of it appeared"), "{words}");

        // An instance whose state could not be read says that, and keeps the platform's words apart.
        let left = Found::Left(Left {
            instance: identity(7, LATER),
            unread: Some("the platform did not answer".to_owned()),
        });
        let words = said(&outcome(
            APPLICATION,
            &mark(),
            Exit::Succeeded(String::new()),
            &left,
        ));
        assert!(
            words.contains(", and whether it still runs could not be read: "),
            "{words}"
        );
    }
}
