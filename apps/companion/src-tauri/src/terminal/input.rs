//! What a raw terminal view sends the program it shows: control of the session's input, the wheel,
//! and keys.
//!
//! Control is the session's single input lease (section 8). A view takes it only when the person
//! asks, and taking it is an immediate takeover: whoever held it loses it, without being asked. The
//! view gives it back when the person looks around, when the view closes or ends, and at the first
//! write the session refuses. Every write carries the lease's epoch and the next number of the
//! view's ordered input stream, and once a write of an epoch is refused the view never writes under
//! that epoch again: some refusals take the write's number and some do not, so the stream's next
//! number is no longer known. Taking control again takes a new epoch, whose stream starts afresh.
//!
//! The page numbers its control requests, taking and giving back, in the order it makes them, and
//! names on every wheel turn and every key the take it made them under. The view takes a request
//! only if its number is above the last it took, and writes an input only while it holds the lease
//! for exactly the take the input names. So nothing the person did in one period of control is
//! written in another, whatever order the page's calls arrive in, and an answer for an epoch the
//! view no longer holds changes nothing.
//!
//! The wheel reaches the program only as the program asked for it: as wheel events at a cell of the
//! session's grid, while it reports the mouse, in the encoding it chose. A wheel never becomes arrow
//! keys. Keys, text and paste reach it through the shared key encoder, in the encoding the
//! program negotiated (`keys`); the page names keys and never spells a byte.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use kr_client::projection::{ProjectedModeSpelling, Screen};
use kr_keys::{Modifiers, MouseAction, MouseEncoding, MouseEvent, WheelDirection};
use kr_protocol::envelope::ParamsValue;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{InputLeaseEpoch, InputSequence, RequestId};
use kr_protocol::input::InputAcquireResult;
use kr_protocol::recovery::EventsSnapshotResult;
use serde::Deserialize;

use super::keys::{
    Identity, KeyAction, KeyName, KeypadCode, Pasted, Pressed, Presses, Scalar, Text, TypedKey,
};
use super::screen::{ControlState, TerminalControl, Wheel};
use crate::launch::Shortcut;

/// The terminal profile a view declares when it attaches.
///
/// It names this view rather than any terminal. The session's keyboard table gives it what the
/// view's keys produce: the ordinary encoding, `modifyOtherKeys`, and the Kitty protocol's
/// disambiguation and event types (`keys`). It never hands a profile it has not qualified its live
/// output, so a view is always drawn the session's screen as a projection. Declaring no profile at
/// all would leave the session nothing to establish about the view's keys, and every takeover would
/// be refused.
pub(super) const PROFILE: &str = "kalareach-companion";

/// The most wheel turns one input carries.
///
/// A page of the tallest grid a session can have (1,024 rows) fits, and 1,024 of the longest
/// report a wheel turn makes are 16 KiB, well inside one input frame.
pub const MAX_TURNS: u16 = 1024;

/// What the command says when a view is sent a wheel turn or keys it may not write.
const NOT_CONTROLLING: &str = "This view does not control the program.";

/// What the command says when the view the page names has ended, or was never open.
pub(super) const ENDED: &str = "This view has ended, and took nothing.";

/// Why control ended when the program started reading keys in a form the view does not produce.
const ENDED_BY_ENCODING: &str =
    "Control ended: the program now reads keys in a form this view cannot send.";

/// Why a view did not take an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The view does not control the program under the take the input names, or it has ended.
    NotControlling(String),
    /// The view controls the program, and the input cannot reach it as the program reads keys now,
    /// or before the view holds the session's screen. Nothing was written, and control is kept.
    Unsent(String),
}

impl Refused {
    /// The words the page is given.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::NotControlling(message) | Self::Unsent(message) => message,
        }
    }
}

/// What the page says to a view, in the shape the page sends it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    /// Take control of the program, as the page's control request `number`.
    #[serde(deserialize_with = "read_take")]
    Take {
        /// The page's number for this request.
        number: u64,
        /// A shortcut quotes this generation and takes only a free lease.
        /// A manual takeover has no generation and needs no lease read.
        shortcut: Option<Shortcut>,
    },
    /// Give control back, as the page's control request `number`.
    Release {
        /// The page's number for this request.
        number: u64,
    },
    /// Turn the program's wheel at a cell of the session's grid.
    Wheel {
        /// The number of the take the turn was made under.
        take: u64,
        /// The cell's column in the session's grid, from 0.
        column: u32,
        /// The cell's line of the live screen, from 0.
        line: u32,
        /// How many times, towards the person when positive.
        turns: Turns,
        /// Whether Shift was held.
        shift: bool,
        /// Whether Alt was held.
        alt: bool,
        /// Whether Control was held.
        control: bool,
    },
    /// A key went down, repeated, or came up.
    Key {
        /// The number of the take the key was made under.
        take: u64,
        /// What the key made, or its name.
        key: KeyName,
        /// The character it makes with nothing held, where the platform said.
        base: Option<Scalar>,
        /// The keypad key it is, if it is one.
        keypad: Option<KeypadCode>,
        /// Whether Shift was held.
        shift: bool,
        /// Whether Alt was held.
        alt: bool,
        /// Whether Control was held.
        control: bool,
        /// Whether Caps Lock was on.
        caps_lock: bool,
        /// Whether Num Lock was on.
        num_lock: bool,
        /// What happened to it.
        event: KeyAction,
    },
    /// Text that came with no key: what an input method, a software keyboard or dictation
    /// committed.
    Text {
        /// The number of the take the text was made under.
        take: u64,
        /// The text.
        text: Text,
    },
    /// Text the person pasted.
    Paste {
        /// The number of the take the paste was made under.
        take: u64,
        /// The text.
        text: Pasted,
    },
}

// The presence of a checked generation is the condition the lease carries.
// A missing generation must never turn a conditional take into a manual one.
fn read_take<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<(u64, Option<Shortcut>), D::Error> {
    #[derive(Deserialize)]
    #[serde(
        deny_unknown_fields,
        expecting = "struct variant Input::Take with 5 elements"
    )]
    struct Take {
        number: u64,
        #[serde(default)]
        only_if_free: bool,
        #[serde(default, deserialize_with = "crate::launch::generation")]
        expected_foreground: Option<u32>,
        #[serde(default, deserialize_with = "crate::launch::number")]
        shortcut: Option<u64>,
        #[serde(default, deserialize_with = "crate::launch::contact_id")]
        expected_contact: Option<kr_protocol::scalars::Uuid>,
    }

    let take = Take::deserialize(input)?;
    if take.only_if_free != take.expected_foreground.is_some() {
        return Err(serde::de::Error::custom(
            "a shortcut takeover requires only_if_free and expected_foreground together",
        ));
    }
    let shortcut = Shortcut::read(
        take.expected_foreground,
        take.shortcut,
        take.expected_contact,
    )
    .map_err(serde::de::Error::custom)?;
    Ok((take.number, shortcut))
}

impl Input {
    /// The key a key input names, and what happened to it.
    #[must_use]
    pub fn typed_key(&self) -> Option<(TypedKey, KeyAction)> {
        let Self::Key {
            key,
            base,
            keypad,
            shift,
            alt,
            control,
            caps_lock,
            num_lock,
            event,
            ..
        } = self
        else {
            return None;
        };
        Some((
            TypedKey {
                key: key.clone(),
                base: *base,
                keypad: *keypad,
                modifiers: Modifiers {
                    shift: *shift,
                    alt: *alt,
                    control: *control,
                    superkey: false,
                },
                locks: kr_keys::Locks {
                    caps_lock: *caps_lock,
                    num_lock: *num_lock,
                },
            },
            *event,
        ))
    }
}

/// How many times a wheel turns: towards the person when positive, never not at all, and at most
/// [`MAX_TURNS`] either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "i32")]
pub struct Turns(i32);

impl TryFrom<i32> for Turns {
    type Error = String;

    fn try_from(turns: i32) -> Result<Self, String> {
        if turns == 0 || turns.unsigned_abs() > u32::from(MAX_TURNS) {
            return Err(format!(
                "a wheel turns between 1 and {MAX_TURNS} times either way, not {turns}"
            ));
        }
        Ok(Self(turns))
    }
}

impl Turns {
    /// Which way the wheel turns.
    const fn direction(self) -> WheelDirection {
        if self.0 > 0 {
            WheelDirection::Down
        } else {
            WheelDirection::Up
        }
    }

    /// How many times it turns.
    fn count(self) -> usize {
        usize::try_from(self.0.unsigned_abs()).unwrap_or(usize::MAX)
    }
}

/// Whether a wheel turn over `screen` reaches its program, and why not.
///
/// The program reports the mouse while DEC mode 1000, 1002 or 1003 is set. It chooses the encoding:
/// SGR with 1006, the original report otherwise, and UTF-8 coordinates with 1005, which 1006
/// overrides and which no encoder here writes.
#[must_use]
pub fn wheel_of(screen: &Screen) -> Wheel {
    let set = |mode| screen.mode(ProjectedModeSpelling::Dec, mode);
    if !(set(1000) || set(1002) || set(1003)) {
        Wheel::Unreported
    } else if set(1005) && !set(1006) {
        Wheel::Unwritable
    } else {
        Wheel::Reaches
    }
}

/// The reports `turns` of the wheel at `column` and `line` of `screen` make, with `modifiers` held,
/// or nothing when none reaches the program: it does not report the mouse, or not in an encoding
/// this view writes, the cell is outside the session's grid, or the original report has no room for
/// its column or line. Nothing is rounded: a cell the program cannot be told is no turn at all.
#[must_use]
pub fn wheel_reports(
    screen: &Screen,
    column: u32,
    line: u32,
    turns: Turns,
    modifiers: Modifiers,
) -> Option<Vec<u8>> {
    if wheel_of(screen) != Wheel::Reaches {
        return None;
    }
    if u64::from(column) >= screen.dimensions.columns.get()
        || u64::from(line) >= screen.dimensions.rows.get()
    {
        return None;
    }
    let encoding = if screen.mode(ProjectedModeSpelling::Dec, 1006) {
        MouseEncoding::Sgr
    } else {
        MouseEncoding::X10
    };
    let report = kr_keys::mouse(
        MouseEvent {
            action: MouseAction::Wheel(turns.direction()),
            column,
            row: line,
            modifiers,
        },
        encoding,
    )
    .ok()?;
    Some(report.repeat(turns.count()))
}

/// The lease a view holds, the next number of its input stream, and the presses written under it,
/// which go with it.
#[derive(Debug)]
struct Held {
    epoch: InputLeaseEpoch,
    next: u64,
    presses: Presses,
}

/// A call the lease owes the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owed {
    /// Read the session's lease, which a take that goes only where it is free waits for.
    ReadLease,
    /// Ask for the lease.
    Acquire,
    /// Give back the lease at this epoch.
    Release(InputLeaseEpoch),
}

/// Where a write goes: the lease's epoch, and its number in the view's input stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Writing {
    pub epoch: InputLeaseEpoch,
    pub sequence: InputSequence,
}

/// Whether a view controls the program, and what it owes the session for it.
///
/// It converges on the newest control request the page made: taking control asks for the lease
/// once, while none is held and none is asked for; giving it back stops the writing at once and
/// releases what is held; a lease that arrives after the person gave control back is released as it
/// arrives, and restores nothing.
#[derive(Debug, Default)]
pub struct Lease {
    /// The number of the newest control request taken, 0 before the first.
    asked: u64,
    /// Whether that request asks for control, and nothing has ended it since.
    wanted: bool,
    /// The lease the view holds.
    held: Option<Held>,
    /// The acquire in flight.
    acquiring: Option<RequestId>,
    /// Which shortcut generation quoted the epoch of the acquire in flight.
    quoting: Option<Shortcut>,
    /// The generation of the current conditional take, including while its lease read waits.
    shortcut: Option<Shortcut>,
    /// The read of the lease in flight, which such a take waits for.
    reading: Option<(RequestId, Shortcut)>,
    /// The epoch of the lease as that read showed it free: the acquire quotes it.
    expected: Option<InputLeaseEpoch>,
    /// Leases the view holds and has to give back, oldest first.
    owed: VecDeque<InputLeaseEpoch>,
    /// The releases in flight. Their answers change nothing: a release the session refuses is of a
    /// lease the view no longer held.
    releasing: BTreeSet<RequestId>,
    /// The writes in flight, and the epoch each was written under.
    writes: BTreeMap<RequestId, InputLeaseEpoch>,
    /// Why control last ended or was refused, until a newer request.
    ended: Option<String>,
}

impl Lease {
    /// The page's control request `number`: a take when `take`, a release otherwise. A request
    /// whose number is not above the newest taken came after it, and changes nothing. Returns
    /// whether control changed.
    pub fn request(&mut self, number: u64, take: bool) -> bool {
        if number <= self.asked {
            return false;
        }
        self.asked = number;
        self.wanted = take;
        self.shortcut = None;
        self.expected = None;
        self.ended = None;
        if !take && let Some(held) = self.held.take() {
            self.owed.push_back(held.epoch);
        }
        true
    }

    /// The page's take `number`, made only where the session's lease is free as this view reads it:
    /// the view reads the lease first, and the acquire quotes the epoch of that read, so that a
    /// holder that came in since makes the session refuse it. Returns whether control changed.
    pub fn request_if_free(&mut self, number: u64, shortcut: Shortcut) -> bool {
        let changed = self.request(number, true);
        if changed {
            self.shortcut = Some(shortcut);
        }
        changed
    }

    /// Stop a shortcut that crossed a native pause before its next call.
    pub fn cancel_paused(&mut self, foreground: u32) -> bool {
        if self.held.is_none()
            && self
                .shortcut
                .is_some_and(|expected| expected.foreground != foreground)
        {
            return self.cancel_shortcut("Start cancelled because the app paused.");
        }
        false
    }

    pub(super) const fn requested(&self) -> u64 {
        self.asked
    }

    /// The identity of the conditional take. Manual control has no generation.
    pub const fn shortcut(&self) -> Option<Shortcut> {
        self.shortcut
    }

    /// Either answer can advance or settle control, even for a cancelled take.
    pub(super) const fn awaiting_lease(&self) -> bool {
        self.reading.is_some() || self.acquiring.is_some()
    }

    /// A late acquisition after release must go straight back to the worker.
    pub(super) const fn returning_grant(&self) -> bool {
        self.acquiring.is_some() && !self.wanted
    }

    pub(super) const fn awaiting_shortcut(&self) -> bool {
        self.reading.is_some() || self.quoting.is_some()
    }

    pub(super) fn pending(&self) -> Option<Shortcut> {
        self.shortcut.filter(|_| self.wanted && self.held.is_none())
    }

    /// A late grant goes back unless a manual take supersedes this request.
    pub fn cancel_shortcut(&mut self, reason: &'static str) -> bool {
        self.expected = None;
        self.refused(reason.to_owned())
    }

    /// The next call the lease owes the session, if any: leases to give back first, then the one
    /// acquire a take needs, after the read of the lease that a take only where it is free needs.
    pub fn owed(&mut self) -> Option<Owed> {
        if let Some(epoch) = self.owed.pop_front() {
            return Some(Owed::Release(epoch));
        }
        if !(self.wanted && self.held.is_none() && self.acquiring.is_none()) {
            return None;
        }
        if self.shortcut.is_some() && self.expected.is_none() {
            return self.reading.is_none().then_some(Owed::ReadLease);
        }
        Some(Owed::Acquire)
    }

    /// The epoch the next acquire quotes: the one that a take only where the lease is free read
    /// free, and none for any other take.
    #[must_use]
    pub const fn expected_epoch(&self) -> Option<InputLeaseEpoch> {
        self.expected
    }

    /// The view sent the call `owed` handed it, under `request`.
    pub fn sent(&mut self, call: Owed, request: RequestId) {
        match call {
            Owed::ReadLease => self.reading = self.shortcut.map(|generation| (request, generation)),
            Owed::Acquire => {
                self.acquiring = Some(request);
                self.quoting = self.shortcut;
            }
            Owed::Release(_) => {
                self.releasing.insert(request);
            }
        }
    }

    /// Whether `request` is one of the lease's calls, whose answer is the lease's.
    #[must_use]
    pub fn owns(&self, request: RequestId) -> bool {
        self.acquiring == Some(request)
            || self.reading.is_some_and(|(id, _)| id == request)
            || self.releasing.contains(&request)
            || self.writes.contains_key(&request)
    }

    /// The session answered one of the lease's calls. Returns whether control changed.
    pub fn answered(
        &mut self,
        request: RequestId,
        outcome: Result<ParamsValue, ProtocolError>,
    ) -> bool {
        if let Some((id, generation)) = self.reading
            && id == request
        {
            self.reading = None;
            return self.shortcut == Some(generation) && self.read(outcome);
        }
        if self.acquiring == Some(request) {
            self.acquiring = None;
            self.expected = None;
            let quoted = self.quoting.take();
            return self.acquired(outcome, quoted);
        }
        if self.releasing.remove(&request) {
            return false;
        }
        if let Some(epoch) = self.writes.remove(&request)
            && let Err(refusal) = outcome
        {
            if refusal.code == ErrorCode::LeaseLost {
                return self.lost_ownership(Some(epoch));
            }
            // The first refusal ends this epoch. Only a lease we still hold is returned.
            if self.held_epoch() == Some(epoch) {
                self.held = None;
                self.owed.push_back(epoch);
                return self.refused(format!(
                    "Control ended. The session refused this view's input: {}",
                    refusal.message
                ));
            }
        }
        false
    }

    pub(super) fn held_epoch(&self) -> Option<InputLeaseEpoch> {
        self.held.as_ref().map(|held| held.epoch)
    }

    /// Only the lease held when this request left can be lost by its answer.
    pub(super) fn lost_ownership(&mut self, epoch: Option<InputLeaseEpoch>) -> bool {
        if epoch.is_none() || epoch != self.held_epoch() {
            return false;
        }
        self.held = None;
        self.refused(
            "Control ended: another view took it, or the program changed how it reads keys."
                .to_owned(),
        )
    }

    /// A manual take can use any acquire in flight. A conditional take needs
    /// an acquire that quoted an epoch in this same foreground.
    fn acquired(
        &mut self,
        outcome: Result<ParamsValue, ProtocolError>,
        quoted: Option<Shortcut>,
    ) -> bool {
        match outcome.map(|value| value.to_typed::<InputAcquireResult>()) {
            Ok(Ok(result)) => {
                if self.wanted && (self.shortcut.is_none() || quoted == self.shortcut) {
                    self.held = Some(Held {
                        epoch: result.lease.epoch,
                        next: result.lease.next_sequence.get(),
                        presses: Presses::default(),
                    });
                    true
                } else {
                    // Control was given back while the acquire was in flight, or the take now wanted goes
                    // only where the lease is free and this acquire quoted no epoch: the lease goes back,
                    // and that take reads the lease itself.
                    self.owed.push_back(result.lease.epoch);
                    false
                }
            }
            Ok(Err(_)) | Err(_) if self.shortcut != quoted => false,
            Ok(Err(_)) => self.refused(UNREAD_TAKE.to_owned()),
            Err(refusal) => self.refused(refused_take(&refusal)),
        }
    }

    /// The session answered the read of its lease that a take only where it is free waits for. A
    /// lease with no holder lets the acquire go, quoting the epoch read; a holder in the read ends
    /// the take with no acquire, in the holder's words. Returns whether control changed.
    fn read(&mut self, outcome: Result<ParamsValue, ProtocolError>) -> bool {
        if !(self.wanted && self.shortcut.is_some() && self.held.is_none()) {
            // The take this read was made for is gone, or no longer asks for it.
            return false;
        }
        match outcome.map(|value| value.to_typed::<EventsSnapshotResult>()) {
            Ok(Ok(snapshot)) if snapshot.lease.holder.0.is_none() => {
                self.expected = Some(snapshot.lease.epoch);
                false
            }
            Ok(Ok(_)) => self.refused(HELD_ELSEWHERE.to_owned()),
            Ok(Err(_)) => self.refused(UNREAD_TAKE.to_owned()),
            Err(refusal) => self.refused(refused_take(&refusal)),
        }
    }

    /// The take in force was refused, for `why`.
    fn refused(&mut self, why: String) -> bool {
        if !self.wanted {
            return false;
        }
        self.wanted = false;
        self.ended = Some(why);
        true
    }

    /// Where a write made under the page's take `take` goes, or why it may not be written: the view
    /// has to hold the lease for exactly that take.
    ///
    /// # Errors
    ///
    /// Returns what the command says when the view does not control the program under `take`.
    pub fn write(&mut self, take: u64) -> Result<Writing, String> {
        match self.held.as_mut() {
            Some(held) if self.wanted && take == self.asked => {
                let sequence = InputSequence::new(held.next);
                held.next += 1;
                Ok(Writing {
                    epoch: held.epoch,
                    sequence,
                })
            }
            _ => Err(NOT_CONTROLLING.to_owned()),
        }
    }

    /// Whether a write made under the page's take `take` may be written now.
    #[must_use]
    pub fn controls(&self, take: u64) -> bool {
        self.held.is_some() && self.wanted && take == self.asked
    }

    /// Refuse input under a stale take even when the writer has no capacity.
    pub(super) fn stale(&self, input: &Input) -> Option<Refused> {
        let (Input::Key { take, .. }
        | Input::Text { take, .. }
        | Input::Paste { take, .. }
        | Input::Wheel { take, .. }) = input
        else {
            return None;
        };
        (!self.controls(*take)).then(|| Refused::NotControlling(NOT_CONTROLLING.to_owned()))
    }

    /// Records the press `pressed` of the key `identity`, written under the page's take `take`,
    /// with the lease it went under, so its release finds it. A newer take the same lease serves
    /// keeps it; the end of control takes it away with the lease.
    pub fn pressed(&mut self, take: u64, identity: Identity, pressed: Pressed) {
        if self.controls(take)
            && let Some(held) = self.held.as_mut()
        {
            held.presses.record(identity, pressed);
        }
    }

    /// The press a release made under the page's take `take` ends, taken out of the record: only
    /// while the view controls the program under that take.
    pub fn released(&mut self, take: u64, identity: &Identity) -> Option<Pressed> {
        if !self.controls(take) {
            return None;
        }
        self.held.as_mut()?.presses.released(identity)
    }

    /// The view wrote `request` under `epoch`.
    pub fn written(&mut self, request: RequestId, epoch: InputLeaseEpoch) {
        self.writes.insert(request, epoch);
    }

    /// The program started reading keys in a form the view does not produce. Control ends at once:
    /// the view stops wanting it, writes nothing more, and gives back the lease it holds, once.
    /// Returns whether control changed; a lease that is not held changes nothing, and a take in
    /// flight is left to the session's answer.
    pub fn unsupported(&mut self) -> bool {
        let Some(held) = self.held.take() else {
            return false;
        };
        self.wanted = false;
        self.owed.push_back(held.epoch);
        self.ended = Some(ENDED_BY_ENCODING.to_owned());
        true
    }

    /// What the page is told of control.
    #[must_use]
    pub fn control(&self) -> TerminalControl {
        TerminalControl {
            number: self.asked,
            state: if !self.wanted {
                ControlState::Watching
            } else if self.held.is_some() {
                ControlState::Controlling
            } else {
                ControlState::Taking
            },
            ended: self.ended.clone(),
        }
    }
}

/// What the take says when the session's answer to it, or to the read of its lease, cannot be read.
const UNREAD_TAKE: &str = "This view cannot take control: the session's answer could not be read.";

/// What the take says where its read of the lease shows that another holds the input: the words that
/// the conversation's palette says for that state.
const HELD_ELSEWHERE: &str = "Another connection holds this terminal's input.";

/// Why a take was refused, in words for the person.
fn refused_take(refusal: &ProtocolError) -> String {
    if refusal.code == ErrorCode::InputIncompatible {
        "This view cannot take control: the program reads keys in a form the view does not send."
            .to_owned()
    } else {
        format!("This view cannot take control: {}", refusal.message)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use kr_protocol::input::InputLeaseState;
    use kr_protocol::limits::MAX_INPUT_FRAME_LEN;
    use kr_protocol::scalars::{Nullable, U64};

    pub(in crate::terminal) fn acquired(epoch: u64) -> Result<ParamsValue, ProtocolError> {
        Ok(ParamsValue::from_typed(&InputAcquireResult {
            lease: InputLeaseState {
                epoch: InputLeaseEpoch::new(epoch),
                holder: Nullable::null(),
                connection_id: Nullable::null(),
                next_sequence: InputSequence::new(0),
            },
            discarded_bytes: U64::ZERO,
            closed_open_paste: false,
        })
        .expect("an answer"))
    }

    pub(in crate::terminal) fn refusal(code: ErrorCode) -> Result<ParamsValue, ProtocolError> {
        Err(ProtocolError::new(code, "no"))
    }

    fn written() -> Result<ParamsValue, ProtocolError> {
        Ok(ParamsValue::empty())
    }

    /// A lease that took control as request 1 and was given epoch 5.
    fn holding() -> Lease {
        let mut lease = Lease::default();
        lease.request(1, true);
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(10));
        assert!(lease.answered(RequestId::new(10), acquired(5)));
        lease
    }

    /// Control-I, pressed under the page's take 1, as the view records it.
    fn control_i() -> (Identity, Pressed) {
        let input: Input = serde_json::from_value(serde_json::json!({
            "kind": "key", "take": 1, "key": "i", "base": "i", "keypad": null,
            "shift": false, "alt": false, "control": true, "caps_lock": false,
            "num_lock": false, "event": "press",
        }))
        .expect("a key");
        let (typed, _) = input.typed_key().expect("a key input");
        let event = typed
            .event(kr_keys::KeyEventKind::Press)
            .expect("a key event");
        (
            typed.identity(),
            Pressed {
                event,
                reported: true,
            },
        )
    }

    /// KR-REQ-08.61: the press records go with the lease they were written under, however control
    /// ends: given back, a refused write, or a program reading a form the view does not produce.
    #[test]
    fn the_press_records_go_when_control_ends() {
        /// One way control ends.
        type End = fn(&mut Lease);
        let ends: [(&str, End); 3] = [
            ("given back", |lease| {
                assert!(lease.request(2, false));
            }),
            ("a refused write", |lease| {
                let writing = lease.write(1).expect("controls");
                lease.written(RequestId::new(20), writing.epoch);
                assert!(lease.answered(RequestId::new(20), refusal(ErrorCode::InvalidArgument)));
            }),
            ("an encoding the view does not produce", |lease| {
                assert!(lease.unsupported());
            }),
        ];
        for (how, end) in ends {
            let mut lease = holding();
            let (identity, pressed) = control_i();
            lease.pressed(1, identity.clone(), pressed);
            end(&mut lease);
            assert!(lease.released(1, &identity).is_none(), "{how}");
        }
    }

    /// KR-REQ-08.61: a newer take served by the lease the view still holds keeps what was pressed
    /// under it, so a key held across the take is released to the program, once.
    #[test]
    fn a_newer_take_of_the_lease_held_keeps_its_presses() {
        let mut lease = holding();
        let (identity, pressed) = control_i();
        lease.pressed(1, identity.clone(), pressed);
        assert!(lease.request(2, true));
        assert_eq!(
            lease.owed(),
            None,
            "the lease it holds serves the newer take"
        );
        assert!(
            lease
                .released(2, &identity)
                .is_some_and(|found| found.reported)
        );
        assert!(lease.released(2, &identity).is_none(), "once");
    }

    #[test]
    fn the_page_shape_is_read_as_the_page_sends_it() {
        let read = |value: serde_json::Value| serde_json::from_value::<Input>(value);
        assert_eq!(
            read(serde_json::json!({"kind": "take", "number": 3})).expect("a take"),
            Input::Take {
                number: 3,
                shortcut: None
            }
        );
        assert_eq!(
            read(serde_json::json!({"kind": "take", "number": 3, "only_if_free": true, "expected_foreground": 0, "shortcut": 1, "expected_contact":kr_protocol::scalars::Uuid::NIL}))
                .expect("a take only where the lease is free"),
            Input::Take {
                number: 3,
                shortcut: Some(crate::launch::Shortcut::test(0))
            }
        );
        assert!(
            read(serde_json::json!({"kind": "take", "number": 3, "only_if_free": 1})).is_err(),
            "the condition is a flag"
        );
        assert!(
            read(serde_json::json!({"kind": "take", "number": 3, "view": "1"})).is_err(),
            "an unknown field"
        );
        assert!(read(serde_json::json!({"session_id": "a", "wheel": {"lines": 3}})).is_err());
        assert!(read(serde_json::json!({"session_id": "a", "bytes": "b"})).is_err());
        let wheel = |turns: i64| {
            read(serde_json::json!({
                "kind": "wheel", "take": 1, "column": 2, "line": 3, "turns": turns,
                "shift": false, "alt": false, "control": false,
            }))
        };
        assert!(wheel(0).is_err());
        assert!(wheel(1025).is_err());
        assert!(wheel(-1025).is_err());
        assert!(wheel(1024).is_ok());
        assert!(wheel(-1024).is_ok());
        // Bytes the page spells are no input at all.
        assert!(read(serde_json::json!({"kind": "keys", "take": 1, "keys": "a"})).is_err());
        let key = |key: &str, keypad: serde_json::Value, event: &str| {
            read(serde_json::json!({
                "kind": "key", "take": 1, "key": key, "base": null, "keypad": keypad,
                "shift": false, "alt": false, "control": true, "caps_lock": false,
                "num_lock": true, "event": event,
            }))
        };
        let (typed, action) = key("c", serde_json::Value::Null, "press")
            .expect("a key")
            .typed_key()
            .expect("a key input");
        assert_eq!(action, KeyAction::Press);
        assert!(typed.modifiers.control && typed.locks.num_lock);
        assert!(key("End", serde_json::json!("Numpad1"), "release").is_ok());
        assert!(
            key("c", serde_json::Value::Null, "hold").is_err(),
            "an unknown event"
        );
        assert!(
            key("1", serde_json::json!("Numpad10"), "press").is_err(),
            "an unknown code"
        );
        assert!(
            key("\u{1b}", serde_json::Value::Null, "press").is_err(),
            "a control character"
        );
        assert!(key("", serde_json::Value::Null, "press").is_err());
        let text =
            |text: String| read(serde_json::json!({"kind": "text", "take": 1, "text": text}));
        assert!(text("日本語".to_owned()).is_ok());
        assert!(text(String::new()).is_err());
        assert!(text("ls\r".to_owned()).is_err(), "a key is sent as a key");
        assert!(text("x".repeat(MAX_INPUT_FRAME_LEN + 1)).is_err());
        let paste =
            |text: String| read(serde_json::json!({"kind": "paste", "take": 1, "text": text}));
        assert!(paste("line\nline".to_owned()).is_ok());
        assert!(
            paste("x".repeat(MAX_INPUT_FRAME_LEN)).is_err(),
            "framed, it would not fit"
        );
    }

    /// KR-REQ-09.20, the part about the input stream: the view's writes go under the epoch of the
    /// lease it was given, each with the next number of one increasing sequence, and a write of an
    /// older take is not numbered at all.
    #[test]
    fn a_take_acquires_once_and_a_write_goes_under_its_epoch_in_order() {
        let mut lease = Lease::default();
        assert_eq!(lease.control().state, ControlState::Watching);
        assert!(lease.request(1, true));
        assert_eq!(lease.control().state, ControlState::Taking);
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(10));
        assert_eq!(lease.owed(), None, "one acquire in flight");
        assert!(lease.request(2, true));
        assert_eq!(lease.owed(), None, "a second take asks nothing more");
        assert!(lease.answered(RequestId::new(10), acquired(5)));
        assert_eq!(lease.control().state, ControlState::Controlling);
        assert_eq!(lease.control().number, 2);
        assert!(lease.write(1).is_err(), "a write of the first take");
        let first = lease.write(2).expect("a write of the second");
        let second = lease.write(2).expect("and the next");
        assert_eq!((first.epoch.get(), first.sequence.get()), (5, 0));
        assert_eq!((second.epoch.get(), second.sequence.get()), (5, 1));
    }

    #[test]
    fn a_request_not_above_the_newest_changes_nothing() {
        let mut lease = Lease::default();
        assert!(lease.request(2, false));
        assert!(!lease.request(1, true));
        assert_eq!(lease.owed(), None);
        assert_eq!(lease.control().number, 2);
    }

    #[test]
    fn giving_back_stops_writing_and_releases_what_is_held() {
        let mut lease = holding();
        assert!(lease.request(2, false));
        assert!(lease.write(1).is_err());
        assert_eq!(lease.owed(), Some(Owed::Release(InputLeaseEpoch::new(5))));
        lease.sent(Owed::Release(InputLeaseEpoch::new(5)), RequestId::new(11));
        assert!(!lease.answered(RequestId::new(11), refusal(ErrorCode::LeaseLost)));
        assert_eq!(lease.control().state, ControlState::Watching);
        assert_eq!(lease.control().ended, None);
    }

    #[test]
    fn a_lease_that_arrives_after_giving_back_is_released_and_restores_nothing() {
        let mut lease = Lease::default();
        lease.request(1, true);
        lease.owed();
        lease.sent(Owed::Acquire, RequestId::new(10));
        lease.request(2, false);
        assert!(!lease.answered(RequestId::new(10), acquired(5)));
        assert_eq!(lease.control().state, ControlState::Watching);
        assert_eq!(lease.owed(), Some(Owed::Release(InputLeaseEpoch::new(5))));
        assert!(lease.write(1).is_err());
    }

    #[test]
    fn a_take_after_giving_back_while_the_acquire_is_in_flight_is_served_by_it() {
        let mut lease = Lease::default();
        lease.request(1, true);
        lease.owed();
        lease.sent(Owed::Acquire, RequestId::new(10));
        lease.request(2, false);
        lease.request(3, true);
        assert_eq!(
            lease.owed(),
            None,
            "the acquire in flight serves the newest take"
        );
        assert!(lease.answered(RequestId::new(10), acquired(5)));
        assert_eq!(lease.control().state, ControlState::Controlling);
        assert!(lease.write(1).is_err());
        assert_eq!(lease.write(3).expect("the newest take").epoch.get(), 5);
    }

    #[test]
    fn a_lost_lease_ends_control_and_gives_nothing_back() {
        let mut lease = holding();
        let writing = lease.write(1).expect("a write");
        lease.written(RequestId::new(12), writing.epoch);
        assert!(lease.answered(RequestId::new(12), refusal(ErrorCode::LeaseLost)));
        let control = lease.control();
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(
            control.ended.as_deref(),
            Some("Control ended: another view took it, or the program changed how it reads keys.")
        );
        assert_eq!(lease.owed(), None);
        assert!(lease.write(1).is_err());
        assert_eq!(lease.control().ended, control.ended, "the words stay");
    }

    #[test]
    fn another_refused_write_ends_control_and_gives_the_epoch_back() {
        let mut lease = holding();
        let first = lease.write(1).expect("a write");
        lease.written(RequestId::new(12), first.epoch);
        let second = lease.write(1).expect("another");
        lease.written(RequestId::new(13), second.epoch);
        assert!(lease.answered(RequestId::new(12), refusal(ErrorCode::ResourceUnavailable)));
        assert_eq!(lease.owed(), Some(Owed::Release(InputLeaseEpoch::new(5))));
        assert!(
            !lease.answered(RequestId::new(13), refusal(ErrorCode::InvalidArgument)),
            "the epoch has already ended"
        );
        assert_eq!(lease.owed(), None);
    }

    #[test]
    fn an_answer_for_an_epoch_no_longer_held_changes_nothing() {
        let mut lease = holding();
        let old = lease.write(1).expect("a write");
        lease.written(RequestId::new(12), old.epoch);
        lease.request(2, false);
        lease.request(3, true);
        assert_eq!(lease.owed(), Some(Owed::Release(InputLeaseEpoch::new(5))));
        lease.sent(Owed::Release(InputLeaseEpoch::new(5)), RequestId::new(13));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(14));
        assert!(lease.answered(RequestId::new(14), acquired(7)));
        assert!(!lease.answered(RequestId::new(12), refusal(ErrorCode::LeaseLost)));
        assert_eq!(lease.control().state, ControlState::Controlling);
        assert!(!lease.answered(RequestId::new(13), written()));
        assert_eq!(lease.write(3).expect("the new take").epoch.get(), 7);
    }

    #[test]
    fn a_refused_take_says_why() {
        let mut lease = Lease::default();
        lease.request(1, true);
        lease.owed();
        lease.sent(Owed::Acquire, RequestId::new(10));
        assert!(lease.answered(RequestId::new(10), refusal(ErrorCode::InputIncompatible)));
        let control = lease.control();
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(
            control.ended.as_deref(),
            Some(
                "This view cannot take control: the program reads keys in a form the view \
                 does not send."
            )
        );
        assert_eq!(
            lease.owed(),
            None,
            "a refused take is not asked again by itself"
        );
        assert!(lease.request(2, true));
        assert_eq!(lease.control().ended, None);
        assert_eq!(lease.owed(), Some(Owed::Acquire));
    }

    /// The session's snapshot as a take only where the lease is free reads it: the lease at `epoch`,
    /// held by another attachment when `held`.
    pub(in crate::terminal) fn snapshot(
        epoch: u64,
        held: bool,
    ) -> Result<ParamsValue, ProtocolError> {
        use kr_protocol::attachment::GeometryState;
        use kr_protocol::ids::{
            AttachmentId, EnvironmentId, GeometryEpoch, SessionEpoch, SessionId,
        };
        use kr_protocol::projection::{AgentInstanceList, AgentResourceSnapshot};
        use kr_protocol::scalars::TimestampMs;
        use kr_protocol::session::{
            Dimensions, DisplayNumber, SessionState, SessionSummary, ShellMode,
        };

        Ok(ParamsValue::from_typed(&EventsSnapshotResult {
            cursor: U64::new(40),
            session: SessionSummary {
                session_id: SessionId::new(kr_ipc::new_uuid()),
                session_epoch: SessionEpoch::V1,
                environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
                display_number: DisplayNumber::new(1),
                state: SessionState::Live,
                shell_mode: ShellMode::Managed,
                shell_path: "/bin/zsh".to_owned(),
                cwd: "/tmp".to_owned(),
                worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                desktop: kr_protocol::identity::DesktopBinding::none(),
                created_at_ms: TimestampMs::new(1),
                dimensions: Dimensions::new(80, 24),
                attachment_count: U64::ZERO,
                application_state: Nullable::null(),
                root_process: Nullable::null(),
                closure: Nullable::null(),
                environment_sources: None,
                root: None,
                application: None,
            },
            geometry: GeometryState {
                owner: Nullable::null(),
                epoch: GeometryEpoch::new(1),
                dimensions: Dimensions::new(80, 24),
            },
            lease: InputLeaseState {
                epoch: InputLeaseEpoch::new(epoch),
                holder: if held {
                    Nullable::some(AttachmentId::new(kr_ipc::new_uuid()))
                } else {
                    Nullable::null()
                },
                connection_id: Nullable::null(),
                next_sequence: InputSequence::new(0),
            },
            attachments: Vec::new(),
            oldest_retained_cursor: U64::ZERO,
            taken_at_ms: TimestampMs::new(2),
            agent_resources: AgentResourceSnapshot {
                snapshot_id: U64::new(1),
                stream_generation: U64::new(1),
                cursor: U64::new(9),
                resources: Vec::new(),
                continue_after: Nullable::null(),
            },
            agent_instances: AgentInstanceList {
                sequence: U64::new(1),
                instances: Vec::new(),
            },
        })
        .expect("an answer"))
    }

    /// A take with no condition owes the one acquire as before: it reads nothing and quotes nothing.
    #[test]
    fn a_take_with_no_condition_owes_an_acquire_that_quotes_no_epoch() {
        let mut lease = Lease::default();
        assert!(lease.request(1, true));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        assert_eq!(lease.expected_epoch(), None);
    }

    /// A take only where the lease is free reads the lease first, and its acquire quotes the epoch
    /// that read showed.
    #[test]
    fn a_take_only_where_the_lease_is_free_quotes_the_epoch_it_read() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        assert_eq!(lease.control().state, ControlState::Taking);
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert_eq!(lease.owed(), None, "one read in flight at a time");
        assert!(lease.owns(RequestId::new(10)));
        assert!(
            !lease.answered(RequestId::new(10), snapshot(7, false)),
            "a free lease changes nothing yet"
        );
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        assert_eq!(lease.expected_epoch(), Some(InputLeaseEpoch::new(7)));
        lease.sent(Owed::Acquire, RequestId::new(11));
        assert!(lease.answered(RequestId::new(11), acquired(8)));
        assert_eq!(lease.control().state, ControlState::Controlling);
        assert_eq!(lease.expected_epoch(), None, "quoted once");
        assert_eq!(lease.owed(), None);
    }

    /// A holder in the read ends the take with no acquire, in the holder's words and not in those of a
    /// lease that moved on.
    #[test]
    fn a_take_only_where_the_lease_is_free_sends_no_acquire_where_the_read_shows_a_holder() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(lease.answered(RequestId::new(10), snapshot(7, true)));
        let control = lease.control();
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(
            control.ended.as_deref(),
            Some("Another connection holds this terminal's input.")
        );
        assert_eq!(lease.owed(), None, "no acquire, and no second read");
        assert_eq!(lease.expected_epoch(), None);
        assert!(lease.request(2, true), "the person's own take still goes");
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        assert_eq!(lease.expected_epoch(), None, "an immediate takeover");
    }

    /// The session refuses the acquire that quotes an epoch that has moved on: the take is refused,
    /// in the session's words, and is not asked again by itself.
    #[test]
    fn the_session_refusing_the_epoch_ends_the_take_as_a_refused_take() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        lease.owed();
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(!lease.answered(RequestId::new(10), snapshot(7, false)));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(11));
        assert!(lease.answered(
            RequestId::new(11),
            Err(ProtocolError::new(
                ErrorCode::LeaseLost,
                "the input lease has moved on"
            ))
        ));
        let control = lease.control();
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(
            control.ended.as_deref(),
            Some("This view cannot take control: the input lease has moved on")
        );
        assert_eq!(lease.owed(), None);
        assert_eq!(lease.expected_epoch(), None);
    }

    /// A take with no condition, replaced by one only where the lease is free while its plain acquire
    /// is in flight, is not served by that acquire: the lease goes back and the take reads the lease
    /// itself. The replacement inherits nothing of the acquire.
    #[test]
    fn a_plain_acquire_in_flight_does_not_serve_a_take_only_where_the_lease_is_free() {
        let mut lease = Lease::default();
        assert!(lease.request(1, true));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(10));
        assert!(lease.request_if_free(2, crate::launch::Shortcut::test(0)));
        assert_eq!(lease.owed(), None, "no read while an acquire is in flight");
        assert!(
            !lease.answered(RequestId::new(10), acquired(5)),
            "the lease it granted is not kept"
        );
        assert_eq!(lease.control().state, ControlState::Taking);
        assert!(lease.write(2).is_err());
        assert_eq!(lease.owed(), Some(Owed::Release(InputLeaseEpoch::new(5))));
        lease.sent(Owed::Release(InputLeaseEpoch::new(5)), RequestId::new(11));
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
        lease.sent(Owed::ReadLease, RequestId::new(12));
        assert!(!lease.answered(RequestId::new(12), snapshot(6, false)));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        assert_eq!(lease.expected_epoch(), Some(InputLeaseEpoch::new(6)));
        lease.sent(Owed::Acquire, RequestId::new(13));
        assert!(lease.answered(RequestId::new(13), acquired(7)));
        assert_eq!(lease.control().state, ControlState::Controlling);
        assert_eq!(lease.write(2).expect("the newest take").epoch.get(), 7);
    }

    /// A release, then a take only where the lease is free, while the plain acquire of the first take
    /// is in flight: the same. Nothing of that acquire is inherited.
    #[test]
    fn a_release_then_a_take_only_where_the_lease_is_free_does_not_keep_the_plain_acquires_lease() {
        let mut lease = Lease::default();
        assert!(lease.request(1, true));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(10));
        assert!(lease.request(2, false));
        assert!(lease.request_if_free(3, crate::launch::Shortcut::test(0)));
        assert_eq!(lease.owed(), None, "no read while an acquire is in flight");
        assert!(!lease.answered(RequestId::new(10), acquired(5)));
        assert_eq!(lease.control().state, ControlState::Taking);
        assert!(lease.write(3).is_err());
        assert_eq!(lease.owed(), Some(Owed::Release(InputLeaseEpoch::new(5))));
        lease.sent(Owed::Release(InputLeaseEpoch::new(5)), RequestId::new(11));
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
    }

    /// A take only where the lease is free, replaced by a plain one while its acquire is in flight
    /// that quoted the epoch it read: the plain take is served by that acquire, which any take may use.
    #[test]
    fn a_plain_take_replacing_a_take_only_where_the_lease_is_free_is_served_by_its_acquire() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(!lease.answered(RequestId::new(10), snapshot(7, false)));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(11));
        assert!(lease.request(2, true));
        assert_eq!(lease.owed(), None, "the acquire in flight serves it");
        assert!(lease.answered(RequestId::new(11), acquired(8)));
        assert_eq!(lease.control().state, ControlState::Controlling);
        assert_eq!(lease.write(2).expect("the newest take").epoch.get(), 8);
    }

    /// A take only where the lease is free, replaced by another while its read and then its acquire
    /// are in flight: the replacement is served by the read, and by the acquire that quoted its epoch.
    #[test]
    fn a_take_only_where_the_lease_is_free_replacing_another_is_served_by_its_read_and_its_acquire()
    {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(lease.request_if_free(2, crate::launch::Shortcut::test(0)));
        assert_eq!(lease.owed(), None, "the read in flight serves it");
        assert!(!lease.answered(RequestId::new(10), snapshot(7, false)));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        assert_eq!(lease.expected_epoch(), Some(InputLeaseEpoch::new(7)));
        lease.sent(Owed::Acquire, RequestId::new(11));
        assert!(lease.request_if_free(3, crate::launch::Shortcut::test(0)));
        assert_eq!(
            lease.owed(),
            None,
            "the acquire that quoted its epoch serves it"
        );
        assert!(lease.answered(RequestId::new(11), acquired(8)));
        assert_eq!(lease.control().state, ControlState::Controlling);
        assert_eq!(lease.write(3).expect("the newest take").epoch.get(), 8);
    }

    /// A read the session refuses, or answers in a form this view cannot read, ends the take with no
    /// acquire.
    #[test]
    fn a_read_the_session_refuses_or_garbles_ends_the_take_with_no_acquire() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        lease.owed();
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(lease.answered(RequestId::new(10), refusal(ErrorCode::PermissionDenied)));
        assert_eq!(
            lease.control().ended.as_deref(),
            Some("This view cannot take control: no")
        );
        assert_eq!(lease.owed(), None);
        assert!(lease.request_if_free(2, crate::launch::Shortcut::test(0)));
        lease.owed();
        lease.sent(Owed::ReadLease, RequestId::new(11));
        assert!(lease.answered(RequestId::new(11), written()));
        assert_eq!(
            lease.control().ended.as_deref(),
            Some("This view cannot take control: the session's answer could not be read.")
        );
        assert_eq!(lease.owed(), None);
    }

    /// A read that answers after the take it was made for was given back, or was followed by the
    /// person's own immediate take, changes nothing and quotes nothing.
    #[test]
    fn a_read_that_answers_after_its_take_is_gone_changes_nothing() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        lease.owed();
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(lease.request(2, false));
        assert!(!lease.answered(RequestId::new(10), snapshot(7, true)));
        assert_eq!(lease.control().ended, None);
        assert!(lease.request(3, true));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        assert_eq!(lease.expected_epoch(), None, "an immediate takeover");

        // The same where the person's own immediate take came first: the read that shows a holder answers
        // after it, and the take still goes.
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(0)));
        lease.owed();
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(lease.request(2, true));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        lease.sent(Owed::Acquire, RequestId::new(11));
        assert!(!lease.answered(RequestId::new(10), snapshot(7, true)));
        assert_eq!(lease.control().ended, None);
        assert_eq!(lease.control().state, ControlState::Taking);
        assert!(lease.answered(RequestId::new(11), acquired(8)));
        assert_eq!(lease.control().state, ControlState::Controlling);
    }
    #[test]
    fn a_shortcut_held_at_dispatch_is_cancelled_on_pause() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(7)));
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(!lease.answered(RequestId::new(10), snapshot(5, false)));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
        assert!(lease.cancel_paused(8));
        assert_eq!(lease.expected_epoch(), None);
        assert_eq!(lease.owed(), None);
        assert_eq!(lease.control().state, ControlState::Watching);
        assert!(lease.request(2, true));
        assert!(!lease.cancel_paused(9));
        assert_eq!(lease.owed(), Some(Owed::Acquire));
    }

    #[test]
    fn a_new_shortcut_does_not_reuse_a_read_or_acquire_from_before_a_pause() {
        let mut lease = Lease::default();
        assert!(lease.request_if_free(1, crate::launch::Shortcut::test(7)));
        lease.sent(Owed::ReadLease, RequestId::new(10));
        assert!(lease.request_if_free(2, crate::launch::Shortcut::test(8)));
        assert!(!lease.answered(RequestId::new(10), snapshot(5, false)));
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
        lease.sent(Owed::ReadLease, RequestId::new(11));
        assert!(!lease.answered(RequestId::new(11), snapshot(6, false)));
        assert_eq!(lease.expected_epoch(), Some(InputLeaseEpoch::new(6)));
        lease.sent(Owed::Acquire, RequestId::new(12));
        assert!(lease.request_if_free(3, crate::launch::Shortcut::test(9)));
        assert!(!lease.answered(RequestId::new(12), acquired(7)));
        assert_eq!(lease.owed(), Some(Owed::Release(InputLeaseEpoch::new(7))));
        assert_eq!(lease.owed(), Some(Owed::ReadLease));
    }

    #[test]
    fn a_conditional_take_requires_the_generation_and_accepts_zero() {
        for invalid in [
            serde_json::json!({"kind":"take","number":1,"only_if_free":true}),
            serde_json::json!({"kind":"take","number":1,"expected_foreground":0}),
            serde_json::json!({"kind":"take","number":1,"only_if_free":false,"expected_foreground":1}),
            serde_json::json!({"kind":"take","number":1,"only_if_free":true,"expected_foreground":null}),
            serde_json::json!({"kind":"take","number":1,"only_if_free":true,"expected_foreground":-1}),
            serde_json::json!({"kind":"take","number":1,"only_if_free":true,"expected_foreground":4_294_967_296_u64}),
        ] {
            assert!(serde_json::from_value::<Input>(invalid).is_err());
        }
        for generation in [0, u32::MAX] {
            let input = serde_json::json!({"kind":"take","number":1,"only_if_free":true,"expected_foreground":generation,"shortcut":1,"expected_contact":kr_protocol::scalars::Uuid::NIL});
            assert_eq!(
                serde_json::from_value::<Input>(input).unwrap(),
                Input::Take {
                    number: 1,
                    shortcut: Some(crate::launch::Shortcut::test(generation))
                }
            );
        }
    }
}
