//! The host a call belongs to, and the ways to reach it.
//!
//! A call is bound to the host that created it. Choosing another host to browse, a connection that
//! is replaced and a host that is forgotten all happen while a call runs, and the revocation of its
//! grant has to go to the host that issued it and to no other: another host would answer that it
//! knows no such call, and that is not the same as the grant being revoked.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use companion_platform::call::{CallId, CallPlatform};
use kr_client::pairing::paired::PairedHost;
use kr_client::session::ComposedMutation;
use kr_client::{ClientError, Session, Settled};
use kr_crypto::keys::AuthorisationKeyPair;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::ids::{ActionId, EnvironmentId, VoiceSessionId};
use kr_protocol::method::Method;
use kr_protocol::voice::{VoiceDelegateParams, VoiceDelegateResult};
use tauri::{AppHandle, Manager as _, Runtime};
use tokio::time::Instant;

use super::Timings;
use super::delegation::{Cause, usable};
use super::host_control::Settling;
use super::view::HostEnd;
use crate::commands::{MUTATION_TTL, NoPreconditions, fence_of};
use crate::connection::{Connection, Standing, Unopened};
use crate::error::{CommandError, Result};
use crate::state::AppState;

/// The host a call belongs to.
#[derive(Clone)]
pub struct CallHost {
    /// This device's record of the pairing.
    pub paired: PairedHost,
    /// The environment the host stamped on its handshake.
    pub environment_id: EnvironmentId,
    /// The connection the call was started on.
    pub session: Arc<Session>,
}

/// What reaching the host takes, and why it did not give a connection when it did not.
pub type Reaching<'a, T> =
    Pin<Box<dyn Future<Output = std::result::Result<T, Unopened>> + Send + 'a>>;

/// How a call reaches its host.
pub trait HostReach: Send + Sync + 'static {
    /// The host this application's commands go to now, with the connection they use.
    ///
    /// # Errors
    ///
    /// Returns why there is none: no connection, or a host on this machine, which a call is not
    /// started against.
    fn in_use(&self) -> Result<CallHost>;

    /// A connection to `host` that a frame can be written on now: the one in use when it is that
    /// host's and a frame can be written on it, and another connection otherwise. A connection that
    /// is `avoiding` is not returned.
    fn session_to<'a>(
        &'a self,
        host: &'a PairedHost,
        avoiding: Option<&'a Arc<Session>>,
    ) -> Reaching<'a, Arc<Session>>;

    /// Whether this device still holds its pairing with `host`. A record that cannot be read is
    /// not a pairing that is gone.
    fn pairing(&self, host: &PairedHost) -> Pairing;

    /// Where the commands of this application go now, as against `host`: to another paired host
    /// or this computer's own, to `host` or none, or not known.
    fn another_host_in_use(&self, host: &PairedHost) -> Choice;

    /// The key this device signs a voice confirmation with: its own identity key for the host it
    /// is paired with, the one that signs its authority-bearing requests.
    ///
    /// # Errors
    ///
    /// Returns why there is none: this application holds no device identity.
    fn authorisation_key(&self) -> Result<AuthorisationKeyPair>;
}

/// What this device's records say of a pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pairing {
    /// The pairing is held.
    Held,
    /// The pairing is not in the records.
    Gone,
    /// The records could not be read.
    Unreadable,
}

/// Where this application's commands go, as against the host of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// To a host other than the call's: another paired host, or this computer's own.
    Another,
    /// To the call's host, or to none.
    NotAnother,
    /// The choice is not known: no settle step has read its file and the list of pairings, or the
    /// last one could not, or the list cannot be read now. A call is not ended on it.
    Unknown,
}

/// How an application reaches the host its commands go to.
pub struct AppReach<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> AppReach<R> {
    /// The reach of the application `app` runs.
    #[must_use]
    pub const fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

/// Whether a call may hand its request to `current`, a connection to its host: it is not the one
/// that is avoided, and a frame can still be written on it.
///
/// A connection can have lost its writing side before it has ended: the host closed it, or a frame
/// that was cut short ended it here, and the reader has not read to its end yet. A request given to
/// such a connection is refused as not sent, so it is not handed back for one.
pub(super) fn reusable(current: &Arc<Session>, avoiding: Option<&Arc<Session>>) -> bool {
    avoiding.is_none_or(|avoided| !Arc::ptr_eq(avoided, current)) && current.can_write()
}

impl<R: Runtime> HostReach for AppReach<R> {
    fn in_use(&self) -> Result<CallHost> {
        let connection = self.app.state::<AppState>().connection()?;
        match connection.standing() {
            Standing::Paired { host, .. } => Ok(CallHost {
                paired: (**host).clone(),
                environment_id: connection.environment_id(),
                session: connection.session(),
            }),
            Standing::Owner => Err(CommandError::refused(
                "this application is the owner of the host it is connected to, not a paired device",
            )),
        }
    }

    fn session_to<'a>(
        &'a self,
        host: &'a PairedHost,
        avoiding: Option<&'a Arc<Session>>,
    ) -> Reaching<'a, Arc<Session>> {
        Box::pin(async move {
            let state = self.app.state::<AppState>();
            if let Ok(connection) = state.connection()
                && let Standing::Paired { host: current, .. } = connection.standing()
                && current.host_device_id == host.host_device_id
            {
                let session = connection.session();
                if reusable(&session, avoiding) {
                    return Ok(session);
                }
            }
            let device = state.device().map_err(Unopened::Unreached)?;
            let connection = Connection::paired(&device, host).await?;
            Ok(connection.session())
        })
    }

    fn pairing(&self, host: &PairedHost) -> Pairing {
        match self
            .app
            .state::<AppState>()
            .device()
            .and_then(|device| device.is_paired_with(host.host_device_id))
        {
            Ok(true) => Pairing::Held,
            Ok(false) => Pairing::Gone,
            Err(_) => Pairing::Unreadable,
        }
    }

    fn another_host_in_use(&self, host: &PairedHost) -> Choice {
        let state = self.app.state::<AppState>();
        match state.device().ok().map(|device| device.host_in_use()) {
            Some(Ok(Some(chosen))) => {
                return if chosen.host_device_id == host.host_device_id {
                    Choice::NotAnother
                } else {
                    Choice::Another
                };
            }
            // A choice that cannot be read is neither a host in use nor none.
            Some(Err(_)) => return Choice::Unknown,
            Some(Ok(None)) | None => {}
        }
        // None is chosen: only this computer's own host is another one.
        if state
            .connection()
            .is_ok_and(|connection| matches!(connection.standing(), Standing::Owner))
        {
            Choice::Another
        } else {
            Choice::NotAnother
        }
    }

    fn authorisation_key(&self) -> Result<AuthorisationKeyPair> {
        Ok(self
            .app
            .state::<AppState>()
            .device()?
            .identity()
            .keys
            .authorisation
            .clone())
    }
}

/// Asks `host` to revoke the grant of the voice session `voice_session_id`, and says what came
/// of it.
///
/// What is kept apart is what the host answered: the stop revoked the grant, the host holds no
/// call of this device by that name, the host refused the stop for another reason, or the host was
/// not told or did not answer in time. The first two settle a revocation owed to the host: after
/// the first the grant is gone, and after the second this device can end nothing more there. The
/// host answers the unknown session with its own code. Any other refusal is not a revocation done:
/// the host answers `PermissionDenied` before it looks at the call at all, when the device's right
/// to stop is not admitted, when its window has expired or when its grants cannot be read, and the
/// grant is then still live. So such a refusal leaves the revocation owed, until the moment the
/// grant ends by itself.
///
/// The stop is given `write_within` to be written to `session`, and the host `within`, from the
/// start, to answer it.
pub async fn revoke(
    session: &Arc<Session>,
    environment_id: EnvironmentId,
    voice_session_id: VoiceSessionId,
    within: Duration,
    write_within: Duration,
) -> HostEnd {
    revoke_over(
        session,
        environment_id,
        voice_session_id,
        within,
        write_within,
    )
    .await
    .end
}

/// What a stop asked of the host came to.
pub(super) struct Asked {
    /// What came of it.
    pub end: HostEnd,
    /// Whether the stop may have reached the host. A request that was not composed, or that none of
    /// went, did not; one that was written, or may have been, did, whatever came back.
    pub may_have_reached: bool,
}

/// Whether the client says that no byte of a request left this device. Any other failure leaves
/// open that the host read it.
pub(super) const fn sent_nothing(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Withheld
            | ClientError::Misdirected { .. }
            | ClientError::OtherHost
            | ClientError::StillAccounting
            | ClientError::NoActionWindow
            | ClientError::TooManyOutstandingMutations { .. }
            | ClientError::TooManyUnresolvedActions { .. }
    )
}

/// [`revoke`], and whether the stop may have reached the host.
///
/// A stop whose frame the connection's writer does not take within `write_within`, or that the
/// connection can take no frame of, is taken back, and none of it reached the host. A stop whose
/// frame was begun when that time ran out is cut, and the connection ends with it: it is not taken
/// back, and it may have reached the host.
pub(super) async fn revoke_over(
    session: &Arc<Session>,
    environment_id: EnvironmentId,
    voice_session_id: VoiceSessionId,
    within: Duration,
    write_within: Duration,
) -> Asked {
    let params = kr_protocol::voice::VoiceStopParams { voice_session_id };
    // Each stop is an action of its own, under an identity this function owns: one that is dropped
    // when the host does not answer in time is settled, so that stops asked again and again of a
    // host that does not answer leave nothing unresolved on the connection.
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let composed = match session
        .compose(
            Method::VoiceStop,
            action_id,
            ActionTarget::environment(environment_id),
            None,
            &NoPreconditions {},
            &params,
            MUTATION_TTL,
        )
        .await
    {
        Ok(composed) => composed,
        Err(error) => {
            return Asked {
                end: HostEnd::NotTold {
                    words: error.to_string(),
                },
                may_have_reached: false,
            };
        }
    };
    let mut settling = Settling::new(Arc::clone(session), action_id);
    let asking = async {
        let sent = session
            .send_before(&composed, Instant::now() + write_within, &|| true)
            .await;
        settling.settle().await;
        sent
    };
    let end = match tokio::time::timeout(within, asking).await {
        Err(_) => HostEnd::NotTold {
            words: format!(
                "The host was asked to revoke the call's grant and has not answered in {} \
                 seconds.",
                within.as_secs()
            ),
        },
        Ok(Ok(answer)) => match fence_of(&answer) {
            Ok(fence) => HostEnd::Revoked {
                fence,
                broker_notified: told_the_service(&answer),
            },
            Err(error) => HostEnd::NotTold {
                words: error.message,
            },
        },
        // The host refused the connection itself, for its bound or at its admission: it answered
        // none of this stop, so it is not told as the host's refusal of the stop.
        Ok(Err(error)) if Unopened::of_connection(session, &error).is_some() => HostEnd::NotTold {
            words: error.to_string(),
        },
        // None of the frame went: the host was not told, and the stop can be sent on another
        // connection.
        Ok(Err(error)) if sent_nothing(&error) => {
            return Asked {
                end: HostEnd::NotTold {
                    words: error.to_string(),
                },
                may_have_reached: false,
            };
        }
        Ok(Err(kr_client::ClientError::Host(error))) => {
            if error.code == kr_protocol::error::ErrorCode::UnknownSession {
                HostEnd::NotHeld {
                    words: error.message,
                }
            } else {
                HostEnd::Refused {
                    words: error.message,
                }
            }
        }
        Ok(Err(error)) => HostEnd::NotTold {
            words: error.to_string(),
        },
    };
    Asked {
        end,
        may_have_reached: true,
    }
}

/// What a stop of a call asked of its host came to, and the connection that carried it.
pub(super) struct StopOver {
    /// What came of the stop.
    pub asked: Asked,
    /// The connection the stop was last offered to, or none when no connection could be had for it.
    /// It is none, too, when the connection the call holds withheld the stop and no other
    /// connection could be had: the stop was offered to the held one then.
    pub session: Option<Arc<Session>>,
}

impl StopOver {
    /// A stop for which no connection to the host could be had, so that none of it went.
    fn not_reached(words: String) -> Self {
        Self {
            asked: Asked {
                end: HostEnd::NotTold { words },
                may_have_reached: false,
            },
            session: None,
        }
    }
}

/// Asks the host of the call `host` to revoke the grant of the voice session `voice_session_id`:
/// over the connection the call holds while a frame can be written on it, and over another
/// connection to the host when it cannot.
///
/// A stop none of which went on the connection the call holds is sent once more, on another
/// connection to the host, and on no more than that one. None of it went when the connection's
/// writer took no frame within `Timings::stop_write_within`, when the connection could take none,
/// when the stop was not composed on it, and when the session refused it before any of it was
/// written (for example, at its bound on outstanding mutations). A stop that may have been written
/// is never sent again, whatever connection could carry it: the host may have carried it out, and
/// the revocation that stays owed is asked again at each reach. A stop none of which went on a
/// connection opened for it, because the one the call holds could write no more, is not sent again
/// either: it ends not sent, with the revocation owed.
pub(super) async fn revoke_at_host(
    reach: &dyn HostReach,
    host: &CallHost,
    voice_session_id: VoiceSessionId,
    timings: Timings,
) -> StopOver {
    let asked_on = |session| {
        revoke_over(
            session,
            host.environment_id,
            voice_session_id,
            timings.host_within,
            timings.stop_write_within,
        )
    };
    let held = reusable(&host.session, None);
    let first = if held {
        Arc::clone(&host.session)
    } else {
        match another_connection(reach, host, timings.host_within).await {
            Ok(session) => session,
            Err(words) => return StopOver::not_reached(words),
        }
    };
    let asked = asked_on(&first).await;
    if asked.may_have_reached || !held {
        return StopOver {
            asked,
            session: Some(first),
        };
    }
    match another_connection(reach, host, timings.host_within).await {
        Ok(second) => StopOver {
            asked: asked_on(&second).await,
            session: Some(second),
        },
        Err(words) => StopOver::not_reached(words),
    }
}

/// A connection to the host of `host` other than the one the call holds, or the words that say it
/// was not opened.
async fn another_connection(
    reach: &dyn HostReach,
    host: &CallHost,
    within: Duration,
) -> std::result::Result<Arc<Session>, String> {
    match tokio::time::timeout(within, reach.session_to(&host.paired, Some(&host.session))).await {
        Ok(Ok(session)) => Ok(session),
        Ok(Err(unopened)) => Err(not_reached_words(&unopened)),
        Err(_) => Err("The host could not be reached in time.".to_owned()),
    }
}

/// What a person is told when a connection to the host was not opened to stop the call, by the
/// cause: a host that did not answer is not reached, a host that has no room for this computer's
/// connection, or a computer that holds as many as it keeps, says so, and a refusal is the host's
/// own word, naming the request it refused. A refusal of the connection itself asked the host
/// nothing: this device may have been unable to give it the lease it needs, so the words say that
/// the connection was not opened and not that the host refused it. The words are a sentence, ending
/// in a full stop, since a problem adds its own sentence after them.
pub(super) fn not_reached_words(unopened: &Unopened) -> String {
    let mut words = told_by_cause(unopened);
    if !words.ends_with('.') {
        words.push('.');
    }
    words
}

fn told_by_cause(unopened: &Unopened) -> String {
    match unopened {
        Unopened::Unreached(error) => format!("The host could not be reached: {}", error.message),
        Unopened::HostFull => "The host cannot take another connection from this computer just \
                               now."
            .to_owned(),
        Unopened::BudgetFull => "This computer already holds as many connections to this host as \
                                 it keeps at once."
            .to_owned(),
        Unopened::Refused(asked, error) => match asked.request() {
            Some(request) => format!("The host refused to {request}: {}", error.message),
            None => format!(
                "The connection to the host was not opened: {}",
                error.message
            ),
        },
        Unopened::NotAdmitted(words) => {
            format!("The connection to the host was not opened: {words}")
        }
        Unopened::Unread(error) => {
            format!("The host's answer could not be read: {}", error.message)
        }
    }
}

/// Whether the host's answer to a stop says it confirmed the close at the provider: that it told the
/// voice service the call ended, for a call the voice service controls, or that OpenAI confirmed
/// the close, for a call on the host's own key.
fn told_the_service(answer: &kr_client::Settled) -> bool {
    let kr_client::Settled::Result(value) = answer else {
        return false;
    };
    matches!(
        value.as_value(),
        kr_cbor::CanonicalValue::Map(result)
            if matches!(result.get("broker_notified"), Some(kr_cbor::CanonicalValue::Bool(true)))
    )
}

/// What came of handing one delegation to the host.
pub(super) enum Delivered {
    /// The host answered with a result.
    Result(Box<VoiceDelegateResult>),
    /// The host refused the request itself, and said so with an error.
    Refused,
    /// The host answered with a receipt, which is not a decision: it says the host holds the
    /// action, never what became of it.
    Receipt,
    /// Nothing was written, for this cause. The same delegation can be said again.
    Withheld(Cause),
    /// The proof taken before the send showed what taints the call. Nothing was written.
    Tainted(Cause),
    /// The request was written, or may have been, and no answer came: what became of it is not
    /// known, and only the host's record can say.
    Unknown,
}

/// A delegation handed to the host, with what the owner needs to ask about it again.
pub(super) struct Exchange {
    /// The connection the request was composed on, and sent on when it was sent.
    pub session: Arc<Session>,
    /// The whole request as composed, window included, which is what is asked again with. None
    /// when it was never composed.
    pub composed: Option<ComposedMutation>,
    /// What came of it.
    pub delivered: Delivered,
}

/// What a delegation is handed over with.
pub(super) struct Handover {
    pub host: CallHost,
    pub platform: Arc<dyn CallPlatform>,
    pub call: CallId,
    /// The action the request goes out under: none for a first request, which takes a new one, and
    /// the same action again for the request that carries a confirmation of the first.
    pub action_id: Option<ActionId>,
    pub params: VoiceDelegateParams,
    /// How old a capture proof may be at the moment the request is written.
    pub age_bound: Duration,
    /// How long the host is given to answer.
    pub within: Duration,
    /// Set by the owner when the path to the host is lost: nothing is written after it.
    pub lost: Arc<AtomicBool>,
    /// Set when what was said can no longer be acted on, by the owner or by the task that reads a
    /// capture proof: nothing is written after it, on whatever connection.
    pub tainted: Arc<AtomicBool>,
}

/// Hands one delegation to the host, once: the request is composed once and kept whole, a capture
/// proof is taken as late as it can be, and the request is written only while that proof is
/// young, where the writing happens and not where it is asked for.
///
/// The send is made on the connection that composed the request, which is the one whose window
/// admits it. It is settled when the host answered, as the host's word, whatever the word was; an
/// answer that did not come leaves it unsettled, and unknown.
pub(super) async fn hand_over(handover: Handover) -> Exchange {
    let Handover {
        host,
        platform,
        call,
        action_id,
        params,
        age_bound,
        within,
        lost,
        tainted,
    } = handover;
    let action_id = action_id.unwrap_or_else(|| ActionId::new(kr_ipc::new_uuid()));
    let session = Arc::clone(&host.session);
    let nothing = |cause: Cause, composed: Option<ComposedMutation>| Exchange {
        session: Arc::clone(&session),
        composed,
        delivered: Delivered::Withheld(cause),
    };
    let composed = match host
        .session
        .compose(
            Method::VoiceDelegate,
            action_id,
            ActionTarget::environment(host.environment_id),
            None,
            &NoPreconditions {},
            &params,
            MUTATION_TTL,
        )
        .await
    {
        Ok(composed) => composed,
        Err(_) => return nothing(Cause::NotComposed, None),
    };
    // The proof is asked for as late as it can be, and its age is counted from the moment it is
    // asked: what native code answers is how old the freshest sign was then, and the time the
    // answer and the write take is added to it.
    let asked = Instant::now();
    let proof = platform.capture_proof(&call, false).await;
    let age = match proof {
        Ok(proof) => match usable(&proof, &call) {
            Ok(age) => age,
            Err(cause) if cause.taints() => {
                // A request waiting for the connection's turn is stopped here, by the task that
                // read the proof, and not when the owner next handles a message: no other write
                // leaves in between.
                tainted.store(true, Ordering::SeqCst);
                return Exchange {
                    session,
                    composed: Some(composed),
                    delivered: Delivered::Tainted(cause),
                };
            }
            Err(cause) => return nothing(cause, Some(composed)),
        },
        Err(_) => return nothing(Cause::NoProof, Some(composed)),
    };
    // A proof as old as the bound is not young: nothing is asked of the writer for it.
    let age = Duration::from_millis(age);
    if age >= age_bound {
        return nothing(Cause::StaleProof, Some(composed));
    }
    let not_after = asked + (age_bound - age);
    if tainted.load(Ordering::SeqCst) {
        return nothing(Cause::CaptureBreak, Some(composed));
    }
    if lost.load(Ordering::SeqCst) {
        return nothing(Cause::HostLost, Some(composed));
    }
    // Written only while the call can still hand a request over, and while the proof is young:
    // both are looked at once the connection holds the right to write.
    let wanted = || !lost.load(Ordering::SeqCst) && !tainted.load(Ordering::SeqCst);
    let sent = tokio::time::timeout(
        within,
        host.session.send_before(&composed, not_after, &wanted),
    )
    .await;
    let delivered = match sent {
        Ok(Ok(Settled::Result(value))) => {
            host.session.settle(action_id).await;
            match value.to_typed::<VoiceDelegateResult>() {
                Ok(result) => Delivered::Result(Box::new(result)),
                // An answer that is not a result of the method is not the host's word.
                Err(_) => Delivered::Unknown,
            }
        }
        Ok(Ok(Settled::Receipt(_))) => Delivered::Receipt,
        // None of it went. The cause is the one that is true: what tainted the call, a path to
        // the host that is lost (the owner has said so, or the connection can write no more), and
        // otherwise the proof's age or the call's wish, on a connection that stands.
        Ok(Err(ClientError::Withheld)) => Delivered::Withheld(if tainted.load(Ordering::SeqCst) {
            Cause::CaptureBreak
        } else if lost.load(Ordering::SeqCst) || !host.session.can_write() {
            Cause::HostLost
        } else {
            Cause::StaleProof
        }),
        Ok(Err(ClientError::Host(_))) => {
            host.session.settle(action_id).await;
            Delivered::Refused
        }
        // Nothing of these left, or nothing was recorded: the request was not sent.
        Ok(Err(
            ClientError::Cbor(_)
            | ClientError::NoActionWindow
            | ClientError::Misdirected { .. }
            | ClientError::StillAccounting
            | ClientError::TooManyOutstandingMutations { .. }
            | ClientError::TooManyUnresolvedActions { .. },
        )) => Delivered::Withheld(Cause::NotComposed),
        // A frame cut off by the connection's end reads here too: the host acted on none of it, and
        // the host's record is what says so when it is asked.
        Ok(Err(_)) | Err(_) => Delivered::Unknown,
    };
    Exchange {
        session,
        composed: Some(composed),
        delivered,
    }
}

/// Asks the host what became of a delegation whose answer was lost, with the request as it was
/// composed, on a connection other than the one that sent it. A repeat is a question: the host
/// answers it from the record it kept of the action, or does not answer. Only a result settles it.
///
/// Asks after each of `delays`, and returns the result when one came.
pub(super) async fn ask_again(
    reach: Arc<dyn HostReach>,
    host: CallHost,
    composed: ComposedMutation,
    delays: [Duration; 3],
    within: Duration,
) -> Option<VoiceDelegateResult> {
    let action_id = composed.action_id();
    let mut found = None;
    for delay in delays {
        tokio::time::sleep(delay).await;
        let Ok(session) = reach.session_to(&host.paired, Some(&host.session)).await else {
            continue;
        };
        let asked = tokio::time::timeout(within, session.repeat(&composed)).await;
        if let Ok(Ok(Settled::Result(value))) = asked
            && let Ok(result) = value.to_typed::<VoiceDelegateResult>()
        {
            found = Some(result);
        }
        session.settle(action_id).await;
        if found.is_some() {
            break;
        }
    }
    host.session.settle(action_id).await;
    found
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;
    use crate::contact::tests::connection_of_an_account;

    /// A connection that can write no more while it stands, which has not ended, is not handed back
    /// for the host; the one that is avoided is not either; a connection that can write is.
    #[tokio::test]
    async fn a_connection_that_can_write_no_more_is_not_handed_back_as_one_that_reaches_the_host() {
        let (held, closed, _) = connection_of_an_account(1);
        let (other, _, _) = connection_of_an_account(2);
        let (held, other) = (held.session(), other.session());

        assert!(reusable(&held, None), "a connection that can write");
        assert!(
            !reusable(&held, Some(&held)),
            "the connection that is avoided"
        );
        assert!(
            reusable(&held, Some(&other)),
            "a connection that can write, when another is avoided"
        );

        // Its transport can take no frame, and the session has not read to its end.
        closed.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            tokio::time::timeout(Duration::ZERO, held.closed())
                .await
                .is_err(),
            "the connection has not ended"
        );
        assert!(
            !reusable(&held, None),
            "a connection that has not ended and can write no more"
        );
        assert!(
            !reusable(&held, Some(&other)),
            "a connection that can write no more, when another is avoided"
        );
    }
}
