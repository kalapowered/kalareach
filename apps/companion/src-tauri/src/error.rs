//! What a command answers with when it cannot do what was asked.
//!
//! Every failure crossing into the WebView carries the protocol's own error code, so the interface
//! can translate the code into a direct action rather than showing an internal message. Section 23
//! fixes that vocabulary; nothing here invents a code of its own.

use kr_client::error::{Evidence, Known};
use kr_protocol::error::{ErrorCode, RetryCategory};
use serde::Serialize;

/// A failure the WebView receives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CommandError {
    /// The protocol error code.
    pub code: ErrorCode,
    /// Plain text for a person or a log.
    pub message: String,
    /// What the person can do about it, where the client knows.
    pub user_action: String,
    /// The retry category of the code, so the interface tells a host's definite refusal from one
    /// for now (`transient`: nothing took effect, and the same send may be tried again) and from an
    /// outcome the host could not establish (`outcome_unknown`).
    pub retry: RetryCategory,
    /// What is known of the request that failed: the computer refused it, nothing of it left this
    /// device, or neither is known. The page decides whether to offer the act again by this and by
    /// nothing else; it is never read back from the code or the words. Every constructor says
    /// `unknown` until the place that holds the evidence says more ([`Self::not_sent`],
    /// [`Self::answered`], [`Self::of_submission`]).
    pub outcome: Known,
    /// The earlier voice start that a refusal of `voice.start` names, which this device keeps, so
    /// that a start can name it. Only for that refusal, and only when this device keeps the start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_again_for: Option<String>,
}

impl CommandError {
    /// Builds a failure with an explicit code, and the action the code maps to.
    ///
    /// The code says what a host, or this application, refused. What the person can do about it is
    /// what the code alone supports, which is right for a host's refusal and for a failure with no
    /// cause of this application's own. A refusal whose cause this application knows is built
    /// with [`Self::stated`] instead.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            user_action: kr_client::retry::user_action(code).as_str().into(),
            retry: code.retry_category(),
            outcome: Known::Unknown,
            start_again_for: None,
        }
    }

    /// This failure, for a request that is proven not to have left this device.
    ///
    /// Only a place that holds the evidence says it: a step before the request was written, or the
    /// opening of a link that carried nothing.
    #[must_use]
    pub fn not_sent(mut self) -> Self {
        self.outcome = Known::NotSent;
        self
    }

    /// This failure with the value that the caller's own evidence gives it, where the caller holds
    /// that evidence in a form the other constructors do not take (the question path's account of
    /// whether a send was written and whether the computer answered).
    #[must_use]
    pub fn with_outcome(mut self, outcome: Known) -> Self {
        self.outcome = outcome;
        self
    }

    /// The failure for the computer's own answer to a request.
    ///
    /// Only a caller that holds an answer read off the wire says it: a protocol error value alone
    /// proves nothing, because this application builds them too. The answer is a refusal unless its
    /// code is the computer's word that it cannot say what became of the request, which is
    /// `unknown` ([`Known::of_answer`]).
    #[must_use]
    pub fn answered(error: kr_protocol::error::ProtocolError) -> Self {
        let mut failure = Self::new(error.code, error.message);
        failure.outcome = Known::of_answer(error.code);
        failure
    }

    /// The failure of a request submitted as a mutation, read with the evidence of that stage: a
    /// connection that ended or a value that could not be encoded before a frame left is not sent,
    /// and the computer's refusal is its answer.
    #[must_use]
    pub fn of_submission(error: kr_client::ClientError) -> Self {
        let outcome = error.known(Evidence::Submission);
        let mut failure = Self::from(error);
        failure.outcome = outcome;
        failure
    }

    /// Builds a failure this application refuses with, for a cause it knows, in words that say what
    /// is wrong.
    ///
    /// The action a code maps to is written for a host's refusal: an invalid argument there is two
    /// builds that disagree, so it names an update. Here the words already say what is wrong (which
    /// limit, which file, which input the program cannot read), and nothing they say is helped by
    /// an update, a wait or a change of setting, so the person is asked nothing more.
    #[must_use]
    pub fn stated(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            user_action: kr_client::retry::UserAction::Nothing.as_str().into(),
            retry: code.retry_category(),
            outcome: Known::Unknown,
            start_again_for: None,
        }
    }

    /// The failure for something this application cannot do on this device or in this build.
    ///
    /// The words say what is missing and nothing the person does supplies it, so, as for any cause
    /// the application knows, they ask nothing more: waiting would not bring it.
    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::stated(ErrorCode::ResourceUnavailable, message)
    }

    /// The failure for a request this application refuses to make at all.
    #[must_use]
    pub fn refused(message: impl Into<String>) -> Self {
        Self::stated(ErrorCode::PermissionDenied, message)
    }

    /// The failure for a parameter that cannot be what it claims to be.
    #[must_use]
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::stated(ErrorCode::InvalidArgument, message)
    }

    /// The failure for a request that exceeded a bound this application applies.
    ///
    /// `QUOTA_EXCEEDED` is the protocol's word for an exhausted allowance, and the import limit is
    /// one: the same request will not succeed until the allowance changes, so waiting is not what
    /// the person is asked to do.
    #[must_use]
    pub fn too_large(message: impl Into<String>) -> Self {
        Self::stated(ErrorCode::QuotaExceeded, message)
    }

    /// The failure for an operation that needs a host connection this application does not have.
    #[must_use]
    pub fn not_connected() -> Self {
        Self::new(
            ErrorCode::HostNotConfigured,
            "this application is not connected to a host",
        )
    }

    /// The failure for a step of this application that did not finish.
    ///
    /// There is no protocol code for a client's own internal failure, and inventing one would put
    /// a word on the wire that no host knows. `RESOURCE_UNAVAILABLE` is the honest nearest: a local
    /// resource this operation needed was not there, and trying again may work.
    #[must_use]
    pub fn local_failure(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ResourceUnavailable, message)
    }

    /// The failure for a host, service or ceremony this device cannot reach right now.
    #[must_use]
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ResourceUnavailable, message)
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for CommandError {}

impl From<kr_client::ClientError> for CommandError {
    /// A service with no managed capacity for what it was asked names what still works. Every line
    /// that carries the service's own words carries those alternatives after them: "Until then:"
    /// and each one as the service wrote it, and no delay of their own.
    ///
    /// A refusal that carries a delay or a list says when to try again, or what to do meanwhile,
    /// in the text composed from them, so no second instruction that the code chooses follows it:
    /// the failure then asks for nothing more, and the page adds no line to it. The fields decide,
    /// never the words.
    fn from(error: kr_client::ClientError) -> Self {
        // The stage of the failure is lost in this general conversion; a place that holds it says
        // so ([`CommandError::of_submission`], [`CommandError::not_sent`]).
        let outcome = error.known(Evidence::Unplaced);
        let code = error.code();
        let mut message = error.to_string();
        if let Some(told) = error.alternatives().until_then() {
            message.push(' ');
            message.push_str(told.as_str());
        }
        let action = if error.says_its_own_next_step() {
            kr_client::retry::UserAction::Nothing
        } else {
            error.user_action()
        };
        Self {
            code,
            message,
            user_action: action.as_str().into(),
            retry: code.retry_category(),
            outcome,
            start_again_for: None,
        }
    }
}

impl From<kr_protocol::error::ProtocolError> for CommandError {
    fn from(error: kr_protocol::error::ProtocolError) -> Self {
        Self::new(error.code, error.message)
    }
}

/// The answer a command gives.
pub type Result<T> = std::result::Result<T, CommandError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_carries_the_protocol_code_and_a_named_action() {
        let error = CommandError::refused("that scheme is not approved");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(!error.user_action.is_empty());
    }

    /// The page tells a host's definite refusal from one for now and from an outcome the host
    /// could not establish by the category native code hands it, as the protocol sorts the code.
    #[test]
    fn a_failure_carries_the_retry_category_of_its_code() {
        use kr_client::ClientError;
        use kr_protocol::error::ProtocolError;

        for (code, category, word) in [
            (
                ErrorCode::ResourceUnavailable,
                RetryCategory::Transient,
                "transient",
            ),
            (
                ErrorCode::StorageUnavailable,
                RetryCategory::Transient,
                "transient",
            ),
            (
                ErrorCode::PermissionDenied,
                RetryCategory::ConfigurationChange,
                "configuration_change",
            ),
            (
                ErrorCode::OutcomeUnknown,
                RetryCategory::OutcomeUnknown,
                "outcome_unknown",
            ),
        ] {
            let failure =
                CommandError::from(ClientError::Host(ProtocolError::new(code, "the host said")));
            assert_eq!(failure.retry, category, "{code:?}");
            let sent = serde_json::to_value(&failure).expect("serialises");
            assert_eq!(sent["retry"], word, "{code:?}");
            assert_eq!(CommandError::new(code, "said").retry, category, "{code:?}");
        }
    }

    /// KR-REQ-17.48: a refusal of a service that names alternatives is told with the service's own
    /// words and then "Until then:" and each alternative as the service wrote it, wherever it is
    /// converted, once. A refusal that names none is told as it always was.
    #[test]
    fn kr_req_17_48_a_refusal_that_names_alternatives_is_told_with_them_after_the_services_words() {
        use kr_client::ClientError;
        use kr_client::services::Alternatives;

        let refusal = |alternatives: &[&str]| ClientError::Refused {
            error: kr_protocol::error::ProtocolError::new(
                ErrorCode::ServiceCapacity,
                "There is no room for new feeds right now.",
            ),
            retry_after_seconds: Some(600),
            action: kr_client::retry::UserAction::Wait,
            service_code: Some("SERVICE_UNAVAILABLE"),
            alternatives: Alternatives::for_test(alternatives),
        };
        let words = refusal(&[]).to_string();
        let alone = CommandError::from(refusal(&[]));
        assert_eq!(alone.message, words);
        assert!(!alone.message.contains("Until then"));

        let named = CommandError::from(refusal(&[
            "A feed service that you run yourself.",
            "A path this version has never heard of.",
        ]));
        assert_eq!(
            named.message,
            format!(
                "{words} Until then: A feed service that you run yourself. A path this version has never heard of."
            ),
            "the service's words, then each alternative as given, nothing between"
        );
        assert_eq!(named.code, alone.code);
        assert_eq!(named.user_action, alone.user_action);
        assert_eq!(named.retry, alone.retry);
    }

    /// KR-REQ-17.48: a failure whose text says when to try again, or what to do meanwhile, asks
    /// nothing more of the page, whatever action the service or the code would call for, so the
    /// page adds no second instruction. A failure whose text says neither keeps the action.
    #[test]
    fn kr_req_17_48_a_text_that_says_its_own_next_step_asks_nothing_more_of_the_page() {
        use kr_client::ClientError;
        use kr_client::retry::UserAction;
        use kr_client::services::Alternatives;

        let refusal = |delay: Option<u64>, alternatives: &[&str], action: UserAction| {
            CommandError::from(ClientError::Refused {
                error: kr_protocol::error::ProtocolError::new(
                    ErrorCode::ServiceCapacity,
                    "There is no room for new feeds right now.",
                ),
                retry_after_seconds: delay,
                action,
                service_code: Some("SERVICE_UNAVAILABLE"),
                alternatives: Alternatives::for_test(alternatives),
            })
        };
        let path = ["A feed service that you run yourself."];
        for action in [UserAction::Wait, UserAction::SignIn] {
            for (delay, alternatives) in [
                (Some(600), &[][..]),
                (None, &path[..]),
                (Some(600), &path[..]),
            ] {
                let told = refusal(delay, alternatives, action);
                assert_eq!(told.user_action, "nothing", "{action:?} {delay:?} {told}");
            }
            let plain = refusal(None, &[], action);
            assert_eq!(plain.user_action, action.as_str(), "{action:?}: {plain}");
        }
        assert_eq!(
            refusal(None, &[], UserAction::Wait).message,
            "SERVICE_CAPACITY: There is no room for new feeds right now."
        );
        // What a service's words hold is data: words with a delay and a list inside them, and no
        // field of the refusal that says so, keep the action.
        let quoted = CommandError::from(ClientError::Refused {
            error: kr_protocol::error::ProtocolError::new(
                ErrorCode::ServiceCapacity,
                "Cannot open /data/(retry after 5s)/state. Until then: A path.",
            ),
            retry_after_seconds: None,
            action: UserAction::Wait,
            service_code: None,
            alternatives: Alternatives::for_test(&[]),
        });
        assert_eq!(quoted.user_action, "wait", "{quoted}");
    }

    /// The scripted hosts the page is tested against give every code the retry category the
    /// protocol gives it, whichever it is, so a screen under test reads a failure as it reads one
    /// from the application. The table names every code, so that no category stands on a fallback.
    #[test]
    fn the_scripted_hosts_give_every_code_the_category_the_protocol_does() {
        let scripted: std::collections::BTreeMap<&str, &str> =
            include_str!("../../src/host/fake-retry.ts")
                .lines()
                .filter_map(|line| {
                    let mut quoted = line.trim().strip_prefix("['")?.split('\'');
                    let code = quoted.next()?;
                    let category = quoted.nth(1)?;
                    Some((code, category))
                })
                .collect();
        let known: std::collections::BTreeSet<&str> =
            ErrorCode::ALL.iter().map(|code| code.as_str()).collect();
        assert_eq!(
            scripted
                .keys()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            known,
            "the scripted hosts name every code the protocol has, and no other"
        );
        for code in ErrorCode::ALL {
            let protocol = serde_json::to_value(code.retry_category()).expect("serialises");
            assert_eq!(protocol, scripted[code.as_str()], "{code:?}");
        }
    }

    #[test]
    fn a_size_refusal_is_an_exhausted_allowance_rather_than_an_internal_failure() {
        let error = CommandError::too_large("the image exceeds the import limit");
        assert_eq!(error.code, ErrorCode::QuotaExceeded);
    }

    /// The action a failure names, as the page reads it.
    fn action(error: &CommandError) -> &str {
        &error.user_action
    }

    /// A file above the size limit is a limit that does not move: waiting does not lift it, and
    /// the words already say what to do.
    #[test]
    fn a_file_above_the_size_limit_asks_nothing_more_of_the_person() {
        let error = crate::transfers::HandedFile::new(
            vec![0; crate::transfers::MAX_HANDED_BYTES + 1],
            "movie.mov",
        )
        .expect_err("above the limit");
        assert_eq!(error.code, ErrorCode::QuotaExceeded);
        assert_eq!(action(&error), "nothing");
        assert_eq!(
            action(&CommandError::too_large("the image exceeds the limit")),
            "nothing"
        );
        // The limit is said in megabytes, and nothing on a phone points at a window to drop it on.
        assert!(
            error.message.contains("at most 64 MiB"),
            "{}",
            error.message
        );
        assert_eq!(
            error.message.contains("drop a larger one on the window"),
            !cfg!(mobile),
            "{}",
            error.message
        );
        // Both platforms' words, whichever this test runs on.
        assert_eq!(
            crate::transfers::too_large_to_hand(true),
            "a pasted or picked file is at most 64 MiB"
        );
        assert_eq!(
            crate::transfers::too_large_to_hand(false),
            "a pasted or picked file is at most 64 MiB; drop a larger one on the window"
        );
    }

    /// A dropped folder is not a file, and the words say so: an update would not change it.
    #[test]
    fn a_dropped_folder_asks_nothing_more_of_the_person() {
        let folder = tempfile::tempdir().expect("a folder");
        let error = crate::transfers::DroppedFile::open(folder.path()).expect_err("not a file");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert_eq!(action(&error), "nothing");
    }

    /// The application's own refusal of what it was handed says what is wrong in its words.
    #[test]
    fn a_refusal_the_application_makes_itself_asks_nothing_more_of_the_person() {
        let invalid = CommandError::invalid("that is not a session identifier");
        assert_eq!(
            (invalid.code, action(&invalid)),
            (ErrorCode::InvalidArgument, "nothing")
        );
        let refused = CommandError::refused("the scheme is not one this application opens");
        assert_eq!(
            (refused.code, action(&refused)),
            (ErrorCode::PermissionDenied, "nothing")
        );
        // Something this build cannot do keeps the code a host would give for what it cannot reach,
        // and asks no waiting for it.
        let unsupported = CommandError::unsupported("this build cannot open a voice call");
        assert_eq!(
            (unsupported.code, action(&unsupported)),
            (ErrorCode::ResourceUnavailable, "nothing")
        );
    }

    /// Controls: a failure with no cause of the application's own keeps the action its code maps
    /// to, whether a host sent it or the application named the code without a cause.
    #[test]
    fn a_failure_with_no_cause_of_its_own_keeps_the_action_its_code_maps_to() {
        for (code, expected) in [
            (ErrorCode::QuotaExceeded, "wait"),
            (ErrorCode::InvalidArgument, "update"),
            (ErrorCode::PermissionDenied, "fix_configuration"),
            (ErrorCode::InputIncompatible, "update"),
            (ErrorCode::OutcomeUnknown, "check_the_outcome"),
        ] {
            assert_eq!(
                action(&CommandError::new(code, "a plain message")),
                expected,
                "{code:?}"
            );
            let host = kr_protocol::error::ProtocolError::new(code, "the host's words");
            assert_eq!(
                action(&CommandError::from(host)),
                expected,
                "a host's {code:?}"
            );
        }
        assert_eq!(
            action(&CommandError::local_failure("a step did not finish")),
            "wait"
        );
        assert_eq!(
            action(&CommandError::unavailable("the host is not in contact")),
            "wait"
        );
        assert_eq!(action(&CommandError::not_connected()), "fix_configuration");
    }

    /// What is known of the request comes from the place that holds the evidence: a constructor
    /// and the general conversion say `unknown` (the stage is lost), a wire answer is `refused`, and
    /// a submission's own evidence is read by the library's one classifier. The page reads the
    /// member as its snake case word.
    #[test]
    fn what_is_known_of_the_request_is_said_by_the_place_that_holds_the_evidence() {
        use kr_client::ClientError;
        use kr_protocol::error::ProtocolError;

        let word = |failure: &CommandError| {
            serde_json::to_value(failure).expect("serialises")["outcome"]
                .as_str()
                .map(str::to_owned)
        };
        for failure in [
            CommandError::new(ErrorCode::ResourceUnavailable, "said"),
            CommandError::stated(ErrorCode::InvalidArgument, "said"),
            CommandError::invalid("said"),
            CommandError::local_failure("said"),
            CommandError::unavailable("said"),
            CommandError::not_connected(),
            CommandError::from(ProtocolError::new(ErrorCode::PermissionDenied, "said")),
            CommandError::from(ClientError::ConnectionEnded),
            CommandError::from(ClientError::Host(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "its own check",
            ))),
        ] {
            assert_eq!(word(&failure).as_deref(), Some("unknown"), "{failure}");
        }
        assert_eq!(
            word(&CommandError::not_connected().not_sent()).as_deref(),
            Some("not_sent")
        );
        let answer = ProtocolError::new(ErrorCode::DraftConflict, "the prompt moved");
        assert_eq!(
            word(&CommandError::answered(answer)).as_deref(),
            Some("refused")
        );
        // A submission's evidence: a connection that ended before a frame left is not sent, and
        // the computer's refusal is its answer.
        let submitted = |error: ClientError| word(&CommandError::of_submission(error));
        assert_eq!(
            submitted(ClientError::ConnectionEnded).as_deref(),
            Some("not_sent")
        );
        assert_eq!(
            submitted(ClientError::Host(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "the host said"
            )))
            .as_deref(),
            Some("refused")
        );
    }

    /// An answer that says the computer cannot say what became of the request is `unknown` on every
    /// path that holds an answer, and the same code with any other category is a refusal: the
    /// worker's word for a launch that it cannot account for, and a service's.
    #[test]
    fn an_answer_that_says_it_cannot_say_is_unknown_on_every_path() {
        use kr_client::ClientError;
        use kr_client::services::Alternatives;
        use kr_protocol::error::ProtocolError;

        let word = |failure: &CommandError| {
            serde_json::to_value(failure).expect("serialises")["outcome"]
                .as_str()
                .map(str::to_owned)
        };
        let cannot_say = || ProtocolError::new(ErrorCode::OutcomeUnknown, "it cannot say");
        let refusal = || ProtocolError::new(ErrorCode::PermissionDenied, "the host said");
        let service = |error: ProtocolError| ClientError::Refused {
            error,
            retry_after_seconds: None,
            action: kr_client::retry::UserAction::Wait,
            service_code: None,
            alternatives: Alternatives::for_test(&[]),
        };
        // The answer read off the wire (the launch's).
        assert_eq!(
            word(&CommandError::answered(cannot_say())).as_deref(),
            Some("unknown")
        );
        assert_eq!(
            word(&CommandError::answered(refusal())).as_deref(),
            Some("refused")
        );
        // The submission's answer, from the host and from a service.
        for (error, expected) in [
            (ClientError::Host(cannot_say()), "unknown"),
            (ClientError::Host(refusal()), "refused"),
            (service(cannot_say()), "unknown"),
            (service(refusal()), "refused"),
        ] {
            assert_eq!(
                word(&CommandError::of_submission(error)).as_deref(),
                Some(expected)
            );
        }
    }
}
