//! One paired device's draft and the outcome the transfer store can prove for it.

use kr_protocol::envelope::{ParamsValue, Request};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{AuthorityRevision, SessionId};
use kr_protocol::paste::InputPasteReadParams;

use super::decision::{Asked, attachments_reached_from};
use super::output::ReadUnder;
use super::{RemoteConnection, outcome_not_shown};

pub(super) fn unsupported() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::UnsupportedCapability,
        "this connection did not negotiate paste settlement",
    )
}

impl RemoteConnection {
    pub(super) fn require_paste_settlement(&self) -> Result<(), ProtocolError> {
        if !self.paste_settlement {
            return Err(unsupported());
        }
        let actor = self.actor.envelope(None);
        if actor.actor_id != self.device.principal()
            || actor.device_id.0 != Some(self.device.device_id)
            || actor.connection_id != self.connection_id()
        {
            return Err(outcome_not_shown());
        }
        Ok(())
    }

    pub(super) async fn paste_read(
        &self,
        request: &Request,
        named: Option<SessionId>,
        validated: AuthorityRevision,
        decided: &Asked,
        asked: &mut Option<Asked>,
    ) -> Result<ParamsValue, ProtocolError> {
        self.require_paste_settlement()?;
        let params: InputPasteReadParams = request.params.to_typed().map_err(|_| {
            ProtocolError::new(ErrorCode::InvalidArgument, "invalid paste read parameters")
        })?;
        // PresentViewAuthority must have been decided over this exact session.
        if named != Some(params.session_id) {
            return Err(outcome_not_shown());
        }
        let session = params.session_id;
        let floor = attachments_reached_from(&decided.acting.grant.history)?;
        let read_under = ReadUnder::now(&self.controller).await?;
        if read_under.published().private {
            return Err(outcome_not_shown());
        }
        // The projection contains no timestamps. A partial history cannot prove
        // that all of the returned bindings and a retained report are in scope.
        let reservation = self
            .controller
            .registry
            .lock()
            .await
            .reservation_for_session(session)
            .map_err(|error| error.to_protocol_error())?
            .ok_or_else(outcome_not_shown)?;
        if !crate::service::authority_changes::reservation_is_open(&reservation)
            || reservation.created_at_ms.get() < floor
        {
            return Err(outcome_not_shown());
        }

        let read = self
            .controller
            .transfer()
            .paste_read(self.device.principal(), params.clone())
            .await;
        #[cfg(feature = "testing")]
        self.controller.after_the_store_read.wait().await;
        self.controller
            .require_open(session)
            .await
            .map_err(|error| error.to_protocol_error())?;
        if !read_under.stands() || self.admitted_to_answer(validated).is_err() {
            return Err(outcome_not_shown());
        }
        let current = self.ask_under(
            decided.acting.clone(),
            named,
            kr_protocol::method::Method::InputPasteRead.entry(),
            false,
        )?;
        let view = read?;
        if view.environment_id != self.controller.paths().environment_id()
            || view.session_id != session
            || view.draft_id != params.draft_id
            || view.settlement.as_ref().is_some_and(|proof| {
                params.action.as_ref() != Some(&proof.action)
                    || proof.draft_revision > view.revision
                    || proof.draft_revision <= proof.action.shown_revision
                    || proof.action.binding_occurrence > proof.action.shown_revision
            })
        {
            return Err(outcome_not_shown());
        }
        let mut held = current.kept(self.footing_of(validated));
        held.read_under = Some(read_under);
        *asked = Some(held);
        ParamsValue::from_typed(&view).map_err(|_| outcome_not_shown())
    }
}
