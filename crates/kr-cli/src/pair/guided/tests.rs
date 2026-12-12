//! The guided pairing's cases against a recording stand-in for the host and the person: no process,
//! no socket, and no file but the case's own temporary folder.

use std::collections::VecDeque;

use kr_crypto::keys::DeviceKeys;
use kr_protocol::error::ProtocolError;
use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::AttemptId;
use kr_protocol::invitation::{InviteGrantKind, InviteModeKind, PairCandidateView, PairOwnerView};
use kr_protocol::pairing::{DeviceName, DevicePlatform, ProposedGrant};
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, Uuid};

use super::*;

/// One thing the pairing did at the host or at the person.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    Issue(InvitationId),
    Note(InvitationId),
    ShowInvitation(InvitationId),
    Status(InvitationId),
    Show,
    Confirm(InvitationId),
    Withdraw(InvitationId, bool),
    Forget(InvitationId),
    Reconnect,
    Ask,
    Tell(String),
}

/// What the person's typing comes to at the host.
enum Typed {
    /// The right value: the host pairs the device.
    Right,
    /// A value that is not the one the host sees.
    Wrong,
    /// The host refuses the confirmation.
    Refused,
    /// The host pairs the device and its answer is lost.
    Lost,
}

/// The host and the person, played by one stand-in that keeps what reached it. An invitation's
/// five minutes are not waited for: the clock moves by one poll at each pause.
struct Recorded {
    calls: Vec<Call>,
    /// What the host says of each invitation, in the order it is read. Open when it runs out. An
    /// `Err` is a read that fails.
    script: VecDeque<std::result::Result<Standing, ()>>,
    /// What each typing comes to. The right value when it runs out.
    typed: VecDeque<Typed>,
    /// The invitations the host holds open.
    live: Vec<InvitationId>,
    /// The invitation an earlier run noted: the host holds it open, or says that it paired.
    left_open: Option<InvitationId>,
    /// Whether the host paired a device with the noted invitation: it holds it no more.
    left_paired: bool,
    /// Whether the host commits the noted invitation while the person is asked about it.
    commit_while_asked: bool,
    /// Whether a withdrawal fails: the host is not reached, and nothing changes there.
    withdraw_fails: bool,
    /// Whether the note of an invitation cannot be written.
    note_fails: bool,
    /// Whether the device that waits cannot be shown to the person.
    show_fails: bool,
    /// The invitation the run has noted for a later run.
    noted: Option<InvitationId>,
    /// The invitations issued, in order.
    issued: Vec<InvitationId>,
    /// Whether an invitation was open when another was issued.
    issued_while_one_was_live: bool,
    /// The invitation a device waits at now.
    waiting: Option<InvitationId>,
    /// A confirmation that reached the host while no device waited at its invitation.
    confirmed_with_no_device: bool,
    /// What the person answers each time asked for a new invitation.
    renewals: VecDeque<bool>,
    now: u64,
    pauses: usize,
}

fn recorded(script: Vec<Standing>, renewals: Vec<bool>) -> Recorded {
    Recorded {
        calls: Vec::new(),
        script: script.into_iter().map(Ok).collect(),
        typed: VecDeque::new(),
        live: Vec::new(),
        left_open: None,
        left_paired: false,
        commit_while_asked: false,
        withdraw_fails: false,
        note_fails: false,
        show_fails: false,
        noted: None,
        issued: Vec::new(),
        issued_while_one_was_live: false,
        waiting: None,
        confirmed_with_no_device: false,
        renewals: renewals.into(),
        now: 0,
        pauses: 0,
    }
}

impl Recorded {
    fn confirms(&self) -> Vec<InvitationId> {
        self.calls
            .iter()
            .filter_map(|call| match call {
                Call::Confirm(invitation) => Some(*invitation),
                _ => None,
            })
            .collect()
    }

    fn issuing(&self) -> usize {
        self.calls
            .iter()
            .filter(|call| matches!(call, Call::Issue(_)))
            .count()
    }

    /// How many times the device was denied.
    fn denials(&self) -> usize {
        self.calls
            .iter()
            .filter(|call| matches!(call, Call::Withdraw(_, true)))
            .count()
    }

    /// What was said to the person, in one text.
    fn said(&self) -> String {
        self.calls
            .iter()
            .filter_map(|call| match call {
                Call::Tell(words) => Some(words.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The exit code of a pairing's end, and none when it paired.
fn exit_of(ended: &Result<()>) -> Option<u8> {
    ended.as_ref().err().map(CliError::exit_code)
}

impl Steps for Recorded {
    async fn issue_invitation(&mut self) -> Result<(InvitationId, u64)> {
        let invitation = InvitationId::new(kr_ipc::new_uuid());
        self.issued_while_one_was_live |= !self.live.is_empty();
        self.live.push(invitation);
        self.issued.push(invitation);
        self.calls.push(Call::Issue(invitation));
        Ok((invitation, self.now + 300_000))
    }

    fn show_invitation(&mut self, invitation_id: InvitationId) -> Result<()> {
        self.calls.push(Call::ShowInvitation(invitation_id));
        Ok(())
    }

    async fn status(&mut self, invitation_id: InvitationId) -> Result<Standing> {
        self.calls.push(Call::Status(invitation_id));
        let Ok(standing) = self.script.pop_front().unwrap_or(Ok(Standing::Open)) else {
            return Err(CliError::Other(shown!("the host did not answer")));
        };
        match &standing {
            Standing::Waiting(_) => self.waiting = Some(invitation_id),
            Standing::Ended(_) | Standing::Paired => {
                self.live.retain(|held| *held != invitation_id);
            }
            Standing::Open => {}
        }
        Ok(standing)
    }

    fn show_device(&mut self, _lines: &[Line]) -> Result<()> {
        self.calls.push(Call::Show);
        if self.show_fails {
            // What the real terminal gives for every write and read that fails.
            return Err(CliError::Terminal(shown!(
                "the terminal could not be written"
            )));
        }
        Ok(())
    }

    async fn confirm(&mut self, invitation_id: InvitationId) -> Result<Confirmed> {
        self.calls.push(Call::Confirm(invitation_id));
        if self.waiting != Some(invitation_id) {
            self.confirmed_with_no_device = true;
            return Err(CliError::Other(shown!("no device waits")));
        }
        match self.typed.pop_front().unwrap_or(Typed::Right) {
            Typed::Right => {
                self.live.retain(|held| *held != invitation_id);
                Ok(Confirmed::Paired)
            }
            Typed::Wrong => Ok(Confirmed::WrongValue),
            Typed::Refused => Err(CliError::Refused(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "the invitation ended",
            ))),
            Typed::Lost => {
                self.live.retain(|held| *held != invitation_id);
                Err(CliError::Unfinished {
                    code: ErrorCode::OutcomeUnknown,
                    message: Shown::said("the answer was lost"),
                })
            }
        }
    }

    async fn withdraw(&mut self, invitation_id: InvitationId, deny: bool) -> Result<Standing> {
        self.calls.push(Call::Withdraw(invitation_id, deny));
        if self.withdraw_fails {
            return Err(CliError::Other(shown!(
                "the host did not answer the withdrawal"
            )));
        }
        self.live.retain(|held| *held != invitation_id);
        Ok(Standing::Ended(if deny {
            PairingConsumedReason::Denied
        } else {
            PairingConsumedReason::Cancelled
        }))
    }

    async fn earlier(&mut self) -> Result<Earlier> {
        let Some(left) = self.left_open else {
            return Ok(Earlier::Nothing);
        };
        let expires_at_ms = TimestampMs::new(1_764_000_300_000);
        let status = if self.live.contains(&left) {
            PairStatus::Open {
                remaining_confirmations: 3,
                expires_at_ms,
            }
        } else if self.left_paired {
            committed()
        } else {
            PairStatus::Consumed {
                reason: PairingConsumedReason::Expired,
            }
        };
        earlier_of(
            left,
            Ok(answer(
                status,
                Some(candidate_named("f3c146fd", "Kitchen Pixel")),
            )),
        )
    }

    fn note(&mut self, invitation_id: InvitationId) -> Result<()> {
        self.calls.push(Call::Note(invitation_id));
        if self.note_fails {
            return Err(CliError::Other(shown!("the note could not be written")));
        }
        self.noted = Some(invitation_id);
        Ok(())
    }

    fn clear_note(&mut self, invitation_id: InvitationId) {
        self.calls.push(Call::Forget(invitation_id));
        if self.noted == Some(invitation_id) {
            self.noted = None;
        }
    }

    fn renew(&mut self, _because: &'static str) -> Result<bool> {
        self.calls.push(Call::Ask);
        if let (true, Some(left)) = (self.commit_while_asked, self.left_open) {
            self.live.retain(|held| *held != left);
            self.left_paired = true;
        }
        Ok(self.renewals.pop_front().unwrap_or(false))
    }

    fn reconnect(&mut self) {
        self.calls.push(Call::Reconnect);
    }

    fn tell(&mut self, line: &Line) -> Result<()> {
        self.calls.push(Call::Tell(line.text().to_owned()));
        Ok(())
    }

    async fn pause(&mut self) {
        self.pauses += 1;
        assert!(self.pauses < 1_000, "the pairing waits without end");
        self.now += 1_000;
    }

    fn now_ms(&self) -> u64 {
        self.now
    }
}

/// A device that waits is confirmed once, for the invitation it answered, after it was shown.
#[tokio::test]
async fn a_device_that_waits_is_confirmed_once_for_its_invitation() {
    let mut host = recorded(
        vec![
            Standing::Open,
            Standing::Open,
            Standing::Waiting(Vec::new()),
        ],
        vec![],
    );
    let ended = drive(&mut host).await;
    // What was confirmed is judged before how the pairing ended: a confirmation that reaches the
    // host while only the first answer is in, and no device waits, is the fault itself.
    assert!(
        !host.confirmed_with_no_device,
        "a confirmation reached the host while no device waited: {:?}",
        host.calls
    );
    assert_eq!(host.confirms(), host.issued, "{:?}", host.calls);
    let shown = host.calls.iter().position(|call| *call == Call::Show);
    let confirmed = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::Confirm(_)));
    assert!(
        shown.is_some() && shown < confirmed,
        "the device was shown before it was confirmed: {:?}",
        host.calls
    );
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
}

/// An invitation that expired is never confirmed, and when the person does not ask for a new one
/// the pairing ends with the code of a pairing that was not renewed.
#[tokio::test]
async fn an_expired_invitation_is_not_confirmed() {
    let mut host = recorded(
        vec![
            Standing::Open,
            Standing::Ended(PairingConsumedReason::Expired),
        ],
        vec![false],
    );
    let ended = drive(&mut host).await;
    assert!(host.confirms().is_empty(), "{:?}", host.calls);
    assert!(!host.confirmed_with_no_device, "{:?}", host.calls);
    assert_eq!(exit_of(&ended), Some(11), "{:?}", host.calls);
    assert_eq!(host.issuing(), 1, "{:?}", host.calls);
}

/// A new invitation is confirmed by its own identifier, never by the one that expired.
#[tokio::test]
async fn a_renewed_invitation_is_confirmed_by_its_own_identifier() {
    let mut host = recorded(
        vec![
            Standing::Ended(PairingConsumedReason::Expired),
            Standing::Open,
            Standing::Waiting(Vec::new()),
        ],
        vec![true],
    );
    let ended = drive(&mut host).await;
    let second: Vec<InvitationId> = host.issued.iter().skip(1).copied().collect();
    assert_eq!(host.confirms(), second, "{:?}", host.calls);
    assert!(!host.confirmed_with_no_device, "{:?}", host.calls);
    assert_eq!(host.issued.len(), 2, "{:?}", host.calls);
    let asked = host.calls.iter().position(|call| *call == Call::Ask);
    let reissued = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::Issue(_)) && *call != Call::Issue(host.issued[0]));
    assert!(
        asked.is_some() && asked < reissued,
        "the person was asked before the new invitation: {:?}",
        host.calls
    );
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
}

/// A new invitation is issued only after the old one has ended: one the host still holds open
/// past its expiry is withdrawn first.
#[tokio::test]
async fn a_new_invitation_waits_for_the_old_one_to_end() {
    // The host never says that the first invitation ended: it stays open past its expiry.
    let mut host = recorded(vec![], vec![true, false]);
    let ended = drive(&mut host).await;
    assert!(
        !host.issued_while_one_was_live,
        "an invitation was open when the next was issued: {:?}",
        host.calls
    );
    assert_eq!(host.issued.len(), 2, "{:?}", host.calls);
    let withdrawn = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::Withdraw(_, false)));
    let reissued = host
        .calls
        .iter()
        .rposition(|call| matches!(call, Call::Issue(_)));
    assert!(
        withdrawn.is_some() && withdrawn < reissued,
        "{:?}",
        host.calls
    );
    assert!(host.confirms().is_empty(), "{:?}", host.calls);
    assert_eq!(exit_of(&ended), Some(11), "{:?}", host.calls);
}

/// An invitation that was withdrawn and a device that was denied each end the pairing with the
/// cancelled code, with nothing confirmed and no new invitation offered.
#[tokio::test]
async fn a_withdrawn_pairing_ends_cancelled() {
    for reason in [
        PairingConsumedReason::Cancelled,
        PairingConsumedReason::Denied,
    ] {
        let mut host = recorded(vec![Standing::Ended(reason)], vec![true]);
        let ended = drive(&mut host).await;
        assert_eq!(exit_of(&ended), Some(10), "{:?}", host.calls);
        assert!(host.confirms().is_empty(), "{:?}", host.calls);
        assert!(!host.calls.contains(&Call::Ask), "{:?}", host.calls);
        assert_eq!(host.issuing(), 1, "{:?}", host.calls);
    }
}

/// A run after one that was ended from the keyboard finds the invitation that one left open, asks,
/// and ends it before it issues its own: there are never two open, and the earlier one is never
/// confirmed.
#[tokio::test]
async fn an_invitation_an_earlier_run_left_open_is_ended_before_a_new_one_is_issued() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let mut host = recorded(vec![Standing::Waiting(Vec::new())], vec![true]);
    host.left_open = Some(left);
    host.live.push(left);
    let ended = drive(&mut host).await;
    assert!(!host.issued_while_one_was_live, "{:?}", host.calls);
    assert!(!host.confirms().contains(&left), "{:?}", host.calls);
    let asked = host.calls.iter().position(|call| *call == Call::Ask);
    let withdrawn = host
        .calls
        .iter()
        .position(|call| *call == Call::Withdraw(left, false));
    let issued = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::Issue(_)));
    assert!(
        asked.is_some() && withdrawn.is_some() && asked < withdrawn && withdrawn < issued,
        "{:?}",
        host.calls
    );
    assert_eq!(host.issued.len(), 1, "{:?}", host.calls);
    assert_eq!(host.confirms(), host.issued, "{:?}", host.calls);
    assert_eq!(host.noted, None, "the ended invitation is not noted");
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
}

/// When the person does not want the earlier invitation ended, nothing is issued or confirmed, the
/// earlier one stays as it was, and the run ends with the code of a pairing not renewed.
#[tokio::test]
async fn an_invitation_an_earlier_run_left_open_stays_when_the_person_declines() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let mut host = recorded(vec![Standing::Waiting(Vec::new())], vec![false]);
    host.left_open = Some(left);
    host.live.push(left);
    let ended = drive(&mut host).await;
    assert_eq!(host.live, vec![left], "{:?}", host.calls);
    assert_eq!(host.issuing(), 0, "{:?}", host.calls);
    assert!(host.confirms().is_empty(), "{:?}", host.calls);
    assert_eq!(exit_of(&ended), Some(11), "{:?}", host.calls);
}

/// A device that is denied while it waits, from another terminal, ends the pairing with the
/// cancelled code: the confirmation is refused, the host is read once, and the pairing is neither
/// reported as a failure of the host nor offered again.
#[tokio::test]
async fn a_device_denied_while_it_waits_ends_cancelled() {
    let mut host = recorded(
        vec![
            Standing::Waiting(Vec::new()),
            Standing::Ended(PairingConsumedReason::Denied),
        ],
        vec![true],
    );
    host.typed.push_back(Typed::Refused);
    let ended = drive(&mut host).await;
    assert_eq!(exit_of(&ended), Some(10), "{:?}", host.calls);
    let reads_after = host
        .calls
        .iter()
        .skip_while(|call| !matches!(call, Call::Confirm(_)))
        .filter(|call| matches!(call, Call::Status(_)))
        .count();
    assert_eq!(reads_after, 1, "{:?}", host.calls);
    assert!(!host.calls.contains(&Call::Ask), "{:?}", host.calls);
    assert_eq!(host.issuing(), 1, "{:?}", host.calls);
}

/// A confirmation whose answer is lost, on a host that paired the device, ends the pairing with 0
/// and says in one line that the device is paired.
#[tokio::test]
async fn a_lost_confirmation_on_a_host_that_paired_ends_paired() {
    let mut host = recorded(
        vec![Standing::Waiting(Vec::new()), Standing::Paired],
        vec![true],
    );
    host.typed.push_back(Typed::Lost);
    let ended = drive(&mut host).await;
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
    assert!(
        host.said().contains("paired the device"),
        "{:?}",
        host.calls
    );
    let reads_after = host
        .calls
        .iter()
        .skip_while(|call| !matches!(call, Call::Confirm(_)))
        .filter(|call| matches!(call, Call::Status(_)))
        .count();
    assert_eq!(reads_after, 1, "{:?}", host.calls);
    assert!(!host.calls.contains(&Call::Ask), "{:?}", host.calls);
    assert_eq!(host.noted, None, "{:?}", host.calls);
}

/// A value typed wrong four times is asked for again three times, and then the device is denied,
/// said so, and the pairing ends with the cancelled code.
#[tokio::test]
async fn a_value_typed_wrong_four_times_denies_the_device() {
    let mut host = recorded(vec![Standing::Waiting(Vec::new())], vec![true]);
    host.typed
        .extend([Typed::Wrong, Typed::Wrong, Typed::Wrong, Typed::Wrong]);
    let ended = drive(&mut host).await;
    assert_eq!(host.denials(), 1, "{:?}", host.calls);
    assert_eq!(host.confirms().len(), 4, "{:?}", host.calls);
    assert_eq!(exit_of(&ended), Some(10), "{:?}", host.calls);
    assert!(host.said().contains("is denied"), "{:?}", host.calls);
    assert!(!host.calls.contains(&Call::Ask), "{:?}", host.calls);
    // The words before the denial say what the run does; the denial is said after the host's answer.
    let doing = host.calls.iter().position(
        |call| matches!(call, Call::Tell(words) if words.contains("ending the invitation")),
    );
    let denying = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::Withdraw(_, true)));
    let said = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::Tell(words) if words.contains("is denied")));
    assert!(
        doing.is_some() && doing < denying && denying < said,
        "the denial is said after the host answered: {:?}",
        host.calls
    );
}

/// A value typed wrong once is refused: it is asked for again, the device is not denied, and the
/// right value at the second typing pairs it.
#[tokio::test]
async fn a_value_typed_wrong_once_is_refused_and_asked_for_again_without_a_denial() {
    let mut host = recorded(
        vec![Standing::Waiting(Vec::new()), Standing::Waiting(Vec::new())],
        vec![true],
    );
    host.typed.extend([Typed::Wrong, Typed::Right]);
    let ended = drive(&mut host).await;
    assert_eq!(host.denials(), 0, "{:?}", host.calls);
    assert_eq!(host.confirms().len(), 2, "{:?}", host.calls);
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
}

/// A value that the host did not take while the device still waits (the two minutes of a value ran
/// out while it was typed) is asked for again, with words that name the cause, inside the same
/// limit of typings. The device is not withdrawn, and the host is read on a new connection.
#[tokio::test]
async fn a_value_typed_late_is_asked_for_again_and_the_device_is_not_withdrawn() {
    let mut host = recorded(
        vec![Standing::Waiting(Vec::new()), Standing::Waiting(Vec::new())],
        vec![true],
    );
    host.typed.extend([Typed::Refused, Typed::Right]);
    let ended = drive(&mut host).await;
    assert!(
        !host
            .calls
            .iter()
            .any(|call| matches!(call, Call::Withdraw(..))),
        "a device that still waits was withdrawn: {:?}",
        host.calls
    );
    assert_eq!(host.confirms().len(), 2, "{:?}", host.calls);
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
    assert!(host.said().contains("two minutes"), "{:?}", host.calls);
    let reads_on_a_new_connection = host
        .calls
        .iter()
        .skip_while(|call| !matches!(call, Call::Confirm(_)))
        .take_while(|call| !matches!(call, Call::Status(_)))
        .filter(|call| **call == Call::Reconnect)
        .count();
    assert_eq!(
        reads_on_a_new_connection, 1,
        "the status read after a failed confirmation opens a new connection: {:?}",
        host.calls
    );
}

/// A value that the host cannot take at each of four typings, while the device waits, ends as four
/// wrong values do: the device is denied, and the pairing ends cancelled.
#[tokio::test]
async fn a_value_the_host_never_takes_denies_the_device_after_four_typings() {
    let mut host = recorded(
        (0..5).map(|_| Standing::Waiting(Vec::new())).collect(),
        vec![true],
    );
    host.typed.extend([
        Typed::Refused,
        Typed::Refused,
        Typed::Refused,
        Typed::Refused,
    ]);
    let ended = drive(&mut host).await;
    assert_eq!(host.confirms().len(), 4, "{:?}", host.calls);
    assert_eq!(host.denials(), 1, "{:?}", host.calls);
    assert_eq!(exit_of(&ended), Some(10), "{:?}", host.calls);
}

/// An invitation is noted before it is shown, so that none is on a screen that a later run cannot
/// find.
#[tokio::test]
async fn an_invitation_is_noted_before_it_is_shown() {
    let mut host = recorded(vec![Standing::Paired], vec![]);
    let ended = drive(&mut host).await;
    let noted = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::Note(_)));
    let shown = host
        .calls
        .iter()
        .position(|call| matches!(call, Call::ShowInvitation(_)));
    assert!(
        noted.is_some() && noted < shown,
        "the note came before the display: {:?}",
        host.calls
    );
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
}

/// The host's five forms of a status are read as the pairing needs them: a locked invitation is
/// still open, a committed one is paired, and a consumed one keeps its reason.
#[test]
fn the_five_forms_of_a_status_are_read_as_the_pairing_needs() {
    let invitation_id = InvitationId::new(kr_ipc::new_uuid());
    let expires_at_ms = TimestampMs::new(1_764_000_300_000);
    let of = |status| {
        standing(
            invitation_id,
            &PairStatusResult {
                status,
                owner: Nullable::null(),
            },
        )
    };
    let attempt_id = AttemptId::new(Uuid::from_bytes([3; 16]));
    assert!(
        matches!(
            of(PairStatus::Committed {
                device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([4; 16])),
                grant_id: kr_protocol::ids::GrantId::new(Uuid::from_bytes([5; 16])),
            }),
            Standing::Paired
        ),
        "a committed status is a pairing"
    );
    assert!(
        matches!(
            of(PairStatus::Locked {
                attempt_id,
                expires_at_ms
            }),
            Standing::Open
        ),
        "a locked invitation is still open"
    );
    assert!(
        matches!(
            of(PairStatus::Open {
                remaining_confirmations: 3,
                expires_at_ms
            }),
            Standing::Open
        ),
        "an open invitation is open"
    );
    for reason in [
        PairingConsumedReason::Cancelled,
        PairingConsumedReason::Denied,
        PairingConsumedReason::Expired,
    ] {
        assert!(
            matches!(of(PairStatus::Consumed { reason }), Standing::Ended(kept) if kept == reason),
            "a consumed invitation keeps its reason {reason:?}"
        );
    }
    assert!(
        matches!(
            of(PairStatus::AwaitingApproval {
                attempt_id,
                verification_value: "f3c146fd".to_owned(),
                expires_at_ms
            }),
            Standing::Waiting(_)
        ),
        "an invitation that awaits approval has a device that waits"
    );
}

/// What the host answers for an invitation that a device waits at, with the device named.
fn waiting_status(value: &str, name: &str) -> PairStatusResult {
    answer(
        PairStatus::AwaitingApproval {
            attempt_id: AttemptId::new(Uuid::from_bytes([3; 16])),
            verification_value: value.to_owned(),
            expires_at_ms: TimestampMs::new(1_764_000_300_000),
        },
        Some(candidate_named(value, name)),
    )
}

/// The device that answered an invitation, by the name it gave itself.
fn candidate_named(value: &str, name: &str) -> PairCandidateView {
    PairCandidateView {
        device_name: DeviceName::new(name).expect("a name"),
        platform: DevicePlatform::Android,
        keys: DeviceKeys::generate().expect("keys").public_keys(),
        verification_value: value.to_owned(),
    }
}

/// The status of a pairing the host committed.
fn committed() -> PairStatus {
    PairStatus::Committed {
        device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([4; 16])),
        grant_id: kr_protocol::ids::GrantId::new(Uuid::from_bytes([5; 16])),
    }
}

/// What the issuing owner is answered for an invitation in the state `status`.
fn answer(status: PairStatus, candidate: Option<PairCandidateView>) -> PairStatusResult {
    PairStatusResult {
        status,
        owner: Nullable::some(PairOwnerView {
            mode: InviteModeKind::Direct,
            rendezvous_origin: Nullable::null(),
            remaining_confirmations: 3,
            grant_kind: InviteGrantKind::PersonalOwner,
            proposed_grant: ProposedGrant {
                parent_grant_id: Nullable::null(),
                environment_selector: EnvironmentSelector::Any,
                session_selector: SessionSelector::Any,
                actions: CanonicalSet::new(),
                history: HistoryScope {
                    lower_bound_ms: Nullable::null(),
                    include_live_screen: true,
                    named_questions: CanonicalSet::new(),
                    named_approvals: CanonicalSet::new(),
                },
                expiry: GrantExpiry::Never,
                organisation: Nullable::null(),
            },
            candidate: candidate.map_or_else(Nullable::null, Nullable::some),
            approval: Nullable::null(),
            event: Nullable::null(),
        }),
    }
}

/// The guided form names the device that waits and shows none of the verification value: the person
/// types the value that the new device shows, and a value copied from the terminal approves nothing
/// that was looked at.
#[test]
fn the_device_that_waits_is_named_and_its_value_is_not_shown() {
    let invitation_id = InvitationId::new(kr_ipc::new_uuid());
    // More than one value, so that a value of the case's own cannot stand in for the host's.
    for value in ["f3c146fd", "0a9b77de"] {
        let lines = device_lines(invitation_id, &waiting_status(value, "Kitchen Pixel"));
        let shown = lines
            .iter()
            .map(|line| line.text().to_owned())
            .collect::<Vec<_>>()
            .join("\n");
        // Compared as `same_value` compares: ignoring case, spaces and hyphens.
        let normal: String = shown
            .chars()
            .filter(|character| !character.is_whitespace() && *character != '-')
            .flat_map(char::to_lowercase)
            .collect();
        assert!(
            !normal.contains(value),
            "the verification value stands in what the person is shown: {shown}"
        );
        assert!(
            shown.contains("Kitchen Pixel"),
            "the device is named: {shown}"
        );
    }
}

/// Only the host's code for an unknown invitation says that nothing is open. Any other refusal, and
/// a read that failed, leave the state unknown, which is an error and not a guess.
#[test]
fn only_an_unknown_invitation_means_that_nothing_is_open() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let refusal = |code| CliError::Refused(ProtocolError::new(code, "no"));
    let expires_at_ms = TimestampMs::new(1_764_000_300_000);
    assert!(
        earlier_of(left, Err(refusal(ErrorCode::PermissionDenied))).is_err(),
        "a refusal that is not the unknown invitation's is an unknown state"
    );
    assert!(
        earlier_of(left, Err(CliError::Other(Shown::said("down")))).is_err(),
        "a read that failed is an unknown state"
    );
    assert!(
        matches!(
            earlier_of(left, Err(refusal(ErrorCode::InvalidArgument))),
            Ok(Earlier::Nothing)
        ),
        "the host does not know the invitation"
    );
    assert!(matches!(
        earlier_of(
            left,
            Ok(answer(
                PairStatus::Open {
                    remaining_confirmations: 3,
                    expires_at_ms
                },
                None
            ))
        ),
        Ok(Earlier::Open(held)) if held == left
    ));
    assert!(matches!(
        earlier_of(
            left,
            Ok(answer(
                PairStatus::Consumed {
                    reason: PairingConsumedReason::Expired
                },
                None
            ))
        ),
        Ok(Earlier::Nothing)
    ));
}

/// A note that names an invitation which the host committed is a pairing, not nothing open: the run
/// says that the earlier invitation paired the device it names, removes the note, ends 0, and issues
/// no new invitation.
#[tokio::test]
async fn a_noted_invitation_that_paired_a_device_is_not_nothing_open() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let read = earlier_of(
        left,
        Ok(answer(
            committed(),
            Some(candidate_named("f3c146fd", "Kitchen Pixel")),
        )),
    );
    assert!(
        matches!(read, Ok(Earlier::Paired(held, Some(_))) if held == left),
        "a committed invitation is a pairing and names its device"
    );
    let mut host = recorded(vec![], vec![true]);
    host.left_open = Some(left);
    host.left_paired = true;
    host.noted = Some(left);
    let ended = drive(&mut host).await;
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
    assert_eq!(host.issuing(), 0, "{:?}", host.calls);
    assert!(
        host.said().contains("paired a device") && host.said().contains("Kitchen Pixel"),
        "{:?}",
        host.calls
    );
    assert_eq!(host.noted, None, "{:?}", host.calls);
    assert!(!host.calls.contains(&Call::Ask), "{:?}", host.calls);
}

/// A person who declines to end the earlier invitation is not told that nothing was paired before
/// the host is read again: one that was committed while the question stood ends the run with 0.
#[tokio::test]
async fn declining_the_recovery_question_reads_the_earlier_invitation_first() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let mut host = recorded(vec![], vec![false]);
    host.left_open = Some(left);
    host.live.push(left);
    host.noted = Some(left);
    host.commit_while_asked = true;
    let ended = drive(&mut host).await;
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
    assert_eq!(host.issuing(), 0, "{:?}", host.calls);
    assert!(host.said().contains("paired a device"), "{:?}", host.calls);
    assert_eq!(host.noted, None, "{:?}", host.calls);
}

/// A run after one that left an invitation open drives the pairing with a withdrawal that fails and
/// a host that is then read once for `read`.
async fn recovery_with_a_failed_withdrawal(
    read: std::result::Result<Standing, ()>,
) -> (Recorded, InvitationId, Result<()>) {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let mut host = recorded(vec![], vec![true]);
    host.left_open = Some(left);
    host.live.push(left);
    host.noted = Some(left);
    host.withdraw_fails = true;
    host.script.push_back(read);
    let ended = drive(&mut host).await;
    (host, left, ended)
}

/// After a withdrawal that failed, the one read of the host says a pairing it committed: the run
/// ends 0, says so, and issues nothing.
#[tokio::test]
async fn a_failed_withdrawal_that_the_host_shows_committed_ends_paired() {
    let (host, left, ended) = recovery_with_a_failed_withdrawal(Ok(Standing::Paired)).await;
    assert_eq!(exit_of(&ended), None, "{:?}", host.calls);
    assert_eq!(host.issuing(), 0, "{:?}", host.calls);
    assert!(
        host.said().contains("paired the device"),
        "{:?}",
        host.calls
    );
    assert_eq!(host.noted, None, "{left}: {:?}", host.calls);
}

/// After a withdrawal that failed, a cancellation or a denial that the host shows is an end with
/// the code of a refusal, not a reason for a new invitation.
#[tokio::test]
async fn a_failed_withdrawal_that_the_host_shows_cancelled_ends_cancelled() {
    for reason in [
        PairingConsumedReason::Cancelled,
        PairingConsumedReason::Denied,
    ] {
        let (host, _, ended) = recovery_with_a_failed_withdrawal(Ok(Standing::Ended(reason))).await;
        assert_eq!(exit_of(&ended), Some(10), "{reason:?}: {:?}", host.calls);
        assert_eq!(host.issuing(), 0, "{reason:?}: {:?}", host.calls);
        assert_eq!(
            host.calls.iter().filter(|call| **call == Call::Ask).count(),
            1,
            "only the recovery question is asked: {:?}",
            host.calls
        );
    }
}

/// After a withdrawal that failed, an invitation that the host shows still open stands: the run
/// says so, keeps the note, issues nothing, and ends 1.
#[tokio::test]
async fn a_failed_withdrawal_that_the_host_shows_open_keeps_the_note() {
    let (host, left, ended) = recovery_with_a_failed_withdrawal(Ok(Standing::Open)).await;
    assert_eq!(exit_of(&ended), Some(1), "{:?}", host.calls);
    assert_eq!(host.noted, Some(left), "{:?}", host.calls);
    assert_eq!(host.issuing(), 0, "{:?}", host.calls);
    let words = ended
        .err()
        .map(|error| error.said().to_string())
        .unwrap_or_default();
    assert!(words.contains("still stands"), "{words}");
}

/// After a withdrawal that failed, a host that cannot be read leaves the state unknown: the run
/// ends 1 with words, keeps the note and issues nothing.
#[tokio::test]
async fn a_failed_withdrawal_with_an_unreadable_host_ends_unknown() {
    let (host, left, ended) = recovery_with_a_failed_withdrawal(Err(())).await;
    assert_eq!(exit_of(&ended), Some(1), "{:?}", host.calls);
    assert_eq!(host.noted, Some(left), "{:?}", host.calls);
    assert_eq!(host.issuing(), 0, "{:?}", host.calls);
    let words = ended
        .err()
        .map(|error| error.said().to_string())
        .unwrap_or_default();
    assert!(words.contains("is not known"), "{words}");
}

/// A run removes the note only when it names its own invitation: a note that names another one is
/// left for the run it belongs to.
#[test]
fn a_note_is_removed_only_when_it_names_the_invitation() {
    let directory = tempfile::tempdir().expect("a folder of the case's own");
    let ours = InvitationId::new(kr_ipc::new_uuid());
    let theirs = InvitationId::new(kr_ipc::new_uuid());
    write_note(directory.path(), theirs).expect("the note is written");
    remove_note_of(directory.path(), ours);
    assert_eq!(
        read_note(directory.path()).ok().flatten(),
        Some(theirs),
        "a note that names another invitation stands"
    );
    remove_note_of(directory.path(), theirs);
    assert_eq!(
        read_note(directory.path()).ok().flatten(),
        None,
        "a note that names the invitation is removed"
    );
}

/// Only a pairing the host committed holds its result through the end of the command: after a stream
/// refused what was written, the command ends with the status of that answer, 0, where any other
/// command that succeeded ends with the failure for the stream. A pairing that ended otherwise holds
/// nothing, and a command that failed keeps its own failure. The status is asked of the function that
/// the end of the command calls. Nothing but [`completed`] makes the proof that holds the result.
#[test]
fn only_a_committed_pairing_holds_its_result() {
    use std::process::ExitCode;

    let _alone = crate::report::committed_result_alone();
    let unwritten = CliError::Terminal(Shown::said("standard output could not be written"));
    let for_the_stream = ExitCode::from(unwritten.exit_code());
    assert_eq!(
        crate::report::status_after_unwritten(ExitCode::SUCCESS, &unwritten),
        for_the_stream,
        "nothing holds a result before a pairing ends"
    );
    let cancelled = completed(Err(CliError::PairingCancelled(Shown::said("withdrawn"))));
    assert!(cancelled.is_err(), "a cancelled pairing is an error");
    assert_eq!(
        crate::report::status_after_unwritten(ExitCode::SUCCESS, &unwritten),
        for_the_stream,
        "a pairing that did not commit holds nothing"
    );
    assert!(matches!(completed(Ok(())), Ok(Completion::Done)));
    assert_eq!(
        crate::report::status_after_unwritten(ExitCode::SUCCESS, &unwritten),
        ExitCode::SUCCESS,
        "a committed pairing ends 0 after a stream refused what was written"
    );
    assert_eq!(
        crate::report::status_after_unwritten(ExitCode::from(10), &unwritten),
        ExitCode::from(10),
        "a command that failed keeps its own failure"
    );
}

/// Where the state of an invitation is not known, or an invitation stands, the words send the
/// person to the command that ends it and to a new pairing, never to a command that shows the
/// verification value: a value copied from `kr pair status` into `kr pair confirm` approves a device
/// that nobody looked at. The two refusals before the host is asked, for `--json` and for no
/// terminal, send the person to the plain commands, which show that value while a device waits: they
/// are held as they are, so that a later change of them is seen.
#[tokio::test]
async fn no_words_of_the_guided_form_send_a_person_to_the_command_that_shows_the_value() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let mut all: Vec<(&str, String)> = Vec::new();
    for (label, read) in [
        ("a host that cannot be read", Err(())),
        ("an invitation that still stands", Ok(Standing::Open)),
    ] {
        let (_, _, ended) = recovery_with_a_failed_withdrawal(read).await;
        all.push((
            label,
            ended
                .err()
                .map(|error| error.said().to_string())
                .unwrap_or_default(),
        ));
    }
    let unknown = earlier_of(left, Err(CliError::Other(Shown::said("down"))));
    all.push((
        "a note whose invitation cannot be read",
        unknown
            .err()
            .map(|error| error.said().to_string())
            .unwrap_or_default(),
    ));
    for (label, words) in &all {
        assert!(
            !words.contains("kr pair status") && !words.contains("kr pair confirm"),
            "{label}: the words name a command that shows the value: {words}"
        );
        assert!(
            words.contains("kr pair cancel") && words.contains("start a new kr pair"),
            "{label}: the words name the end and a new pairing: {words}"
        );
    }
    // The words for an invitation that no note names name the command that ends it, too.
    let mut unnoted = recorded(vec![], vec![]);
    unnoted.note_fails = true;
    unnoted.withdraw_fails = true;
    let ended = drive(&mut unnoted).await;
    let refused = after_refused_issue(CliError::Refused(ProtocolError::new(
        ErrorCode::InvalidArgument,
        "this host is already offering an invitation; cancel it before issuing another",
    )));
    for (label, words) in [
        (
            "an invitation that no note names",
            ended
                .err()
                .map(|error| error.said().to_string())
                .unwrap_or_default(),
        ),
        ("a refused issue", refused.said().to_string()),
    ] {
        assert!(
            !words.contains("kr pair status") && !words.contains("kr pair confirm"),
            "{label}: the words name a command that shows the value: {words}"
        );
        assert!(
            words.contains("kr pair cancel"),
            "{label}: the words name the end: {words}"
        );
    }
    // The refusals before the host is asked name the plain commands, as the plain flow has them.
    for (label, refusal, code) in [
        ("--json", json_refusal(), 2),
        ("no terminal", no_terminal_refusal(), 6),
    ] {
        let words = refusal.said().to_string();
        assert_eq!(refusal.exit_code(), code, "{label}: {words}");
        assert!(
            words.contains("kr pair status") && words.contains("kr pair confirm"),
            "{label}: the words name the plain commands: {words}"
        );
    }
}

/// An invitation whose note cannot be written is withdrawn before it is shown, and the run says so:
/// no invitation stands that a later run cannot find.
#[tokio::test]
async fn an_invitation_whose_note_cannot_be_written_is_withdrawn_and_said_so() {
    let mut host = recorded(vec![], vec![]);
    host.note_fails = true;
    let ended = drive(&mut host).await;
    assert!(
        host.live.is_empty(),
        "an invitation stands: {:?}",
        host.calls
    );
    assert_eq!(exit_of(&ended), Some(1), "{:?}", host.calls);
    assert!(
        !host
            .calls
            .iter()
            .any(|call| matches!(call, Call::ShowInvitation(_))),
        "an invitation with no note was shown: {:?}",
        host.calls
    );
    let words = ended
        .err()
        .map(|error| error.said().to_string())
        .unwrap_or_default();
    assert!(words.contains("was withdrawn"), "{words}");
}

/// A note that cannot be written and a withdrawal that fails leave an open invitation that no note
/// names: the words name it, say that it ends by itself, and name the command that ends it now.
#[tokio::test]
async fn an_invitation_with_no_note_and_no_withdrawal_is_named_in_the_words() {
    let mut host = recorded(vec![], vec![]);
    host.note_fails = true;
    host.withdraw_fails = true;
    let ended = drive(&mut host).await;
    let words = ended
        .err()
        .map(|error| error.said().to_string())
        .unwrap_or_default();
    let named = host
        .issued
        .first()
        .map(|invitation| format!("kr pair cancel {invitation}"))
        .unwrap_or_default();
    assert!(
        words.contains(&named) && !named.is_empty(),
        "the words name the open invitation: {words}"
    );
    assert!(words.contains("five minutes"), "{words}");
}

/// The host's refusal to issue while it already offers an invitation says that an earlier run may
/// have left it, that it ends by itself, and the command that ends it now; the code, and so the exit
/// status, is the host's own. A refusal for another reason is not touched.
#[test]
fn a_refused_issue_because_an_invitation_stands_says_what_may_have_happened() {
    let stands = after_refused_issue(CliError::Refused(ProtocolError::new(
        ErrorCode::InvalidArgument,
        "this host is already offering an invitation; cancel it before issuing another",
    )));
    assert_eq!(stands.exit_code(), 8, "{}", stands.said());
    let words = stands.said().to_string();
    assert!(
        words.contains("left it open")
            && words.contains("five minutes")
            && words.contains("kr pair cancel"),
        "{words}"
    );
    let other = after_refused_issue(CliError::Refused(ProtocolError::new(
        ErrorCode::PermissionDenied,
        "no",
    )));
    assert!(
        matches!(&other, CliError::Refused(error) if error.message == "no"),
        "a refusal for another reason is not touched"
    );
}

/// A refusal that keeps the note ends each later run, so the words name the note's file and say that
/// removing it is safe once the invitation has been ended.
#[test]
fn a_refusal_that_keeps_the_note_names_its_file_and_says_when_removing_it_is_safe() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    let refused = earlier_of(
        left,
        Err(CliError::Refused(ProtocolError::new(
            ErrorCode::PermissionDenied,
            "no",
        ))),
    );
    let words = refused
        .err()
        .map(|error| error.said().to_string())
        .unwrap_or_default();
    assert!(words.contains(NOTE_FILE), "{words}");
    assert!(
        words.contains("safe once kr pair cancel has run"),
        "{words}"
    );
}

/// A device that cannot be shown to the person is never confirmed: the run ends with the terminal's
/// failure, exit status 6, before any confirmation, and its invitation stays open and noted for the
/// next run.
#[tokio::test]
async fn a_device_that_cannot_be_shown_is_not_confirmed() {
    let mut host = recorded(vec![Standing::Waiting(Vec::new())], vec![]);
    host.show_fails = true;
    let ended = drive(&mut host).await;
    assert!(
        host.confirms().is_empty(),
        "a device that was not shown was confirmed: {:?}",
        host.calls
    );
    assert_eq!(exit_of(&ended), Some(6), "{:?}", host.calls);
    assert_eq!(
        host.noted,
        host.issued.first().copied(),
        "the invitation stays noted: {:?}",
        host.calls
    );
    assert_eq!(host.live, host.issued, "the invitation stays open");
}

/// The invitation that Ctrl-C at the value prompt leaves has a device that waits at it: a later run
/// reads it as open, and asks, rather than as nothing open.
#[test]
fn a_noted_invitation_with_a_device_that_waits_is_open() {
    let left = InvitationId::new(kr_ipc::new_uuid());
    assert!(
        matches!(
            earlier_of(left, Ok(waiting_status("f3c146fd", "Kitchen Pixel"))),
            Ok(Earlier::Open(held)) if held == left
        ),
        "a device waits at the invitation, so it is open"
    );
}
