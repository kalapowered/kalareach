//! The instance the launch check starts: how it is found among the processes of the machine, when
//! it counts as the one this check started, what happens to it, and what the answer says.
//!
//! Everything here is a function over data. The machine is reached through [`Processes`], so the
//! rules run here against a recorder, and nothing in this module can reach a real process: it has
//! no way to signal one and no way to end one. The one place a request to end an instance leaves
//! this module is [`Processes::request_to_end`], and the request it describes is addressed to one
//! instance by its identity, never to a process found by its name or by part of its command line.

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
    /// The process's own arguments, the first being the program's name, separated by spaces.
    pub(super) arguments: String,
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

/// What became of the request to end the instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Request {
    /// The request was made.
    #[allow(dead_code, reason = "made by a platform that has a request to make")]
    Made,
    /// The request was made and refused, in these words of the platform's.
    #[allow(dead_code, reason = "made by a platform that has a request to make")]
    Refused(String),
    /// No request was made, because this build has no way to make one.
    NotMade,
    /// No request was made, because the instance's identity could not be read again just before
    /// it, in these words of the platform's.
    NotChecked(String),
}

/// The processes of the machine, as far as the launch check looks at them, and the one request it
/// makes of one of them.
pub(super) trait Processes {
    /// The numbers of the processes whose command line holds this check's mark, where the platform
    /// answered. `None` is a listing that could not be taken, which is not a listing that came back
    /// empty: one says nothing is there and the other says nobody looked.
    fn listed(&mut self) -> Option<Vec<u32>>;
    /// One process's identity.
    fn identity(&mut self, process: u32) -> Seen;
    /// What one process runs and was given, where the platform answered.
    fn facts(&mut self, process: u32) -> Option<Facts>;
    /// Asks the instance with this identity to end, in the way a person quits an application.
    fn request_to_end(&mut self, instance: &ProcessStartIdentity) -> Request;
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
    /// What became of the request to end it.
    pub(super) request: Request,
    /// What was last read of it: `None` where it was running, or the platform's words where it
    /// could not be read.
    pub(super) unread: Option<String>,
}

/// What became of the instance the launch check started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    /// The instance is gone, as a read of its identity says: no process holds its number, or one
    /// that started at another time does.
    Gone {
        /// The instance.
        instance: ProcessStartIdentity,
        /// Whether this check had asked it to end before it was found gone.
        asked: bool,
    },
    /// One instance was accepted and it is still there.
    Left(Left),
    /// No process that is the instance this check started appeared.
    NeverAppeared,
    /// A listing or a process could not be read, and nothing else was found.
    Unreadable,
    /// More than one process was accepted as the instance, so none was asked to end.
    Several(usize),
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
/// A longer word that contains the mark, a mark in the middle of the arguments and a mark inside a
/// quoted command are not the mark as an argument of the process itself.
fn carries_the_mark(arguments: &str, mark: &Mark) -> bool {
    arguments
        .split_whitespace()
        .next_back()
        .is_some_and(|last| last == mark.text())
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
    let before = match processes.identity(process) {
        Seen::Present(identity) => identity,
        Seen::Gone => return Candidate::Another,
        Seen::Unknown(_) => return Candidate::Unread,
    };
    let facts = processes.facts(process);
    match processes.identity(process) {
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

/// Looks for the instance this check started, and asks it to end.
///
/// The listing chooses nothing: it is where candidates come from. A candidate is the instance only
/// when [`is_the_instance`] says so on a read that two reads of its identity enclose, and exactly one
/// is. With none, nothing is asked. With two or more, or where one candidate could not be read, no
/// instance is known to be the only one, so none is asked and the instance stays open.
///
/// The instance is asked to end only if its identity, read once more just before, is the one kept.
/// It is gone only when a read says so, by no process holding its number or by another that started
/// at another time; a read that failed says nothing, and the instance stays unresolved.
pub(super) fn end_marked_with(
    mark: &str,
    application: &str,
    processes: &mut dyn Processes,
) -> Ended {
    let Some(mark) = Mark::whole(mark) else {
        return Ended::NeverAppeared;
    };
    let mut unreadable = false;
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
                            return end_instance(processes, instance);
                        }
                    }
                    (several, _) if several > 1 => return Ended::Several(several),
                    (_, true) => unreadable = true,
                    _ => {}
                }
            }
        }
        processes.pause();
    }
    if unreadable {
        Ended::Unreadable
    } else {
        Ended::NeverAppeared
    }
}

/// Asks the one accepted instance to end and waits for the answer.
fn end_instance(processes: &mut dyn Processes, instance: ProcessStartIdentity) -> Ended {
    let process = u32::try_from(instance.pid.get()).unwrap_or(u32::MAX);
    let request = match processes.identity(process) {
        Seen::Present(now) if now == instance => processes.request_to_end(&instance),
        Seen::Present(_) | Seen::Gone => {
            return Ended::Gone {
                instance,
                asked: false,
            };
        }
        Seen::Unknown(detail) => Request::NotChecked(detail),
    };
    let asked = request == Request::Made;
    loop {
        let unread = match processes.state(&instance) {
            ProcessState::Ended => return Ended::Gone { instance, asked },
            ProcessState::Running => None,
            ProcessState::Unknown { detail } => Some(detail),
        };
        // Asked to end is not ended, and a state this check could not read is not a state that
        // says it ended: only an answer settles it. Where no request was made there is nothing to
        // wait for.
        if !asked || processes.expired() {
            return Ended::Left(Left {
                instance,
                request,
                unread,
            });
        }
        processes.pause();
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

/// What the instance's standing is, where it was left.
fn left_words(left: &Left, mark: &Mark) -> Sentence {
    let mut words = Sentence::new()
        .stated("it left a hidden instance open (")
        .sentence(&named(&left.instance, mark))
        .stated("): ");
    words = match &left.request {
        Request::Made => words.stated("it was asked to end and it has not"),
        Request::Refused(said) => words
            .stated("the request to end it was refused: ")
            .withheld(ContentClass::Message, said),
        Request::NotMade => words.stated("no request to end it was made"),
        Request::NotChecked(said) => words
            .stated(
                "its identity could not be read again just before the request, so none was \
                 made: ",
            )
            .withheld(ContentClass::Message, said),
    };
    if let Some(said) = &left.unread {
        words = words
            .stated(", and whether it still runs could not be read: ")
            .withheld(ContentClass::Message, said);
    }
    words.stated(". Nothing was signalled")
}

/// What the check found of the instance, said after the launcher's own answer: `None` where nothing
/// is left to say.
fn found_words(ended: &Ended, mark: &Mark) -> Option<Sentence> {
    match ended {
        Ended::NeverAppeared => None,
        Ended::Gone { instance, asked } => Some(
            Sentence::new()
                .stated(if *asked {
                    "it found and ended the instance it started ("
                } else {
                    "it found the instance it started, which had ended before it was asked to ("
                })
                .sentence(&named(instance, mark))
                .stated(")"),
        ),
        Ended::Left(left) => Some(left_words(left, mark)),
        Ended::Unreadable => Some(Sentence::new().stated(
            "a process or a listing that could carry this check's mark could not be read, so \
             nothing was asked to end and nothing was signalled",
        )),
        Ended::Several(count) => Some(
            Sentence::new()
                .number(u64::try_from(*count).unwrap_or(u64::MAX))
                .stated(
                    " processes were taken for the instance it started, so none was asked to \
                     end and nothing was signalled",
                ),
        ),
    }
}

/// What the launcher's own answer says, without the verdict on it.
fn launcher_words(launcher: Exit) -> Sentence {
    match launcher {
        Exit::Succeeded(_) => Sentence::new().stated("the launcher accepted the request"),
        Exit::Failed(said) => failed(&said),
        Exit::Unfinished(Outcome::NotAnswered { waited, .. }) => Sentence::new()
            .stated("the launcher had not answered after ")
            .number(waited.as_secs())
            .stated(" seconds"),
        Exit::Unfinished(Outcome::TimedOut) => {
            Sentence::new().stated("the check did not finish within its time limit")
        }
        Exit::Unfinished(Outcome::NotAttempted { detail }) => detail,
        Exit::Unfinished(_) => Sentence::new().stated("the launcher did not finish"),
    }
}

/// What the launch check answers, from the launcher's answer and what became of the instance.
///
/// An instance that was started and is gone is a launch that worked. An instance that stays, or
/// that could not be told from another process, is not: the answer says what was left, and it says
/// so on every path, whether the launcher answered, failed or did not finish in time.
pub(super) fn outcome(
    application: &'static str,
    mark: &Mark,
    launcher: Exit,
    ended: &Ended,
) -> Outcome {
    if let (Exit::Succeeded(_), Ended::Gone { instance, asked }) = (&launcher, ended) {
        return Outcome::Performed {
            detail: Sentence::new()
                .stated("it started a new hidden instance of ")
                .stated(application)
                .stated(if *asked {
                    " and ended the one instance it started ("
                } else {
                    ", which had ended before it was asked to ("
                })
                .sentence(&named(instance, mark))
                .stated(")"),
        };
    }
    let Some(found) = found_words(ended, mark) else {
        return match launcher {
            Exit::Succeeded(_) => Outcome::NotAttempted {
                detail: Sentence::new()
                    .stated("the launcher accepted a request to start ")
                    .stated(application)
                    .stated(
                        " and no process of it appeared, so whether it starts here is not \
                         established",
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
        detail: before.stated(", and ").sentence(&found),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::time::Duration;

    use super::*;

    const APPLICATION: &str = "Calculator";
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
            arguments: format!("{EXECUTABLE} {}", mark().text()),
        }
    }

    /// A machine that is only a list the test writes: it answers from what it was given, records
    /// every question and every request, and holds nothing that could reach a process.
    struct Recorder {
        listings: VecDeque<Option<Vec<u32>>>,
        identities: HashMap<u32, VecDeque<Seen>>,
        facts: HashMap<u32, Option<Facts>>,
        states: VecDeque<ProcessState>,
        answer: Request,
        looks: usize,
        events: Vec<String>,
        requests: Vec<ProcessStartIdentity>,
    }

    impl Recorder {
        /// A machine with a clock that runs out after `looks` questions about the time.
        fn new(looks: usize) -> Self {
            Self {
                listings: VecDeque::new(),
                identities: HashMap::new(),
                facts: HashMap::new(),
                states: VecDeque::new(),
                answer: Request::Made,
                looks,
                events: Vec::new(),
                requests: Vec::new(),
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

        fn answers(mut self, answer: Request) -> Self {
            self.answer = answer;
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

        fn request_to_end(&mut self, instance: &ProcessStartIdentity) -> Request {
            self.events.push("request".to_owned());
            self.requests.push(instance.clone());
            self.answer.clone()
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

    fn run(recorder: &mut Recorder) -> Ended {
        end_marked_with(&mark().text(), APPLICATION, recorder)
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
            arguments: format!("open -g -j -n -a Calculator --args {}", mark().text()),
        };
        assert!(
            !is_the_instance(&at, &launcher, &mark(), APPLICATION),
            "the launcher carries the whole mark and is not the application"
        );
        let wrapped = Facts {
            executable: EXECUTABLE.to_owned(),
            arguments: format!("{EXECUTABLE} {}-1", mark().text()),
        };
        assert!(
            !is_the_instance(&at, &wrapped, &mark(), APPLICATION),
            "a longer word that holds the mark does not carry it"
        );
        let first = Facts {
            executable: EXECUTABLE.to_owned(),
            arguments: format!("{EXECUTABLE} {} --other", mark().text()),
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
    fn one_accepted_instance_is_read_around_its_arguments_then_asked_once_by_its_identity() {
        let mut recorder = Recorder::one_instance(7, 20).then(vec![
            ProcessState::Running,
            ProcessState::Running,
            ProcessState::Ended,
        ]);
        let ended = run(&mut recorder);
        assert_eq!(
            ended,
            Ended::Gone {
                instance: identity(7, LATER),
                asked: true
            }
        );
        assert_eq!(recorder.requests, vec![identity(7, LATER)]);
        let reads = recorder
            .events
            .iter()
            .filter(|event| event.starts_with("identity") || event.starts_with("facts"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            reads,
            ["identity 7", "facts 7", "identity 7", "identity 7"],
            "the identity, then the arguments, then the identity, then the identity again before the request"
        );
    }

    #[test]
    fn a_process_that_is_not_the_instance_is_never_asked() {
        let at = identity(7, LATER);
        for facts in [
            Facts {
                executable: "/usr/bin/open".to_owned(),
                arguments: format!("open -g --args {}", mark().text()),
            },
            Facts {
                executable: EXECUTABLE.to_owned(),
                arguments: format!("{EXECUTABLE} {}0", mark().text()),
            },
        ] {
            let mut recorder = Recorder::new(4)
                .lists(Some(vec![7]))
                .reads(7, vec![Seen::Present(at.clone())])
                .runs(7, Some(facts));
            assert_eq!(run(&mut recorder), Ended::NeverAppeared);
            assert!(recorder.requests.is_empty());
        }
        let early = identity(7, LATER - 400_000);
        let mut recorder = Recorder::new(4)
            .lists(Some(vec![7]))
            .reads(7, vec![Seen::Present(early)])
            .runs(7, Some(calculator()));
        assert_eq!(run(&mut recorder), Ended::NeverAppeared);
        assert!(
            recorder.requests.is_empty(),
            "a start before the mark is not accepted"
        );
    }

    #[test]
    fn a_mark_that_is_not_whole_lists_nothing_and_asks_nothing() {
        let mut recorder = Recorder::one_instance(7, 4);
        let ended = end_marked_with("kalareach-capability-check-", APPLICATION, &mut recorder);
        assert_eq!(ended, Ended::NeverAppeared);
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
        assert_eq!(run(&mut recorder), Ended::NeverAppeared);
        assert!(recorder.requests.is_empty());

        let mut recorder = Recorder::new(1)
            .lists(Some(vec![7]))
            .reads(7, vec![Seen::Present(identity(7, LATER)), Seen::Gone])
            .runs(7, Some(calculator()));
        assert_eq!(run(&mut recorder), Ended::NeverAppeared);
        assert!(recorder.requests.is_empty());
    }

    #[test]
    fn an_instance_whose_identity_changes_before_the_request_is_not_asked() {
        let kept = identity(7, LATER);
        for later in [Seen::Gone, Seen::Present(identity(7, LATER + 9_000))] {
            let mut recorder = Recorder::new(8)
                .lists(Some(vec![7]))
                .reads(
                    7,
                    vec![
                        Seen::Present(kept.clone()),
                        Seen::Present(kept.clone()),
                        later,
                    ],
                )
                .runs(7, Some(calculator()));
            assert_eq!(
                run(&mut recorder),
                Ended::Gone {
                    instance: kept.clone(),
                    asked: false
                }
            );
            assert!(recorder.requests.is_empty());
        }
    }

    #[test]
    fn an_identity_that_cannot_be_read_before_the_request_leaves_the_instance_unresolved() {
        let kept = identity(7, LATER);
        let mut recorder = Recorder::new(8)
            .lists(Some(vec![7]))
            .reads(
                7,
                vec![
                    Seen::Present(kept.clone()),
                    Seen::Present(kept.clone()),
                    Seen::Unknown("the platform did not answer".to_owned()),
                ],
            )
            .runs(7, Some(calculator()));
        let ended = run(&mut recorder);
        assert!(
            recorder.requests.is_empty(),
            "no request without the identity"
        );
        let Ended::Left(left) = ended else {
            panic!("an unread identity is not an instance that went: {ended:?}");
        };
        assert_eq!(left.instance, kept);
        assert!(matches!(left.request, Request::NotChecked(_)), "{left:?}");
    }

    #[test]
    fn two_accepted_instances_ask_none() {
        let mut recorder = Recorder::new(4)
            .lists(Some(vec![7, 8]))
            .reads(7, vec![Seen::Present(identity(7, LATER))])
            .runs(7, Some(calculator()))
            .reads(8, vec![Seen::Present(identity(8, LATER + 5))])
            .runs(8, Some(calculator()));
        assert_eq!(run(&mut recorder), Ended::Several(2));
        assert!(recorder.requests.is_empty());
    }

    #[test]
    fn an_unreadable_candidate_beside_an_accepted_one_asks_none() {
        let mut recorder = Recorder::new(3)
            .lists(Some(vec![7, 8]))
            .reads(7, vec![Seen::Present(identity(7, LATER))])
            .runs(7, Some(calculator()))
            .reads(
                8,
                vec![Seen::Unknown("the platform did not answer".to_owned())],
            );
        assert_eq!(run(&mut recorder), Ended::Unreadable);
        assert!(recorder.requests.is_empty());
    }

    #[test]
    fn a_listing_that_could_not_be_taken_is_not_a_listing_that_came_back_empty() {
        let mut recorder = Recorder::new(3).lists(None);
        assert_eq!(run(&mut recorder), Ended::Unreadable);
        let mut recorder = Recorder::new(3).lists(Some(Vec::new()));
        assert_eq!(run(&mut recorder), Ended::NeverAppeared);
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
            assert_eq!(run(&mut recorder), Ended::Unreadable);
            assert!(recorder.requests.is_empty());
        }
    }

    #[test]
    fn a_refused_request_leaves_the_instance_and_the_answer_is_not_a_launch_that_worked() {
        let mut recorder = Recorder::one_instance(7, 12)
            .answers(Request::Refused("not allowed".to_owned()))
            .then(vec![ProcessState::Running]);
        let ended = run(&mut recorder);
        let Ended::Left(left) = &ended else {
            panic!("a refused request leaves the instance: {ended:?}");
        };
        assert!(matches!(left.request, Request::Refused(_)));
        assert_eq!(
            recorder.requests.len(),
            1,
            "one request, and no wait for what was refused"
        );
        let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &ended);
        assert!(matches!(answer, Outcome::NotAttempted { .. }), "{answer:?}");
        let words = said(&answer);
        assert!(words.contains("process 7, started at "), "{words}");
        assert!(words.contains(&mark().text()), "{words}");
        assert!(words.contains("Nothing was signalled"), "{words}");
        assert!(
            !words.contains("not allowed"),
            "what the platform said is withheld: {words}"
        );
    }

    #[test]
    fn where_no_request_can_be_made_the_instance_is_left_open_and_named() {
        let mut recorder = Recorder::one_instance(7, 12).answers(Request::NotMade);
        let ended = run(&mut recorder);
        let Ended::Left(left) = &ended else {
            panic!("an instance nobody could ask is left: {ended:?}");
        };
        assert_eq!(left.request, Request::NotMade);
        let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &ended);
        assert!(matches!(answer, Outcome::NotAttempted { .. }), "{answer:?}");
        assert!(said(&answer).contains("no request to end it was made"));
    }

    #[test]
    fn an_instance_asked_to_end_that_stays_is_left_and_one_that_goes_is_gone() {
        let mut recorder = Recorder::one_instance(7, 6).then(vec![ProcessState::Running]);
        let ended = run(&mut recorder);
        assert!(
            matches!(&ended, Ended::Left(left) if left.request == Request::Made && left.unread.is_none()),
            "{ended:?}"
        );

        let mut recorder = Recorder::one_instance(7, 6).then(vec![ProcessState::Unknown {
            detail: "the platform did not answer".to_owned(),
        }]);
        let ended = run(&mut recorder);
        assert!(
            matches!(&ended, Ended::Left(left) if left.unread.is_some()),
            "a state that could not be read is not an instance that went: {ended:?}"
        );

        let mut recorder = Recorder::one_instance(7, 6).then(vec![
            ProcessState::Unknown {
                detail: "the platform did not answer".to_owned(),
            },
            ProcessState::Ended,
        ]);
        assert!(matches!(
            run(&mut recorder),
            Ended::Gone { asked: true, .. }
        ));
    }

    #[test]
    fn a_launch_that_started_and_ended_is_the_only_one_that_worked() {
        let gone = Ended::Gone {
            instance: identity(7, LATER),
            asked: true,
        };
        let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &gone);
        assert!(matches!(answer, Outcome::Performed { .. }), "{answer:?}");
        for ended in [
            Ended::NeverAppeared,
            Ended::Unreadable,
            Ended::Several(2),
            Ended::Left(Left {
                instance: identity(7, LATER),
                request: Request::Made,
                unread: None,
            }),
        ] {
            let answer = outcome(APPLICATION, &mark(), Exit::Succeeded(String::new()), &ended);
            assert!(
                matches!(answer, Outcome::NotAttempted { .. }),
                "{ended:?} gave {answer:?}"
            );
        }
    }

    #[test]
    fn an_instance_the_launcher_did_not_report_is_still_named_when_the_launcher_failed_or_ran_out()
    {
        let left = Ended::Left(Left {
            instance: identity(7, LATER),
            request: Request::NotMade,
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
            assert!(words.contains("no request to end it was made"), "{words}");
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
        let words = said(&outcome(
            APPLICATION,
            &mark(),
            Exit::Failed("it broke".to_owned()),
            &Ended::Unreadable,
        ));
        assert!(words.contains("nothing was asked to end"), "{words}");
    }

    #[test]
    fn a_launcher_that_did_not_answer_and_left_nothing_keeps_its_own_answer() {
        let answer = outcome(
            APPLICATION,
            &mark(),
            Exit::Unfinished(Outcome::TimedOut),
            &Ended::NeverAppeared,
        );
        assert_eq!(answer, Outcome::TimedOut);
        let answer = outcome(
            APPLICATION,
            &mark(),
            Exit::Failed("it broke".to_owned()),
            &Ended::NeverAppeared,
        );
        assert!(matches!(answer, Outcome::NotAttempted { .. }));
        assert!(said(&answer).starts_with("the facility exited with a failure"));
    }
}
