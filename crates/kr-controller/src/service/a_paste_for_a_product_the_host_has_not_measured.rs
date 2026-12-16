//! The host's table of the products it pastes a file's path for.
//!
//! A worker's claim of a paste names the product of the program in front, and the daemon claims the
//! file only for a product in its table, before it reads the draft. The table is empty in every
//! shipped build; the build these cases run in has one entry. Each case runs a real daemon.

use kr_protocol::ids::{ActionId, ActorId, DraftId, SessionId, TransferId};
use kr_protocol::insertion::{DraftAnswer, DraftStep, PasteBegin};
use kr_protocol::paste::PasteReason;
use kr_protocol::scalars::{Digest256, U64, Uuid};
use kr_protocol::signal::SignalAgent;

use crate::service::net::tests::{daemon_on, manual_clocks};

/// The claim of a paste of a file that no draft holds, for the product in front.
fn claim_for(product: SignalAgent) -> DraftStep {
    DraftStep::PasteBegin(PasteBegin {
        action_id: ActionId::new(Uuid::from_bytes([1; 16])),
        draft_id: DraftId::new(Uuid::from_bytes([2; 16])),
        transfer_id: TransferId::new(Uuid::from_bytes([3; 16])),
        shown_revision: kr_protocol::ids::DraftRevision::new(2),
        binding_occurrence: kr_protocol::ids::DraftRevision::new(2),
        attempt: U64::new(0),
        payload_digest: Digest256::from_bytes([4; 32]),
        product,
        group: U64::new(100),
        deadline_boot_ms: U64::new(u64::MAX),
    })
}

/// A product that is not in the table is refused as a program in front that the host does not paste
/// for, whatever the draft holds, and a product that is in it goes on to the draft, which here
/// is not there: the refusal that follows is the draft's and not the table's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_is_taken_only_for_a_product_the_host_has_measured() {
    let temp = kr_ipc::testing::TempHost::create();
    let (_continuous, _wall, clocks) = manual_clocks();
    let controller = daemon_on(&temp, clocks).await;
    let session = SessionId::new(Uuid::from_bytes([9; 16]));
    let actor = ActorId::new("local:501").expect("an actor");

    let ask = |product| {
        let controller = &controller;
        let actor = actor.clone();
        async move {
            controller
                .transfer()
                .draft_step(
                    session,
                    actor,
                    claim_for(product),
                    controller.privacy.state(),
                )
                .await
        }
    };

    let DraftAnswer::Refused(unmeasured) = ask(SignalAgent::Codex).await else {
        panic!("a product that is not in the table is refused");
    };
    assert_eq!(unmeasured.code, PasteReason::ProgramInFront.code());
    assert_eq!(unmeasured.message, PasteReason::ProgramInFront.words());

    let DraftAnswer::Refused(measured) = ask(SignalAgent::ClaudeCode).await else {
        panic!("no draft holds the file, so the claim is refused");
    };
    assert_ne!(
        measured.message,
        PasteReason::ProgramInFront.words(),
        "a product that is in the table is not refused by the table"
    );
}

/// The report of a paste is taken whatever product the table lists: a claim made before the table
/// changed is settled after it. A report for a claim that was never made is the service's refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_is_not_held_to_the_table() {
    let temp = kr_ipc::testing::TempHost::create();
    let (_continuous, _wall, clocks) = manual_clocks();
    let controller = daemon_on(&temp, clocks).await;
    let report = DraftStep::PasteReport(kr_protocol::insertion::PasteReport {
        action_id: ActionId::new(Uuid::from_bytes([1; 16])),
        draft_id: DraftId::new(Uuid::from_bytes([2; 16])),
        transfer_id: TransferId::new(Uuid::from_bytes([3; 16])),
        shown_revision: kr_protocol::ids::DraftRevision::new(2),
        binding_occurrence: kr_protocol::ids::DraftRevision::new(2),
        attempt: U64::new(0),
        payload_digest: Digest256::from_bytes([4; 32]),
        product: SignalAgent::Codex,
        group: U64::new(100),
        outcome: kr_protocol::insertion::PasteSettlement::Restored,
    });
    let answer = controller
        .transfer()
        .draft_step(
            SessionId::new(Uuid::from_bytes([9; 16])),
            ActorId::new("local:501").expect("an actor"),
            report,
            controller.privacy.state(),
        )
        .await;
    let DraftAnswer::Refused(refusal) = answer else {
        panic!("no paste was claimed under the action");
    };
    assert_ne!(
        refusal.message,
        PasteReason::ProgramInFront.words(),
        "the table does not decide a report"
    );
}
