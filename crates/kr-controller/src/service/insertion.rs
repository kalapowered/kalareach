//! A worker's questions about a draft: what it holds, what the prompt that sent it submits, a claim
//! of one binding for an offer to the agent or for that submission, and the report of the offer.
//!
//! They arrive on the rendezvous endpoint, one exchange to a connection, and are answered only to
//! the process this daemon recorded for the session they name. The worker names the actor the
//! action is for, and the transfer service looks for the draft among that actor's; the daemon
//! decides nothing about the draft itself, which is the transfer service's.

use kr_ipc::peer::PeerIdentity;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::BuildId;
use kr_protocol::insertion::{DraftAnswer, DraftStep, DraftWanted};
use kr_protocol::paste::PasteReason;

use super::Controller;
use super::plugin_runtime::Asker;

impl Controller {
    /// Answers one question about a draft, put by the worker whose hello said it was
    /// `worker_build`.
    ///
    /// A process that is not the session's worker is refused, and one that asks before the daemon
    /// has recorded the worker is told to ask again, so an answer is never given on a weaker proof.
    /// A claim of a paste is taken only from a worker of this daemon's own release: a worker that
    /// outlived an update is told to start a new session, and the report of a claim that exists is
    /// taken whatever release the worker is.
    pub(super) async fn draft_wanted(
        &self,
        wanted: DraftWanted,
        peer: &PeerIdentity,
        worker_build: &BuildId,
        settlement: bool,
    ) -> DraftAnswer {
        if let Err(refusal) = self.recorded_worker(wanted.session_id, peer).await {
            let code = match refusal {
                Asker::NotYet(_) => ErrorCode::ResourceUnavailable,
                Asker::NotTheWorker(_) => ErrorCode::PermissionDenied,
            };
            return DraftAnswer::Refused(ProtocolError::new(code, refusal.reason()));
        }
        if matches!(wanted.step, DraftStep::PasteBegin(_))
            && !self.runs_the_release_of(worker_build)
        {
            return DraftAnswer::Refused(ProtocolError::new(
                PasteReason::NewSessionNeeded.code(),
                PasteReason::NewSessionNeeded.words(),
            ));
        }
        // Every exchange starts from a fresh offer, including a delayed report.
        if !settlement
            && matches!(
                wanted.step,
                DraftStep::PasteBegin(_) | DraftStep::PasteReport(_)
            )
        {
            return DraftAnswer::Refused(ProtocolError::new(
                ErrorCode::UnsupportedCapability,
                "the worker did not negotiate paste settlement",
            ));
        }
        self.transfer()
            .draft_step(
                wanted.session_id,
                wanted.actor_id,
                wanted.step,
                self.privacy.state(),
            )
            .await
    }

    /// Whether `worker` is a build of the release this daemon is: the identifiers of two programs
    /// of one release differ in the name of the program and are the same after it.
    fn runs_the_release_of(&self, worker: &BuildId) -> bool {
        release_of(worker) == release_of(&self.build_id)
    }
}

/// The release a build identifier names: what follows the name of the program.
fn release_of(build: &BuildId) -> &str {
    build
        .as_str()
        .split_once('/')
        .map_or(build.as_str(), |(_, release)| release)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(text: &str) -> BuildId {
        BuildId::new(text).expect("a build identifier")
    }

    /// The release of a build is what follows the program's name, so a worker and a daemon of one
    /// release agree and a worker of an earlier release does not.
    #[test]
    fn two_programs_of_one_release_name_the_same_release() {
        assert_eq!(
            release_of(&build("kr-worker/0.2.0+abcdef123456")),
            release_of(&build("kr-controller/0.2.0+abcdef123456"))
        );
        assert_ne!(
            release_of(&build("kr-worker/0.1.0+abcdef123456")),
            release_of(&build("kr-controller/0.2.0+abcdef123456"))
        );
        assert_ne!(
            release_of(&build("kr-worker/0.2.0+abcdef123456")),
            release_of(&build("kr-controller/0.2.0+fedcba654321"))
        );
        assert_eq!(release_of(&build("kr-test/0")), "0");
    }
}
