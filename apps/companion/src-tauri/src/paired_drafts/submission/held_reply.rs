// Exercise the keeper at both sides of the wait without dispatching a prompt.
use super::*;

impl Claim<'_> {
    pub(in crate::paired_drafts) fn publish_for_race(
        &self,
        pairing: &PairingId,
        request: &ComposedMutation,
    ) -> Result<DraftFile> {
        let next = self.file.marked(pairing, request)?;
        self.drafts.replace_exact(&self.file, &next, || true)?;
        Ok(next)
    }

    pub(in crate::paired_drafts) fn finish_for_race(
        &self,
        pairing: &PairingId,
        request: &ComposedMutation,
        marked: &DraftFile,
        state: ReceiptState,
    ) {
        use kr_protocol::scalars::{TimestampMs, U64};
        let actor = device_principal(&pairing.device_id);
        let frame = request.request();
        let receipt = Receipt {
            action_id: frame.action_id,
            actor_id: actor.clone(),
            method: frame.method.clone(),
            method_version: frame.method_version,
            revision: U64::new(4),
            state,
            reason: Nullable::null(),
            payload_digest: kr_protocol::digest::mutation_digest(frame, &actor).unwrap(),
            accepted_deadline_ms: Nullable::some(TimestampMs::new(60_000)),
            error: Nullable((state == ReceiptState::Refused).then(|| {
                kr_protocol::error::ProtocolError::new(ErrorCode::PermissionDenied, "refused")
            })),
            error_withheld: false,
            updated_at_ms: TimestampMs::new(11),
        };
        assert!(marked.matches_receipt(pairing, frame.action_id, &receipt));
        self.finish(
            marked,
            pairing,
            request,
            &Ok(Answered::Receipt(Box::new(receipt))),
            || true,
            || true,
        );
    }
}
