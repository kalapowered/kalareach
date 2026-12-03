//! The start check of the security library, made once by a program that calls it.
//!
//! A program that makes the check stops before it does any work of its own when the library cannot
//! start, and says so in plain words. [`start`] is the one place that makes the check for a
//! program. A program calls it after the steps named below for that program and before its
//! commands read, write or connect, and stops with the failure's
//! [`status`](StartFailure::status) and [`sentence`](StartFailure::sentence) when it returns an
//! error. A failed start is cached for the life of the process, so asking again cannot succeed: the
//! person's way on is to run the program again.
//!
//! `kr`, the session worker, the plugin host, the description process and the control daemon call
//! it. The other programs of a release, `kr-hook` and `kr-attach-guard`, do not: each starts the
//! library at the first call that needs it, if it makes one. Each of the five that call it does so
//! after the steps named here, none of which needs the library, and before its own work:
//!
//! - `kr` after it has taken its release hold, read its arguments, built its runtime and, for a
//!   package manager's copy, handed some commands to the store's current release: the ones that
//!   recover from a release the current one refuses (`kr host rollback`, `kr host versions` and
//!   `kr doctor`) and the two that read the host's policy before any release is switched to
//!   (`kr host update --automatic` and `kr host update --policy`); and before it admits itself to a
//!   store or runs any other command;
//! - the worker after it has become a session leader, taken its release hold and read its
//!   arguments, and before it connects to anything;
//! - the plugin host after it has read its arguments, built its runtime and connected to the
//!   launcher that started it, which is waiting on that connection and is told why the host stops,
//!   and before it makes a key, a folder or an endpoint;
//! - the description process after it has read its arguments, and before it verifies a profile (it
//!   answers `--version`, given alone, before it reads its arguments, and a usage mistake before
//!   the call);
//! - the control daemon after it has read its arguments, put itself in a session of its own when it
//!   is asked to (`--own-session`, which the standalone start passes and a service manager's start
//!   does not), taken its release hold and read its manifest, and before it builds its runtime or
//!   makes a socket, a lock, a store or an identity. Its starter mode, which only creates the
//!   daemon on Windows (the daemon refuses it elsewhere), makes no call. When the start fails the
//!   daemon writes three lines to its log in one write and stops: its sentence for the host, the
//!   library's own account of the failure, and a last line that the command which started it reads
//!   back. A short write can leave part of them, and a part is not that last line.
//!
//! The sentences live here and nowhere else, so that each program that calls it says the same thing
//! in the same words.

use std::fmt;

use crate::error::{CryptoError, Result};
use crate::sodium;

/// The exit status of a program that stopped because its security library did not start.
///
/// It is `EX_UNAVAILABLE` of the `sysexits` family. No other program of the release uses it for
/// another cause.
pub const EXIT: u8 = 69;

/// What happened, in one sentence, without the full stop that ends it: a sentence adds it, and a
/// line that carries the cause and goes on does not.
macro_rules! cause {
    () => {
        "This copy of KalaReach cannot start its security library, so it did not run and changed \
         nothing"
    };
}

/// What a person can do, for a command typed at a terminal.
macro_rules! ask_command {
    () => {
        "You can run the command again; if this message comes back, get help at \
         reach.kala.to/support."
    };
}

/// What a person can do, for the host or a part of it that the host starts.
macro_rules! ask_host {
    () => {
        "You can start the host again; if this message comes back, get help at \
         reach.kala.to/support."
    };
}

/// What a person can do, for a session's own program, which a person never starts by hand.
macro_rules! ask_session {
    () => {
        "You can create the session again; if this message comes back, get help at \
         reach.kala.to/support."
    };
}

const SENTENCE_COMMAND: &str = concat!(cause!(), ". ", ask_command!());
const SENTENCE_HOST: &str = concat!(cause!(), ". ", ask_host!());
const SENTENCE_SESSION: &str = concat!(cause!(), ". ", ask_session!());

/// How a program is started, which decides what its person can do about a failed start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// A command a person types.
    Command,
    /// The host, or a part of it that the host starts.
    Host,
    /// A session's own program, which a person never starts by hand.
    Session,
}

/// A start that did not succeed.
///
/// What caused it is not for a caller to branch on: a program that stops for one cause and goes on
/// for another would run without its library. A caller reads only the status, the sentence and the
/// detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFailure {
    reason: Reason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Reason {
    /// The library did not start, or does not match this wrapper.
    Library(CryptoError),
    /// A test build found a library call that came before the start check.
    #[cfg(feature = "testing")]
    CalledBefore,
}

impl StartFailure {
    /// The exit status the program ends with.
    #[must_use]
    pub const fn status(&self) -> u8 {
        match self.reason {
            Reason::Library(_) => EXIT,
            #[cfg(feature = "testing")]
            Reason::CalledBefore => seam::EXIT_ORDER,
        }
    }

    /// The words a person reads: what happened and what to do, for the way the program is started.
    #[must_use]
    pub const fn sentence(&self, ask: Ask) -> &'static str {
        match self.reason {
            Reason::Library(_) => match ask {
                Ask::Command => SENTENCE_COMMAND,
                Ask::Host => SENTENCE_HOST,
                Ask::Session => SENTENCE_SESSION,
            },
            #[cfg(feature = "testing")]
            Reason::CalledBefore => seam::ORDER_SENTENCE,
        }
    }

    /// The library's own account of the failure, for a log and for the line under the sentence.
    #[must_use]
    pub fn detail(&self) -> String {
        match &self.reason {
            Reason::Library(error) => error.to_string(),
            #[cfg(feature = "testing")]
            Reason::CalledBefore => seam::ORDER_DETAIL.to_owned(),
        }
    }
}

/// The words of a failed start, in the two parts a program that did not make the start itself
/// needs to say them: the command line that started a control daemon whose start failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Words {
    /// What happened, without the full stop that ends it in a sentence, so that a line can carry
    /// it and go on.
    pub cause: &'static str,
    /// What a person can do, for the way the program that failed is started.
    pub ask: &'static str,
}

/// The words of a failed start of the library, for a reader that has no failure of its own. A
/// [`StartFailure`] says `cause`, a full stop and `ask` as its [`sentence`](StartFailure::sentence),
/// and both are made from the same text, so no sentence is written twice.
#[must_use]
pub const fn words(ask: Ask) -> Words {
    Words {
        cause: cause!(),
        ask: match ask {
            Ask::Command => ask_command!(),
            Ask::Host => ask_host!(),
            Ask::Session => ask_session!(),
        },
    }
}

impl fmt::Display for StartFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail())
    }
}

impl std::error::Error for StartFailure {}

/// Starts the security library, or says why it cannot start.
///
/// A program calls this once, after the steps that the module's notes name for it and before its
/// own work reads, writes or connects, and stops when it fails. `kr`, the session worker, the
/// plugin host, the description process and the control daemon call it. A second call in one
/// process only asks an already started library, and in a test build it is reported as a library
/// call that came before the check.
///
/// # Errors
///
/// Returns the failure to end the program with.
pub fn start() -> std::result::Result<(), StartFailure> {
    #[cfg(feature = "testing")]
    seam::check(seam::calls(), seam::down_for_this_image())?;
    decide(sodium::initialise())
}

/// What the library's own start said, as a start: every failure stops the program, whatever kind it
/// is, since a failure the library adds later must not let a program run without it.
///
/// # Errors
///
/// Returns a [`StartFailure`] for every `Err`.
pub fn decide(result: Result<()>) -> std::result::Result<(), StartFailure> {
    result.map_err(|error| StartFailure {
        reason: Reason::Library(error),
    })
}

/// What only a test build holds: a way to make one program's start fail and a check that no library
/// call comes before the start.
#[cfg(feature = "testing")]
pub(crate) mod seam {
    use std::ffi::OsStr;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Reason, StartFailure};
    use crate::error::CryptoError;

    /// The variable that names the program image whose start fails.
    pub const DOWN_VARIABLE: &str = "KR_TEST_CRYPTO_DOWN";

    /// The exit status of a program in which a library call came before the start check.
    pub const EXIT_ORDER: u8 = 99;

    /// What a program that called the library before its start check says.
    pub const ORDER_SENTENCE: &str = "kr-crypto: a library call came before the start check";

    /// The line under it.
    pub const ORDER_DETAIL: &str = "the library had been called before its start";

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    /// Counts one entry into the library's own start. Every public function of the `sodium`
    /// module enters it, apart from `memzero`, `constant_time_eq`, `stream_push` and `stream_pull`;
    /// the last two run on a state that `stream_init_push` or `stream_init_pull` made.
    pub fn count() {
        CALLS.fetch_add(1, Ordering::Relaxed);
    }

    /// How many entries the process has made.
    pub fn calls() -> usize {
        CALLS.load(Ordering::Relaxed)
    }

    /// Whether the variable names this process's own program image.
    pub fn down_for_this_image() -> bool {
        let Some(variable) = std::env::var_os(DOWN_VARIABLE) else {
            return false;
        };
        std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .is_ok_and(|image| down_for(Some(&variable), &image))
    }

    /// Whether `variable`, the value of the down variable, names `image`.
    pub fn down_for(variable: Option<&OsStr>, image: &Path) -> bool {
        variable.is_some_and(|named| Path::new(named) == image)
    }

    /// The decision of the start's first two steps, in their order: a call that came before the
    /// start is reported whatever the down variable says, and then a down variable fails the start
    /// without the library being asked.
    pub fn check(calls: usize, down: bool) -> Result<(), StartFailure> {
        if calls > 0 {
            return Err(StartFailure {
                reason: Reason::CalledBefore,
            });
        }
        if down {
            return Err(StartFailure {
                reason: Reason::Library(CryptoError::LibraryUnavailable { code: -1 }),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND_SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can run the command again; if this message comes back, get help at reach.kala.to/support.";
    const HOST_SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can start the host again; if this message comes back, get help at reach.kala.to/support.";
    const SESSION_SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can create the session again; if this message comes back, get help at reach.kala.to/support.";

    fn library_down() -> StartFailure {
        StartFailure {
            reason: Reason::Library(CryptoError::LibraryUnavailable { code: -1 }),
        }
    }

    /// A failed start of any kind stops the program with the one status, and an `Ok` does not.
    #[test]
    fn every_failure_of_the_librarys_start_stops_the_program() {
        let failures = [
            CryptoError::LibraryUnavailable { code: -1 },
            CryptoError::LibraryMismatch {
                name: "crypto_box_publickeybytes",
                expected: 32,
                actual: 31,
            },
            CryptoError::Library {
                name: "randombytes_buf",
                code: -1,
            },
            // A kind the start does not name today: the library may add one, and it must stop too.
            CryptoError::Authentication { what: "a proof" },
        ];
        for error in failures {
            let failure = decide(Err(error.clone())).expect_err("a failed start stops the program");
            assert_eq!(failure.status(), EXIT, "{error:?}");
            assert_eq!(failure.detail(), error.to_string(), "{error:?}");
        }
        assert!(
            decide(Ok(())).is_ok(),
            "a started library lets the program run"
        );
        assert_eq!(EXIT, 69);
    }

    /// The words are these, for each way a program is started, and the library's own account is
    /// the line under them.
    #[test]
    fn the_sentences_and_the_detail_are_these_words() {
        let failure = library_down();
        assert_eq!(failure.sentence(Ask::Command), COMMAND_SENTENCE);
        assert_eq!(failure.sentence(Ask::Host), HOST_SENTENCE);
        assert_eq!(failure.sentence(Ask::Session), SESSION_SENTENCE);
        assert_eq!(
            failure.detail(),
            "libsodium could not initialise (sodium_init returned -1)"
        );
        let mismatch = decide(Err(CryptoError::LibraryMismatch {
            name: "crypto_box_publickeybytes",
            expected: 32,
            actual: 31,
        }))
        .expect_err("a mismatch stops the program");
        assert_eq!(
            mismatch.detail(),
            "crypto_box_publickeybytes is 31 bytes in the linked libsodium, not 32"
        );
        assert_eq!(mismatch.sentence(Ask::Command), COMMAND_SENTENCE);
    }

    /// A reader that has no failure of its own gets the sentence's two parts: the cause without its
    /// full stop and the ask for the way the program is started, which a failure joins as its
    /// sentence.
    #[test]
    fn the_words_for_a_reader_without_a_failure_are_the_parts_of_the_sentence() {
        let failure = library_down();
        for ask in [Ask::Command, Ask::Host, Ask::Session] {
            let parts = words(ask);
            assert_eq!(
                parts.cause,
                "This copy of KalaReach cannot start its security library, so it did not run and \
                 changed nothing",
                "{ask:?}"
            );
            assert!(!parts.cause.ends_with('.'), "{ask:?}");
            assert_eq!(
                failure.sentence(ask),
                format!("{}. {}", parts.cause, parts.ask),
                "{ask:?}"
            );
        }
        assert_eq!(
            words(Ask::Command).ask,
            "You can run the command again; if this message comes back, get help at \
             reach.kala.to/support."
        );
    }

    /// A sentence a person reads promises no cure, names no library and no number, and gives the
    /// support address once.
    #[test]
    fn no_sentence_promises_a_cure_or_says_a_technical_word() {
        let failure = library_down();
        for ask in [Ask::Command, Ask::Host, Ask::Session] {
            let said = failure.sentence(ask).to_lowercase();
            for word in [
                "libsodium",
                "sodium",
                "bytes",
                "install",
                "update",
                "fix",
                "repair",
                "restore",
                "download",
            ] {
                assert!(!said.contains(word), "{ask:?} says {word}: {said}");
            }
            assert!(
                !said.chars().any(|character| character.is_ascii_digit()),
                "{ask:?} says a number: {said}"
            );
            assert_eq!(
                said.matches("reach.kala.to/support").count(),
                1,
                "{ask:?}: {said}"
            );
        }
    }

    /// The test build's down switch fails the program image it names and no other, and the check
    /// that no library call came first reads the count before it reads the switch.
    #[cfg(feature = "testing")]
    mod seam_cases {
        use std::ffi::OsStr;
        use std::path::Path;

        use super::*;

        #[test]
        fn the_down_switch_names_one_program_image() {
            let image = Path::new("/a/release/bin/kr");
            assert!(seam::down_for(Some(OsStr::new("/a/release/bin/kr")), image));
            assert!(!seam::down_for(
                Some(OsStr::new("/another/release/bin/kr")),
                image
            ));
            assert!(!seam::down_for(None, image));
        }

        #[test]
        fn the_checks_run_in_their_order() {
            assert!(seam::check(0, false).is_ok());

            let down = seam::check(0, true).expect_err("a down program fails its start");
            assert_eq!(down.status(), EXIT);
            assert_eq!(
                down.detail(),
                "libsodium could not initialise (sodium_init returned -1)"
            );

            // A call that came before the check is reported whatever the switch says: the switch
            // would otherwise hide a program that calls the library first.
            for down in [false, true] {
                let early = seam::check(1, down).expect_err("an early call is reported");
                assert_eq!(early.status(), seam::EXIT_ORDER);
                assert_eq!(early.status(), 99);
                assert_eq!(
                    early.sentence(Ask::Command),
                    "kr-crypto: a library call came before the start check"
                );
            }
        }

        #[test]
        fn every_operation_of_the_library_is_counted() {
            let before = seam::calls();
            let mut buffer = [0_u8; 1];
            crate::random_bytes(&mut buffer).expect("the library starts");
            assert!(seam::calls() > before, "an operation enters the start");
        }
    }
}
