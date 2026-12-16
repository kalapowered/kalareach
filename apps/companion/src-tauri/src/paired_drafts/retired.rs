// One key holds either the editable entry or the proof needed to check a
// later receipt. Only the editable entry can authorise a change.
use super::*;
use kr_client::pairing::checkpoint::PairingId;
use kr_protocol::method::{MethodName, MethodVersion};
use kr_protocol::receipt::{Receipt, ReceiptState};
use kr_protocol::scalars::Digest256;
use kr_transport::listener::device_principal;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Retired {
    version: u32,
    pub(super) device_id: DeviceId,
    account: Nullable<String>,
    pub(super) target: ActionTarget,
    draft_id: DraftId,
    pub(super) retired: ActionId,
    delivery: Digest256,
}

impl Retired {
    pub(super) fn new(file: &DraftFile) -> Result<Self> {
        let sent = file.submission.as_ref().ok_or_else(changed_draft)?;
        let record = Self {
            version: submission::MARKED_VERSION,
            device_id: file.device_id,
            account: Nullable(file.account.clone()),
            target: file.target.clone(),
            draft_id: file.draft_id.ok_or_else(changed_draft)?,
            retired: file.submitted_action().ok_or_else(changed_draft)?,
            delivery: sent.delivery,
        };
        if file.discard.is_some()
            || record.target.session_id.0 != Some(file.session_id)
            || record.key() != Some(key_of_file(file))
        {
            return Err(changed_draft());
        }
        Ok(record)
    }

    pub(super) fn key(&self) -> Option<Uuid> {
        if self.version != submission::MARKED_VERSION
            || self.target.validate().is_err()
            || self.target.application_instance_id.is_present()
            || self.account.0.as_deref().is_some_and(|text| {
                AccountMark::from_hex(text).is_none_or(|mark| mark.to_hex() != text)
            })
        {
            return None;
        }
        Some(key_from(
            self.target.environment_id,
            self.device_id,
            self.target.session_id.0?,
            self.account.0.as_deref().unwrap_or_default(),
        ))
    }

    pub(super) fn belongs_to(&self, who: &Who, session: SessionId) -> bool {
        self.device_id == who.device_id
            && who.environment_id == Some(self.target.environment_id)
            && self.target.session_id.0 == Some(session)
            && self.account.0 == who.account.map(AccountMark::to_hex)
    }

    pub(super) fn matches(&self, pairing: &PairingId, asked: ActionId, receipt: &Receipt) -> bool {
        receipt.state == ReceiptState::Applied
            && asked == self.retired
            && receipt.action_id == asked
            && self.device_id == pairing.device_id
            && receipt.actor_id == device_principal(&self.device_id)
            && matches!(
                receipt.method.method(),
                Some(Method::AgentPromptSubmit | Method::AgentPromptQueue)
            )
            && receipt.method_version == MethodVersion::V1
            && delivery_proof(
                pairing,
                &self.target,
                &self.account.0,
                self.draft_id,
                asked,
                &receipt.method,
                receipt.payload_digest,
            )
            .ok()
                == Some(self.delivery)
    }
}

// Keep the exact hashed tuple from the live association. The host supplies the
// request digest on every read. The stored proof is never an outcome.
pub(super) fn delivery_proof(
    pairing: &PairingId,
    target: &ActionTarget,
    account: &Option<String>,
    draft: DraftId,
    action: ActionId,
    method: &MethodName,
    payload: Digest256,
) -> Result<Digest256> {
    let session = target.session_id.0.ok_or_else(changed_draft)?;
    let bytes = kr_cbor::to_canonical_vec(&(
        "kr-paired-draft-delivery/1",
        (
            pairing.host_device_id,
            pairing.host_endpoint_id,
            pairing.device_id,
        ),
        (
            target.environment_id,
            pairing.device_id,
            account,
            session,
            target,
            Some(draft),
        ),
        (
            action,
            device_principal(&pairing.device_id),
            method,
            MethodVersion::V1,
            payload,
        ),
    ))
    .map_err(|_| mismatch())?;
    Ok(Digest256::from_bytes(kr_cbor::sha256(&bytes)))
}
