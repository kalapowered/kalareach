//! The quiet items that ask this phone to open a web address, as the page reads and presses them.
//!
//! A program in a session on a computer with no desktop can ask for a web address to be opened. The
//! computer raises a quiet item for it, and the phone shows it for one deliberate press. The page
//! never holds the address the item carries: native code keeps it, parses it once, and tells the page
//! only the facts it draws ([`LinkFacts`]). Opening reads the item again on the host and opens the
//! value native code kept, never a string the page sends.
//!
//! Three commands make up the surface. [`view`] gives the facts of one item, or the reason this phone
//! will not offer it. [`open`] takes the line the page drew and hands the kept address to the
//! platform's browser. [`dismiss`] ends an item on the computer and refuses a question that is not an
//! item. Nothing here prints an address: the facts' type, the refusal's type and the open's
//! parameters show none in their `Debug` form.

mod address;

pub use address::{ParsedLink, read_link};

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use companion_platform::link::HandOff;
use kr_protocol::ids::{EnvironmentId, QuestionId, QuestionRevision, SessionId};
use kr_protocol::question::{
    Question, QuestionCancelParams, QuestionKind, QuestionReadParams, QuestionState, QuietItem,
};
use kr_protocol::scalars::{Nullable, TimestampMs};
use serde::{Deserialize, Serialize};

use crate::agent::WorkerLinks;
use crate::state::AppState;

/// Names one item for [`view`] and [`dismiss`]: the session, the question and the revision the
/// person was shown.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkItemParams {
    /// The session that owns the item.
    pub session_id: SessionId,
    /// The item, as a question.
    pub question_id: QuestionId,
    /// The revision the person was shown.
    pub expected_revision: QuestionRevision,
}

/// What [`open`] is given: the item, and the line the page drew for its address.
///
/// The line is the facts' `drawn` text. Native code opens the address it kept only where the line
/// equals the one it would have drawn from that address.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkItemOpenParams {
    /// The session that owns the item.
    pub session_id: SessionId,
    /// The item, as a question.
    pub question_id: QuestionId,
    /// The revision the person was shown.
    pub expected_revision: QuestionRevision,
    /// The address line the page drew, as the facts gave it.
    pub drawn: String,
}

impl fmt::Debug for LinkItemOpenParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkItemOpenParams")
            .field("session_id", &self.session_id)
            .field("question_id", &self.question_id)
            .field("expected_revision", &self.expected_revision)
            .field("drawn", &"<address>")
            .finish()
    }
}

/// What the page draws of one item whose address this phone will offer.
///
/// The address is parsed once. The host is ASCII and lower case, and the registrable domain is a
/// span of it: bytes `domain_start` up to `domain_end`. The page draws the whole host with that span
/// marked, and says nothing of who owns the domain.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct LinkFacts {
    /// The session that owns the item.
    pub session_id: SessionId,
    /// The computer's environment, which names the computer the session runs on.
    pub environment_id: EnvironmentId,
    /// The item, as a question.
    pub question_id: QuestionId,
    /// The revision these facts were read at.
    pub revision: QuestionRevision,
    /// When the item ends if nothing else ends it.
    pub expires_at_ms: TimestampMs,
    /// The whole host, lower case ASCII.
    pub host: String,
    /// The byte in `host` where the registrable domain begins.
    pub domain_start: usize,
    /// The byte in `host` after the registrable domain ends.
    pub domain_end: usize,
    /// The port, when it is not the default one for `https`.
    pub port: Option<u16>,
    /// The path's shortened form: the first part of the path, cut at a character boundary and marked
    /// where it is cut. It holds no query and no fragment.
    pub path: String,
    /// The address line as it is drawn: the host, the port when there is one, and `path`. [`open`]
    /// takes it back unchanged.
    pub drawn: String,
}

impl fmt::Debug for LinkFacts {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkFacts")
            .field("session_id", &self.session_id)
            .field("question_id", &self.question_id)
            .field("revision", &self.revision)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("address", &"<address>")
            .finish_non_exhaustive()
    }
}

/// Why this phone does not offer an item, or does not open it.
///
/// The first group is the address's own: the page says a sentence by kind, offers Dismiss and shows
/// no address. The second group is the item's state on the computer. The third is what an open can
/// come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRefusalKind {
    /// The address is not `https`.
    NotHttps,
    /// A byte of the address is outside RFC 3986's set.
    BytesOutsideTheSet,
    /// The address does not parse.
    Unparsable,
    /// The address carries a user name or a password.
    Credentials,
    /// A label of the host is empty, longer than 63 bytes, or holds more than letters, digits and
    /// hyphens.
    BadLabel,
    /// The host ends in a dot.
    TrailingDot,
    /// The host is an IP address.
    IpAddress,
    /// A label of the host is punycode, whose letters this phone cannot show as they are.
    Punycode,
    /// The host's last labels are not a public suffix the compiled list knows.
    UnknownSuffix,
    /// The host is itself a public suffix: no domain stands before it.
    NoRegistrableDomain,
    /// The address is this application's own callback address.
    OwnCallback,
    /// The item holds no address.
    NoAddress,
    /// The computer says the item is no longer pending, or does not list it.
    Ended,
    /// The computer's item is not the one the person was shown: its revision or address differs.
    Changed,
    /// The item could not be read on the computer again, or is out of this device's reach.
    Unreachable,
    /// The question is not an item.
    NotAnItem,
    /// The line the page sent is not the one native code draws for the item.
    Mismatch,
    /// An open of the item is already running, or has been taken. A new item meets it too where the
    /// desk holds only opens of that kind and has no room.
    Busy,
    /// The phone has no default browser that takes the address: the system's choice for a web
    /// address is none, its chooser, a forward to another profile, an activity that cannot be used
    /// (not exported, disabled, suspended, or not among the listed matches), or an application that
    /// takes some web addresses and not every one. The person can act on it, so the item stays and
    /// nothing is ended.
    NoBrowser,
    /// The platform did not take the address.
    HandOffFailed,
}

/// A refusal. It carries its kind alone: an address that broke a rule never reaches the page, in
/// any form, so the person never has to judge such a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LinkRefusal {
    /// Why.
    pub kind: LinkRefusalKind,
}

impl LinkRefusal {
    /// A refusal of this kind.
    #[must_use]
    pub const fn of(kind: LinkRefusalKind) -> Self {
        Self { kind }
    }
}

/// What [`view`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LinkItemView {
    /// The item's address is one this phone offers.
    Facts {
        /// What the page draws.
        facts: LinkFacts,
    },
    /// The platform took an open of this item on this phone, and its end was not confirmed. The item
    /// does not open again from here until the desk lets the taken entry go, a day after its
    /// hand-off began, or until the application starts again. The answer is this outcome alone: it
    /// holds no facts and so no address, and the page draws the item with Dismiss alone, also in a
    /// sheet that is mounted anew.
    Consumed,
    /// It is not.
    Refused {
        /// Why.
        refusal: LinkRefusal,
    },
}

/// What [`open`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LinkItemOpened {
    /// The platform took the address.
    Opened {
        /// Whether the item was then ended on the computer. False means the end was not confirmed:
        /// the card stays with Dismiss, and the item does not open again until the desk lets the
        /// taken entry go, a day after its hand-off began, or until the application starts again.
        ended: bool,
    },
    /// Nothing was opened.
    Refused {
        /// Why.
        refusal: LinkRefusal,
    },
}

/// What [`dismiss`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LinkItemDismissed {
    /// The item is ended on the computer.
    Ended,
    /// It was not ended.
    Refused {
        /// Why.
        refusal: LinkRefusal,
    },
}

/// How many items the desk keeps at most. An item lives for as long as the computer says, and a
/// session holds few, so the bound is never met by a working computer. Where it is met, only an idle
/// entry makes room: no open that runs or that was taken is given up for room.
const MAX_KEPT: usize = 64;

/// One day. An idle entry stays kept for this long after the end that the computer gave its item, so
/// that a clock that runs ahead of the computer's never drops an entry whose item is still pending. An
/// entry whose open was taken stays kept for this long after its hand-off began, by this phone's
/// monotonic clock and never by a figure of the computer or by the wall clock: a computer that gives
/// an end in the past cannot make the phone forget a taken open, and a wall clock that is moved
/// cannot either.
const KEPT_FOR_MS: u64 = 86_400_000;

/// The same day as a span, for the age of an open that was taken.
const KEPT_FOR: Duration = Duration::from_millis(KEPT_FOR_MS);

/// Hands an address to the platform and says what that came to.
type Opener = Arc<dyn Fn(&str) -> HandOff + Send + Sync>;

/// Where an item's one open stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    /// Nothing has been opened, and no open runs.
    Idle,
    /// An open runs.
    Running,
    /// The platform took the address. The item does not open again from this device until the desk
    /// lets the taken entry go, a day after its hand-off began, or until the application starts
    /// again, whatever became of its end.
    Consumed,
}

/// One item as the person reviews it: the parsed value and where it came from.
#[derive(Clone)]
struct Kept {
    session_id: SessionId,
    environment_id: EnvironmentId,
    revision: QuestionRevision,
    expires_at_ms: TimestampMs,
    parsed: ParsedLink,
    taken: Taken,
    /// When the latest hand-off of this item began, by this phone's monotonic clock, which a change of
    /// the wall clock does not move. None before the first claim. A hand-off that the platform did not
    /// take frees the open and leaves this as it was; the next claim sets it again. It ages an entry
    /// whose open was taken. An entry whose open runs is never aged.
    handed_at: Option<Instant>,
}

/// The items this application has parsed for the person to review, by question.
///
/// What an item's address was is kept here, in memory, as the one parsed value: the display and the
/// opening both come from it. Nothing of it is stored, logged or printed. A restart of the
/// application empties the desk, and an item whose end was lost and that the computer still lists
/// can then be opened once more.
#[derive(Default)]
pub struct LinkDesk {
    kept: Mutex<HashMap<QuestionId, Kept>>,
    opener: Mutex<Option<Opener>>,
}

impl fmt::Debug for LinkDesk {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkDesk")
            .field(
                "kept",
                &self
                    .kept
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len(),
            )
            .finish_non_exhaustive()
    }
}

impl LinkDesk {
    /// Replaces the platform's opener with `opener`, which answers what handing the address over
    /// came to.
    pub fn use_opener(&self, opener: impl Fn(&str) -> HandOff + Send + Sync + 'static) {
        *self.opener.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(opener));
    }

    /// The one place an address leaves for the platform: the phone's own browser, or the stand-in a
    /// case set.
    async fn hand_off<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>, href: &str) -> HandOff {
        let opener = self
            .opener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match opener {
            Some(opener) => opener(href),
            None => companion_platform::link::hand_off(app, href).await,
        }
    }

    /// Keeps the parsed value of an item the person is shown, in place of an earlier one for the
    /// same question. Where an open of it has run, that stands: a lost end does not open it again
    /// until the desk lets the taken entry go, a day after its hand-off began, or until the
    /// application starts again.
    ///
    /// First the desk lets go of what has aged. An idle entry goes a day after the end that the
    /// computer gave its item. An entry whose open was taken goes a day after its hand-off began, by
    /// this phone's monotonic clock alone. That clock does not jump, and it stops while the phone
    /// sleeps, so an entry stays longer then, which is the safe side. An entry whose open runs is
    /// never aged: it is not let go while the hand-off is out, so that the mark of a taken open
    /// always finds it.
    ///
    /// At the bound, the idle entry that ends soonest makes room. An entry whose open runs or was
    /// taken is never given up for room: where every entry is one of those, the new item is refused
    /// as busy and nothing is dropped. What the entry's open stands in is answered.
    ///
    /// # Errors
    ///
    /// [`LinkRefusalKind::Busy`] where the desk is full and no entry is idle.
    fn keep(&self, question_id: QuestionId, entry: Kept) -> Result<Taken, LinkRefusalKind> {
        self.keep_at(question_id, entry, Instant::now())
    }

    /// [`Self::keep`] with the present of the sweep given: an open that was taken is aged by the span
    /// from its start to `now`.
    fn keep_at(
        &self,
        question_id: QuestionId,
        mut entry: Kept,
        now: Instant,
    ) -> Result<Taken, LinkRefusalKind> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let wall_ms = now_ms();
        kept.retain(|_, held| match held.taken {
            Taken::Idle => held.expires_at_ms.get().saturating_add(KEPT_FOR_MS) > wall_ms,
            Taken::Running => true,
            // A taken entry has a start on every path of the product (only a claim makes an open
            // run, and a claim sets the start), and an entry without one is let go.
            Taken::Consumed => held
                .handed_at
                .is_some_and(|began| now.saturating_duration_since(began) < KEPT_FOR),
        });
        if let Some(held) = kept.get(&question_id) {
            entry.taken = held.taken;
            entry.handed_at = held.handed_at;
        } else if kept.len() >= MAX_KEPT {
            let room = kept
                .iter()
                .filter(|(_, held)| held.taken == Taken::Idle)
                .min_by_key(|(_, held)| held.expires_at_ms.get())
                .map(|(held_id, _)| *held_id)
                .ok_or(LinkRefusalKind::Busy)?;
            kept.remove(&room);
        }
        let taken = entry.taken;
        kept.insert(question_id, entry);
        Ok(taken)
    }

    /// Takes the one open of an item, for the line the person was shown. The start is the present,
    /// read before the desk's lock is taken: a claim that waits for the lock carries a start that
    /// is earlier by that wait, and the sweep's span from a start to its present cannot go below
    /// zero.
    fn claim(&self, params: &LinkItemOpenParams) -> Result<Kept, LinkRefusalKind> {
        self.claim_at(params, Instant::now())
    }

    /// [`Self::claim`] with the start of the hand-off given: the claim sets it, in place of any start
    /// that an earlier hand-off of the item left.
    fn claim_at(&self, params: &LinkItemOpenParams, now: Instant) -> Result<Kept, LinkRefusalKind> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let held = kept
            .get_mut(&params.question_id)
            .filter(|held| {
                held.session_id == params.session_id && held.revision == params.expected_revision
            })
            .ok_or(LinkRefusalKind::Changed)?;
        if held.parsed.drawn() != params.drawn {
            return Err(LinkRefusalKind::Mismatch);
        }
        if held.taken != Taken::Idle {
            return Err(LinkRefusalKind::Busy);
        }
        held.taken = Taken::Running;
        held.handed_at = Some(now);
        Ok(held.clone())
    }

    /// Lets go of an item the computer has ended: its parsed value is no longer needed.
    fn forget(&self, question_id: QuestionId) {
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&question_id);
    }

    /// Moves an item's open from one state to another, where it stands in the first.
    fn move_taken(&self, question_id: QuestionId, from: Taken, to: Taken) {
        if let Some(held) = self
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&question_id)
            .filter(|held| held.taken == from)
        {
            held.taken = to;
        }
    }
}

/// An open that runs. Dropped before the platform took the address, for any reason, it frees the
/// item for another open.
struct Claim<'a> {
    desk: &'a LinkDesk,
    question_id: QuestionId,
    armed: bool,
}

impl<'a> Claim<'a> {
    const fn new(desk: &'a LinkDesk, question_id: QuestionId) -> Self {
        Self {
            desk,
            question_id,
            armed: true,
        }
    }

    /// The platform took the address: the item is spent.
    fn consume(&mut self) {
        self.armed = false;
        self.desk
            .move_taken(self.question_id, Taken::Running, Taken::Consumed);
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.desk
                .move_taken(self.question_id, Taken::Running, Taken::Idle);
        }
    }
}

/// The time now, in milliseconds since the epoch.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The address an item carries, as the computer gave it. An item that is a file carries none.
fn address_of(question: &Question) -> Option<&str> {
    match question.item.0.as_ref()? {
        QuietItem::Link { address } => address.0.as_deref(),
        QuietItem::File { .. } => None,
    }
}

/// Whether the item the computer lists now is the one that was kept: at the same revision, with an
/// address that parses to the kept value, on the computer it was read on. Nothing opens otherwise.
fn is_the_item_kept(
    held: &Kept,
    revision: QuestionRevision,
    address: Option<&str>,
    computer: Option<EnvironmentId>,
) -> bool {
    let same_address = address
        .and_then(|text| read_link(text).ok())
        .is_some_and(|fresh| fresh == held.parsed);
    revision == held.revision && same_address && computer == Some(held.environment_id)
}

/// Reads one item again on the computer, on the route the connection gives: the item, still pending,
/// or why it is not.
async fn one_question(
    state: &AppState,
    links: &WorkerLinks,
    opening: Option<&str>,
    session_id: SessionId,
    question_id: QuestionId,
) -> Result<Question, LinkRefusalKind> {
    let result = crate::questions::read(
        state,
        links,
        opening,
        QuestionReadParams {
            session_id,
            question_id: Nullable::some(question_id),
            include_resolved: true,
        },
    )
    .await
    .map_err(|_| LinkRefusalKind::Unreachable)?;
    let question = result
        .questions
        .into_iter()
        .find(|question| question.question_id == question_id && question.session_id == session_id)
        .ok_or(LinkRefusalKind::Ended)?;
    if question.kind != QuestionKind::Item {
        return Err(LinkRefusalKind::NotAnItem);
    }
    if question.state != QuestionState::Pending {
        return Err(LinkRefusalKind::Ended);
    }
    Ok(question)
}

/// Gives the facts of one item, or says that its open was taken, or gives the reason this phone does
/// not offer it. What is offered is kept, parsed, for [`open`].
pub async fn view(
    state: &AppState,
    links: &WorkerLinks,
    opening: Option<&str>,
    params: &LinkItemParams,
) -> LinkItemView {
    let refused = |kind| LinkItemView::Refused {
        refusal: LinkRefusal::of(kind),
    };
    let question =
        match one_question(state, links, opening, params.session_id, params.question_id).await {
            Ok(question) => question,
            Err(kind) => return refused(kind),
        };
    if question.revision != params.expected_revision {
        return refused(LinkRefusalKind::Changed);
    }
    let Some(text) = address_of(&question) else {
        return refused(LinkRefusalKind::NoAddress);
    };
    let parsed = match read_link(text) {
        Ok(parsed) => parsed,
        Err(kind) => return refused(kind),
    };
    let Some(environment_id) = state.questions().environment_of(question.question_id) else {
        return refused(LinkRefusalKind::Unreachable);
    };
    let domain = parsed.domain();
    let facts = LinkFacts {
        session_id: question.session_id,
        environment_id,
        question_id: question.question_id,
        revision: question.revision,
        expires_at_ms: question.expires_at_ms,
        host: parsed.host().to_owned(),
        domain_start: domain.start,
        domain_end: domain.end,
        port: parsed.port(),
        path: parsed.path().to_owned(),
        drawn: parsed.drawn(),
    };
    let kept = state.link_items().keep(
        question.question_id,
        Kept {
            session_id: question.session_id,
            environment_id,
            revision: question.revision,
            expires_at_ms: question.expires_at_ms,
            parsed,
            taken: Taken::Idle,
            handed_at: None,
        },
    );
    match kept {
        Ok(Taken::Consumed) => LinkItemView::Consumed,
        Ok(Taken::Idle | Taken::Running) => LinkItemView::Facts { facts },
        // A full desk refuses the item as busy, and the page then reads its words for an open that
        // runs ("This is already opening.") with Dismiss alone, though this item never opened. The
        // desk is full only where 64 entries run or were taken, and the computer did not confirm
        // each end of those that were taken. A sweep lets a taken entry go a day after its hand-off
        // began and a running one never; a dismissal frees a place only where the computer confirms
        // that end.
        Err(kind) => refused(kind),
    }
}

/// Opens the address of one item on the platform, once. The item is read again on the computer
/// first: nothing opens unless it is still pending and gives the address that was kept, and what
/// opens is the kept value, never a string the page sent. After a good hand-off the item is ended on
/// the computer by a command of its own, and the answer says whether that end was confirmed.
pub async fn open<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
    links: &WorkerLinks,
    opening: Option<&str>,
    params: &LinkItemOpenParams,
) -> LinkItemOpened {
    let refused = |kind| LinkItemOpened::Refused {
        refusal: LinkRefusal::of(kind),
    };
    let desk = state.link_items();
    let held = match desk.claim(params) {
        Ok(held) => held,
        Err(kind) => return refused(kind),
    };
    let mut claim = Claim::new(desk, params.question_id);
    let question =
        match one_question(state, links, opening, params.session_id, params.question_id).await {
            Ok(question) => question,
            Err(kind) => return refused(kind),
        };
    let computer = state.questions().environment_of(params.question_id);
    if !is_the_item_kept(&held, question.revision, address_of(&question), computer) {
        return refused(LinkRefusalKind::Changed);
    }
    // A refusal here leaves the item as it is: the claim is given back, nothing is ended, and the
    // person can press again, for instance after choosing a browser.
    match desk.hand_off(app, held.parsed.href()).await {
        HandOff::Taken => {}
        HandOff::NoBrowser => return refused(LinkRefusalKind::NoBrowser),
        HandOff::Refused => return refused(LinkRefusalKind::HandOffFailed),
    }
    claim.consume();
    // Opening and ending are two effects. The open is spent; the end is asked once, at the revision
    // of the read that just agreed, and an end whose answer is lost is never sent as another open.
    let ended = end(
        state,
        links,
        opening,
        params.session_id,
        params.question_id,
        question.revision,
    )
    .await;
    if ended {
        desk.forget(params.question_id);
    }
    LinkItemOpened::Opened { ended }
}

/// Ends one item on the computer with the narrow `question.cancel` at `revision`: true when the
/// computer says the item has ended.
async fn end(
    state: &AppState,
    links: &WorkerLinks,
    opening: Option<&str>,
    session_id: SessionId,
    question_id: QuestionId,
    revision: QuestionRevision,
) -> bool {
    crate::questions::cancel(
        state,
        links,
        opening,
        QuestionCancelParams {
            session_id,
            question_id,
            expected_revision: revision,
        },
    )
    .await
    .is_ok_and(|resolution| resolution.state.is_resolved())
}

/// Ends one item on the computer. It refuses every question that is not an item, and says an item
/// that is no longer pending has ended.
pub async fn dismiss(
    state: &AppState,
    links: &WorkerLinks,
    opening: Option<&str>,
    params: &LinkItemParams,
) -> LinkItemDismissed {
    let refused = |kind| LinkItemDismissed::Refused {
        refusal: LinkRefusal::of(kind),
    };
    let question =
        match one_question(state, links, opening, params.session_id, params.question_id).await {
            Ok(question) => question,
            Err(LinkRefusalKind::Ended) => return LinkItemDismissed::Ended,
            Err(kind) => return refused(kind),
        };
    let ended = end(
        state,
        links,
        opening,
        params.session_id,
        params.question_id,
        question.revision,
    )
    .await;
    if !ended {
        return refused(LinkRefusalKind::Unreachable);
    }
    state.link_items().forget(params.question_id);
    LinkItemDismissed::Ended
}

#[cfg(test)]
mod tests {
    use kr_protocol::scalars::Uuid;

    use super::*;

    /// A word that no rule of this module may print: every case looks for it.
    const SENTINEL: &str = "sentinel";

    fn facts() -> LinkFacts {
        LinkFacts {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            environment_id: EnvironmentId::new(Uuid::from_bytes([2; 16])),
            question_id: QuestionId::new(Uuid::from_bytes([3; 16])),
            revision: QuestionRevision::new(4),
            expires_at_ms: TimestampMs::new(5),
            host: "sentinelhost.example.com".to_owned(),
            domain_start: 13,
            domain_end: 24,
            port: Some(8443),
            path: "/sentinelpath".to_owned(),
            drawn: "sentinelhost.example.com:8443/sentinelpath".to_owned(),
        }
    }

    fn kept_entry() -> Kept {
        let parsed = read_link("https://sentinelhost.example.com/sentinelpath?q=sentinelquery")
            .expect("the address is read");
        Kept {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            environment_id: EnvironmentId::new(Uuid::from_bytes([2; 16])),
            revision: QuestionRevision::new(4),
            expires_at_ms: TimestampMs::new(u64::MAX),
            parsed,
            taken: Taken::Idle,
            handed_at: None,
        }
    }

    /// No form that a log or a panic message may print holds a word of the address: not the facts, not
    /// what an open is given, not a view's or an open's answer, not the desk that keeps the parsed
    /// value.
    #[test]
    fn nothing_that_can_be_printed_holds_a_word_of_the_address() {
        let open = LinkItemOpenParams {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            question_id: QuestionId::new(Uuid::from_bytes([3; 16])),
            expected_revision: QuestionRevision::new(4),
            drawn: "sentinelhost.example.com/sentinelpath".to_owned(),
        };
        let desk = LinkDesk::default();
        desk.keep(QuestionId::new(Uuid::from_bytes([3; 16])), kept_entry())
            .expect("the desk keeps the entry");
        assert_eq!(
            desk.kept.lock().expect("the desk").len(),
            1,
            "the desk holds the parsed value this case looks through"
        );
        let printed = [
            format!("{:?}", facts()),
            format!("{:#?}", facts()),
            format!("{:?}", LinkItemView::Facts { facts: facts() }),
            format!("{open:?}"),
            format!("{open:#?}"),
            format!("{desk:?}"),
            format!("{desk:#?}"),
            format!("{:?}", LinkRefusal::of(LinkRefusalKind::Changed)),
        ];
        for text in printed {
            assert!(
                !text.contains(SENTINEL),
                "a printed form holds a word of the address: {text}"
            );
        }
    }

    /// The view is told to the page in the one form that the page reads: the facts hold exactly the
    /// members of the page's type and none that says whether the open was taken, and an item whose
    /// open was taken is the outcome `consumed` alone, with no facts.
    #[test]
    fn the_view_is_told_as_facts_or_consumed_or_a_refusal_in_the_form_the_page_reads() {
        let facts = serde_json::to_value(LinkItemView::Facts { facts: facts() })
            .expect("the facts are told");
        assert_eq!(facts["outcome"], "facts");
        let mut members: Vec<&str> = facts["facts"]
            .as_object()
            .expect("the facts are an object")
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        assert_eq!(
            members,
            [
                "domain_end",
                "domain_start",
                "drawn",
                "environment_id",
                "expires_at_ms",
                "host",
                "path",
                "port",
                "question_id",
                "revision",
                "session_id"
            ]
        );
        assert_eq!(
            serde_json::to_value(LinkItemView::Consumed).expect("the outcome is told"),
            serde_json::json!({ "outcome": "consumed" })
        );
        assert_eq!(
            serde_json::to_value(LinkItemView::Refused {
                refusal: LinkRefusal::of(LinkRefusalKind::Busy)
            })
            .expect("the refusal is told"),
            serde_json::json!({ "outcome": "refused", "refusal": { "kind": "busy" } })
        );
    }

    /// The latest an entry ends in the cases of the desk's bound: far enough ahead that the clock
    /// never drops one.
    const FAR: u64 = 4_000_000_000_000;

    fn id_of(number: u8) -> QuestionId {
        QuestionId::new(Uuid::from_bytes([number; 16]))
    }

    /// An entry whose open stands in `taken`, began just now where it does not stand idle, and which
    /// ends `ends` milliseconds after `FAR`.
    fn entry_in(taken: Taken, ends: u64) -> Kept {
        Kept {
            expires_at_ms: TimestampMs::new(FAR + ends),
            taken,
            handed_at: (taken != Taken::Idle).then(Instant::now),
            ..kept_entry()
        }
    }

    /// An entry whose item the computer says ended at `ended_at_ms`, and whose open stands in `taken`
    /// and began just now where it does not stand idle.
    fn entry_ended(taken: Taken, ended_at_ms: u64) -> Kept {
        Kept {
            expires_at_ms: TimestampMs::new(ended_at_ms),
            ..entry_in(taken, 0)
        }
    }

    /// The start of the hand-off that the desk holds for an item.
    fn began_of(desk: &LinkDesk, number: u8) -> Instant {
        desk.kept
            .lock()
            .expect("the desk")
            .get(&id_of(number))
            .and_then(|held| held.handed_at)
            .expect("the entry holds the start of its hand-off")
    }

    fn taken_of(desk: &LinkDesk, number: u8) -> Option<Taken> {
        desk.kept
            .lock()
            .expect("the desk")
            .get(&id_of(number))
            .map(|held| held.taken)
    }

    fn held_by(desk: &LinkDesk) -> usize {
        desk.kept.lock().expect("the desk").len()
    }

    /// The item that the computer lists at the open is the kept one only where its revision, its
    /// address and its computer all agree: each part alone refuses, and so does a missing one.
    #[test]
    fn an_item_is_the_kept_one_only_where_revision_address_and_computer_all_agree() {
        let held = kept_entry();
        let address = Some("https://sentinelhost.example.com/sentinelpath?q=sentinelquery");
        let computer = Some(held.environment_id);
        assert!(is_the_item_kept(&held, held.revision, address, computer));
        assert!(
            !is_the_item_kept(&held, QuestionRevision::new(5), address, computer),
            "a revision that moved"
        );
        assert!(
            !is_the_item_kept(
                &held,
                held.revision,
                Some("https://sentinelhost.example.com/other"),
                computer
            ),
            "another address"
        );
        assert!(
            !is_the_item_kept(&held, held.revision, Some("not an address"), computer),
            "an address that does not parse"
        );
        assert!(
            !is_the_item_kept(&held, held.revision, None, computer),
            "no address"
        );
        let other = Some(EnvironmentId::new(Uuid::from_bytes([9; 16])));
        assert!(
            !is_the_item_kept(&held, held.revision, address, other),
            "another computer"
        );
        assert!(
            !is_the_item_kept(&held, held.revision, address, None),
            "a computer that is not known"
        );
    }

    /// A question whose item is a file carries no address, so the open finds none to agree with the
    /// address that was kept: nothing opens, though the revision and the computer are the kept ones.
    #[test]
    fn a_file_item_gives_no_address_and_the_open_refuses_it() {
        use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
        use kr_protocol::ids::{ApplicationInstanceId, ConnectionId, OfferId, SessionEpoch};
        use kr_protocol::question::QuestionSource;
        use kr_protocol::scalars::U64;

        let held = kept_entry();
        let file = Question {
            question_id: QuestionId::new(Uuid::from_bytes([3; 16])),
            revision: held.revision,
            state: QuestionState::Pending,
            session_id: held.session_id,
            session_epoch: SessionEpoch::V1,
            kind: QuestionKind::Item,
            context: String::new(),
            question: String::new(),
            choices: Vec::new(),
            source: QuestionSource {
                application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([2; 16])),
                process: ProcessStartIdentity::new(4242, ProcessStartSource::MacosProcBsdInfo, 77),
                executable: Nullable::null(),
                agent_label: Nullable::null(),
                connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
                launch_channel: true,
                session_member: true,
                ancestry: true,
                agent_binding_revision: Nullable::null(),
            },
            created_at_ms: TimestampMs::new(1_000),
            expires_at_ms: TimestampMs::new(u64::MAX),
            answer: Nullable::null(),
            resolved_at_ms: Nullable::null(),
            item: Nullable::some(QuietItem::File {
                offer_id: OfferId::new(Uuid::from_bytes([5; 16])),
                name: Nullable::some("report.pdf".to_owned()),
                byte_len: U64::new(10),
            }),
        };
        assert_eq!(address_of(&file), None, "a file item gives no address");
        assert!(
            !is_the_item_kept(
                &held,
                file.revision,
                address_of(&file),
                Some(held.environment_id)
            ),
            "an item that is a file is not the kept link"
        );
    }

    /// Keeping an item again answers what its open stands in, so that a view of an item whose open
    /// was taken says so and no other view does. The open reaches each state as an open does: the
    /// claim starts the hand-off and stamps its start by this phone's monotonic clock, and the end
    /// of the hand-off marks the open as taken.
    #[test]
    fn keeping_an_item_again_answers_the_state_of_its_open() {
        let desk = LinkDesk::default();
        let held = entry_in(Taken::Idle, 0);
        let open = LinkItemOpenParams {
            session_id: held.session_id,
            question_id: id_of(1),
            expected_revision: held.revision,
            drawn: held.parsed.drawn(),
        };
        assert_eq!(desk.keep(id_of(1), held), Ok(Taken::Idle));
        desk.claim(&open).expect("the open is claimed");
        let mut claim = Claim::new(&desk, id_of(1));
        assert_eq!(
            desk.keep(id_of(1), entry_in(Taken::Idle, 0)),
            Ok(Taken::Running)
        );
        claim.consume();
        assert_eq!(
            desk.keep(id_of(1), entry_in(Taken::Idle, 0)),
            Ok(Taken::Consumed)
        );
    }

    /// The sweep by the end that the computer gave reads idle entries only: an idle entry whose item
    /// ended long ago goes, and an entry whose open was taken stays, whatever end the computer gave.
    #[test]
    fn the_sweep_by_the_computers_end_lets_go_of_idle_entries_only() {
        let desk = LinkDesk::default();
        desk.keep(id_of(1), entry_ended(Taken::Idle, 1))
            .expect("the idle entry is kept");
        desk.keep(id_of(2), entry_ended(Taken::Consumed, 1))
            .expect("the entry whose open was taken is kept");
        desk.keep(id_of(3), entry_in(Taken::Idle, 0))
            .expect("a new item is kept, and the desk is swept");
        assert_eq!(
            taken_of(&desk, 1),
            None,
            "an idle entry whose item ended long ago is let go"
        );
        assert_eq!(
            taken_of(&desk, 2),
            Some(Taken::Consumed),
            "a taken open is kept though the computer gave an end in the past"
        );
        assert_eq!(taken_of(&desk, 3), Some(Taken::Idle));
    }

    /// A minute: the margin on each side of the day in the cases of an entry's age.
    const MINUTE: Duration = Duration::from_secs(60);

    /// An entry whose open was taken is aged by the span from the start of its hand-off to the
    /// sweep's present, by the monotonic clock: inside the day it is kept, whatever end the computer
    /// gave, and past the day it is let go, whatever end the computer gave. The case gives the sweep
    /// a present after the entry's start, and reads no clock to go back from.
    #[test]
    fn an_open_that_was_taken_is_let_go_a_day_after_its_hand_off_began() {
        let desk = LinkDesk::default();
        desk.keep(id_of(1), entry_ended(Taken::Consumed, 1))
            .expect("the entry with an end long past is kept");
        desk.keep(id_of(2), entry_ended(Taken::Consumed, FAR))
            .expect("the entry with an end far ahead is kept");
        let began = began_of(&desk, 1);
        desk.keep_at(
            id_of(3),
            entry_in(Taken::Idle, 0),
            began + KEPT_FOR - MINUTE,
        )
        .expect("a new item is kept, and the desk is swept a minute short of the day");
        assert_eq!(
            taken_of(&desk, 1),
            Some(Taken::Consumed),
            "a taken open inside the day is kept though the computer's end is long past"
        );
        assert_eq!(
            taken_of(&desk, 2),
            Some(Taken::Consumed),
            "a taken open inside the day is kept"
        );
        desk.keep_at(
            id_of(4),
            entry_in(Taken::Idle, 0),
            began + KEPT_FOR + MINUTE,
        )
        .expect("a new item is kept, and the desk is swept a minute past the day");
        assert_eq!(
            taken_of(&desk, 1),
            None,
            "a taken open older than the day is let go"
        );
        assert_eq!(
            taken_of(&desk, 2),
            None,
            "a taken open older than the day is let go though the computer's end is far ahead"
        );
    }

    /// An entry whose open runs never ages: a sweep two days after its hand-off began, for an item
    /// that the computer says ended long ago, keeps it, so that the mark of the open's end finds it.
    #[test]
    fn an_open_that_runs_is_never_let_go_by_age() {
        let desk = LinkDesk::default();
        desk.keep(id_of(1), entry_ended(Taken::Running, 1))
            .expect("the entry whose open runs is kept");
        let began = began_of(&desk, 1);
        desk.keep_at(id_of(2), entry_in(Taken::Idle, 0), began + KEPT_FOR * 2)
            .expect("a new item is kept, and the desk is swept two days after the start");
        assert_eq!(
            taken_of(&desk, 1),
            Some(Taken::Running),
            "an open that runs is kept whatever the span since its start"
        );
    }

    /// A claim after a hand-off that the platform did not take sets a new start: the age of the open
    /// that is then taken counts from the second claim, and never from the first. The case gives both
    /// claims their start and the sweeps their present, two minutes apart for the claims, and reads
    /// no clock to go back from.
    #[test]
    fn a_claim_after_a_refused_hand_off_sets_a_new_start_for_the_age_of_the_open() {
        let desk = LinkDesk::default();
        let held = entry_in(Taken::Idle, 0);
        let open = LinkItemOpenParams {
            session_id: held.session_id,
            question_id: id_of(1),
            expected_revision: held.revision,
            drawn: held.parsed.drawn(),
        };
        desk.keep(id_of(1), held).expect("the item is kept");
        let first = Instant::now();
        let second = first + MINUTE * 2;
        desk.claim_at(&open, first)
            .expect("the first open is claimed");
        drop(Claim::new(&desk, id_of(1)));
        assert_eq!(
            taken_of(&desk, 1),
            Some(Taken::Idle),
            "a hand-off that the platform did not take frees the item"
        );
        desk.claim_at(&open, second)
            .expect("the item is claimed again later");
        Claim::new(&desk, id_of(1)).consume();
        assert_eq!(
            taken_of(&desk, 1),
            Some(Taken::Consumed),
            "the second hand-off was taken"
        );
        desk.keep_at(
            id_of(2),
            entry_in(Taken::Idle, 0),
            first + KEPT_FOR + MINUTE,
        )
        .expect(
            "a new item is kept, and the desk is swept a day and a minute after the first start",
        );
        assert_eq!(
            taken_of(&desk, 1),
            Some(Taken::Consumed),
            "the age of a taken open counts from the claim that took it, not from an earlier one"
        );
        desk.keep_at(
            id_of(3),
            entry_in(Taken::Idle, 0),
            second + KEPT_FOR + MINUTE,
        )
        .expect(
            "a new item is kept, and the desk is swept a day and a minute after the second start",
        );
        assert_eq!(
            taken_of(&desk, 1),
            None,
            "a taken open older than the day, from the claim that took it, is let go"
        );
    }

    /// A sweep that runs while a hand-off is out, for an item that the computer says ended long ago,
    /// keeps the entry, so that the mark of the taken open finds it.
    #[test]
    fn a_sweep_while_a_hand_off_is_out_keeps_the_entry_and_the_end_of_the_open_marks_it() {
        let desk = LinkDesk::default();
        let held = entry_ended(Taken::Idle, 1);
        let open = LinkItemOpenParams {
            session_id: held.session_id,
            question_id: id_of(1),
            expected_revision: held.revision,
            drawn: held.parsed.drawn(),
        };
        desk.keep(id_of(1), held).expect("the entry is kept");
        desk.claim(&open).expect("the open is claimed");
        let mut claim = Claim::new(&desk, id_of(1));
        desk.keep(id_of(2), entry_in(Taken::Idle, 0))
            .expect("a new item is kept, and the desk is swept");
        assert_eq!(
            taken_of(&desk, 1),
            Some(Taken::Running),
            "an open that runs is not let go while its hand-off is out"
        );
        assert_eq!(
            desk.keep(id_of(1), entry_ended(Taken::Idle, 1)),
            Ok(Taken::Running),
            "a view of it says that the open runs"
        );
        claim.consume();
        assert_eq!(
            taken_of(&desk, 1),
            Some(Taken::Consumed),
            "the end of the hand-off marks the entry as taken"
        );
    }

    /// More items are viewed than the desk holds, and the two that end soonest are an open that was
    /// taken and an open that runs: each is still what it was after every view, and the idle entry
    /// that ends soonest is the one that makes room.
    #[test]
    fn the_desk_gives_up_an_idle_entry_at_its_bound_and_never_an_open_that_runs_or_was_taken() {
        let desk = LinkDesk::default();
        desk.keep(id_of(0), entry_in(Taken::Consumed, 0))
            .expect("the first item is kept");
        desk.keep(id_of(1), entry_in(Taken::Running, 1))
            .expect("the second item is kept");
        let viewed = u8::try_from(MAX_KEPT * 2).expect("the bound is small");
        for number in 2..viewed {
            desk.keep(id_of(number), entry_in(Taken::Idle, u64::from(number)))
                .expect("an idle entry makes room");
            assert!(
                held_by(&desk) <= MAX_KEPT,
                "the desk holds more than its bound after item {number}"
            );
        }
        assert_eq!(held_by(&desk), MAX_KEPT);
        assert_eq!(taken_of(&desk, 0), Some(Taken::Consumed));
        assert_eq!(taken_of(&desk, 1), Some(Taken::Running));
        assert_eq!(
            taken_of(&desk, 2),
            None,
            "the idle entry that ends soonest made room"
        );
        assert_eq!(
            taken_of(&desk, viewed - 1),
            Some(Taken::Idle),
            "the item viewed last is kept"
        );
    }

    /// Where every entry runs or was taken the desk has no room to give: the new item is refused by
    /// its kind, and nothing that the desk holds changes. A place that is let go admits it.
    #[test]
    fn a_desk_that_holds_only_opens_that_run_or_were_taken_refuses_a_new_item_by_its_kind() {
        let desk = LinkDesk::default();
        let bound = u8::try_from(MAX_KEPT).expect("the bound is small");
        for number in 0..bound {
            let taken = if number < bound / 2 {
                Taken::Consumed
            } else {
                Taken::Running
            };
            desk.keep(id_of(number), entry_in(taken, u64::from(number)))
                .expect("the desk has room");
        }
        assert_eq!(held_by(&desk), MAX_KEPT);
        assert_eq!(
            desk.keep(id_of(200), entry_in(Taken::Idle, 0)),
            Err(LinkRefusalKind::Busy)
        );
        assert_eq!(held_by(&desk), MAX_KEPT, "the refusal drops no entry");
        assert_eq!(taken_of(&desk, 200), None, "the refused item is not kept");
        assert_eq!(taken_of(&desk, 0), Some(Taken::Consumed));
        assert_eq!(taken_of(&desk, bound - 1), Some(Taken::Running));
        desk.keep(id_of(0), entry_in(Taken::Idle, 0))
            .expect("an item that the desk holds is kept again at the bound");
        assert_eq!(
            taken_of(&desk, 0),
            Some(Taken::Consumed),
            "kept again, an open that was taken is still taken"
        );
        desk.forget(id_of(1));
        desk.keep(id_of(200), entry_in(Taken::Idle, 0))
            .expect("a place that was let go admits the new item");
        assert_eq!(taken_of(&desk, 200), Some(Taken::Idle));
    }
}
