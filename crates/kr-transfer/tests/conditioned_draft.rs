//! A review waiting on an admitted discard must see its receipt before the missing draft.
mod support;

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use kr_protocol::error::ProtocolError;
use kr_protocol::ids::{ActionId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, Uuid};
use kr_protocol::transfer::{DraftCreateParams, DraftDiscardParams, DraftReadParams};
use kr_transfer::service::{Action, Admission, AdmissionHook};
use support::Harness;

const LIMIT: Duration = Duration::from_secs(30);

struct Hold {
    entered: mpsc::Sender<()>,
    resume: Mutex<mpsc::Receiver<()>>,
}

impl AdmissionHook for Hold {
    fn ask(&self) -> Result<(), ProtocolError> {
        Ok(())
    }

    fn run(&self, commit: &mut dyn FnMut()) -> Result<(), ProtocolError> {
        self.entered.send(()).unwrap();
        self.resume.lock().unwrap().recv_timeout(LIMIT).unwrap();
        commit();
        Ok(())
    }
}

#[test]
fn a_receipt_committed_while_review_waits_takes_precedence_over_the_missing_draft() {
    let harness = Harness::create();
    let service = &harness.service;
    let actor = &harness.actor;
    let draft = service
        .draft_create(
            actor,
            &DraftCreateParams {
                environment_id: harness.environment_id(),
                session_id: Nullable::some(SessionId::new(Uuid::from_bytes([9; 16]))),
                device_id: Nullable::null(),
                application_instance_id: Nullable::null(),
                text: "fixture".to_owned(),
            },
            None,
            None,
            None,
        )
        .unwrap()
        .draft;
    let id = draft.draft_id;
    let discard = DraftDiscardParams {
        draft_id: id,
        expected_revision: Some(draft.revision),
        expected_transfer_ids: Some(Vec::new()),
    };
    let (entered, held) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let action = Action {
        actor_id: actor.clone(),
        action_id: Uuid::from_bytes([51; 16]),
        method: Method::DraftDiscard.as_str().to_owned(),
        payload_digest: support::digest(&kr_cbor::to_canonical_vec(&discard).unwrap()),
        admission: Admission::new(Arc::new(Hold {
            entered,
            resume: Mutex::new(wait),
        })),
    };
    let key = ActionId::new(action.action_id);
    let plain = DraftReadParams::plain(id);
    assert_eq!(
        service.draft_read_after_discard(actor, id, key).unwrap(),
        Some(service.draft_read(actor, &plain).unwrap())
    );
    let receipt = std::thread::scope(|scope| {
        let writing = scope.spawn(|| service.draft_discard(actor, &discard, Some(&action)));
        held.recv_timeout(LIMIT)
            .expect("discard holds the journal before commit");
        let (started, ready) = mpsc::sync_channel(0);
        let (finished, answer) = mpsc::channel();
        scope.spawn(move || {
            started.send(()).unwrap();
            finished
                .send(service.draft_read_after_discard(actor, id, key))
                .unwrap();
        });
        ready.recv_timeout(LIMIT).unwrap();
        let early = answer.recv_timeout(Duration::from_millis(100));
        resume.send(()).unwrap();
        assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
        let committed = writing.join().unwrap().unwrap();
        assert_eq!(answer.recv_timeout(LIMIT).unwrap().unwrap(), None);
        committed
    });
    assert_eq!(receipt.draft_id, id);
    assert!(matches!(
        service.draft_read(actor, &plain),
        Err(kr_transfer::TransferError::UnknownDraft { .. })
    ));
    assert_eq!(
        service
            .draft_discard(actor, &discard, Some(&action))
            .unwrap(),
        receipt
    );
}
