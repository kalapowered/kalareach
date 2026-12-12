//! `kr pair` with no word after it: the whole pairing in one process.
//!
//! One process issues the invitation as `kr pair invite --owner` does, reads `pair.status` until a
//! device waits for approval, names the device, and approves it as `kr pair confirm` does. It shows
//! no verification value: the person types the value that the new device shows. It calls the
//! functions of those subcommands, so the checks of the ceremony are theirs: the terminal, the
//! refusal inside a session, and what the person types to approve. When an
//! invitation ends without a pairing it asks whether to make a new one.
//!
//! One guided pairing runs at a time in an environment: a lock beside the note of the invitation
//! is held for the whole run, and a second run refuses and names the first run's invitation.
//!
//! The exit code says how the pairing ended, and `kr setup` reads it. 0 is a pairing the host
//! committed, said in one line, and a line that could not be written afterwards does not change
//! it. 10 is an invitation that was withdrawn or a device that was denied, and 11 an invitation
//! that ended and was not renewed. A refusal by a guard keeps the exit code that the plain
//! subcommands give for it (6 without a terminal, 8 inside a session). A terminal that fails during
//! the run ends it with 6 as well, and leaves the invitation open and noted. When the host's word
//! on how the pairing ended cannot be had, the run ends with 1 and says so: the device may be
//! paired.

use std::fs::TryLockError;
use std::io::IsTerminal as _;
use std::path::Path;

use kr_client::shown;
use kr_client::shown::{Said as _, Shown};
use kr_ipc::client::LocalClient;
use kr_ipc::paths::HostPaths;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{BuildId, InvitationId};
use kr_protocol::invitation::PairCandidateView;
use kr_protocol::pairing::{PairStatus, PairingConsumedReason};
use kr_protocol::preauth::PairStatusResult;

use super::{
    IssuedInvitation, OWNER_DEVICE_POLL, Terminal, approve, device_name, ended_because, issue,
    read_status_within, show_guided_invitation, typed_value_was_wrong, withdraw_invitation,
};
use crate::cli::{PairInvitationArguments, PairInviteArguments};
use crate::error::{CliError, Result};
use crate::output::{self, Line};
use crate::plugin;
use crate::report::Completion;
use crate::resolve;
use crate::stdout_line;

/// How long after an invitation's own expiry the host is given to say that it ended, in
/// milliseconds. An invitation that is still open then is withdrawn.
const ENDED_WITHIN_MS: u64 = 10_000;

/// How many times the person is asked again for the new device's verification value after a value
/// that did not match. The value after that is the last: the device is denied.
const RETYPES: usize = 3;

/// The note of the invitation a run works on, in the environment's runtime folder: a later run
/// finds an invitation that a run ended from the keyboard left open. An invitation does not outlive
/// the runtime folder either.
const NOTE_FILE: &str = "guided-pairing-invitation";

/// The lock a guided run holds from its start to its end, beside the note.
const LOCK_FILE: &str = "guided-pairing.lock";

/// Runs the guided pairing.
///
/// # Errors
///
/// Returns the refusal of a guard, the host's refusal, a transport failure, or the cancelled or
/// not renewed ending of the pairing.
pub async fn run(paths: &HostPaths, direct: bool, json: bool) -> Result<Completion> {
    if json {
        return Err(json_refusal());
    }
    if !std::io::stdin().is_terminal() || !output::is_terminal() {
        return Err(no_terminal_refusal());
    }
    let build_id = crate::build_id();
    super::guard(
        &build_id,
        "the guided pairing is held at a terminal outside every session",
    )
    .await?;
    let environment = resolve::select(paths, None)?;
    // The controlling terminal is opened before anything is asked of the host, so that a run with
    // no terminal to show a device on ends before it issues an invitation.
    let terminal = Terminal::open()?;
    let mut live = Live {
        paths,
        build_id,
        environment,
        arguments: PairInviteArguments {
            owner: true,
            guest: None,
            direct,
            origin: None,
            organisation: None,
            environment: None,
        },
        client: None,
        terminal,
        invited: None,
    };
    live.connection().await?;
    let _lock = take_lock(live.environment.paths.runtime_dir())?;
    completed(drive(&mut live).await)
}

/// The refusal of `--json`, which the guided form does not take: the plain commands each do.
fn json_refusal() -> CliError {
    CliError::Usage(shown!(
        "kr pair guides the whole pairing and has no --json: use kr pair invite, kr pair status and \
         kr pair confirm, each with --json"
    ))
}

/// The refusal of a run whose standard input or output is not a terminal: the plain commands run one
/// step at a time there.
fn no_terminal_refusal() -> CliError {
    CliError::Terminal(shown!(
        "kr pair guides the whole pairing at a terminal, and standard input or output here is not \
         one: run kr pair invite --owner, kr pair status <invitation> and kr pair confirm \
         <invitation> one at a time"
    ))
}

/// The proof that the host committed a pairing. Only this module makes it, in [`completed`], so that
/// no other path can ask for the exit status of a committed pairing.
pub(crate) struct Committed(());

/// The end of a run: a pairing the host committed holds its result through the end of the command,
/// so that a line which could not be written afterwards does not change the exit status that
/// `kr setup` reads. Any other end holds nothing.
fn completed(driven: Result<()>) -> Result<Completion> {
    driven?;
    crate::report::hold_committed_result(&Committed(()));
    Ok(Completion::Done)
}

/// What the host says of an invitation, as far as the pairing needs it.
enum Standing {
    /// Nobody has answered it, or a device is finishing: wait.
    Open,
    /// A device waits for approval; these lines show it to the person.
    Waiting(Vec<Line>),
    /// The pairing is committed.
    Paired,
    /// The invitation ended without a pairing.
    Ended(PairingConsumedReason),
}

/// What one typing of the confirmation came to.
enum Confirmed {
    /// The host paired the device, and `kr pair confirm` said so.
    Paired,
    /// The value typed was not the one the host sees; nothing was confirmed.
    WrongValue,
}

/// How an invitation ended, for the person and the exit code.
enum Left {
    /// The device was paired by the confirmation of this run, which said so.
    Approved,
    /// The host says the device was paired, and this run has not said so.
    Paired,
    /// The invitation was withdrawn or the device denied: nothing was paired, and no new invitation
    /// is offered.
    Cancelled(PairingConsumedReason),
    /// The invitation ended without a pairing, for the reason said: a new one may be offered.
    Ended(&'static str),
}

/// What the note of an earlier run leads to, from what the host says of the invitation it names.
enum Earlier {
    /// Nothing stands: there is no note, or the host says the invitation ended without a pairing or
    /// does not know it.
    Nothing,
    /// The invitation is still open, or a device waits at it.
    Open(InvitationId),
    /// The host paired a device with the invitation, which no run said. The line names the device
    /// when the host says which.
    Paired(InvitationId, Option<Line>),
}

/// What follows the end of an invitation.
enum After {
    /// The run is over: a device is paired.
    Over,
    /// The pairing is not over: a new invitation is offered, for the reason said.
    Offer(&'static str),
}

/// What the guided pairing asks of the host and of the person, one step at a time. Each step of the
/// pairing is the call that the plain subcommand of the same name makes.
trait Steps {
    /// `kr pair invite --owner`: asks for the owner's confirmation and issues the invitation.
    /// Returns its identifier and when it expires, in UTC milliseconds.
    async fn issue_invitation(&mut self) -> Result<(InvitationId, u64)>;
    /// Shows the invitation issued last, as `kr pair invite` shows it.
    fn show_invitation(&mut self, invitation_id: InvitationId) -> Result<()>;
    /// The host's `pair.status` of an invitation.
    async fn status(&mut self, invitation_id: InvitationId) -> Result<Standing>;
    /// Shows which device waits.
    fn show_device(&mut self, lines: &[Line]) -> Result<()>;
    /// `kr pair confirm`: takes the person's answers once and approves the device.
    async fn confirm(&mut self, invitation_id: InvitationId) -> Result<Confirmed>;
    /// `kr pair cancel`, or with `deny` the same with `--deny`: withdraws an invitation, and
    /// returns how the host says it stands.
    async fn withdraw(&mut self, invitation_id: InvitationId, deny: bool) -> Result<Standing>;
    /// What the invitation that an earlier run noted stands at, read from the host.
    async fn earlier(&mut self) -> Result<Earlier>;
    /// Notes the invitation this run works on, for a later run to find.
    fn note(&mut self, invitation_id: InvitationId) -> Result<()>;
    /// Removes the note when it names this invitation. It never fails: what the host said of the
    /// invitation is the result, whatever becomes of its note.
    fn clear_note(&mut self, invitation_id: InvitationId);
    /// Says why a new invitation is on offer and asks whether to make it.
    fn renew(&mut self, because: &'static str) -> Result<bool>;
    /// Lets go of the connection to the host, so that the next read opens a new one.
    fn reconnect(&mut self);
    /// Says one line to the person.
    fn tell(&mut self, line: &Line) -> Result<()>;
    /// Waits for one poll.
    async fn pause(&mut self);
    /// The time now, in UTC milliseconds.
    fn now_ms(&self) -> u64;
}

/// Runs the pairing to its end: `Ok` only after a pairing the host committed.
async fn drive(steps: &mut impl Steps) -> Result<()> {
    match steps.earlier().await? {
        Earlier::Nothing => {}
        Earlier::Paired(left, device) => {
            steps.clear_note(left);
            say_earlier_paired(steps, left, device);
            return Ok(());
        }
        Earlier::Open(left) => {
            if !steps.renew("an earlier run left an invitation open, and a new one cancels it")? {
                return declined(steps, left).await;
            }
            let ended =
                withdrawn(steps, left, false, "the earlier invitation was withdrawn").await?;
            if let After::Over = after(steps, left, ended)? {
                return Ok(());
            }
        }
    }
    loop {
        let (invitation_id, expires_at_ms) = steps.issue_invitation().await?;
        // The note is written before the invitation is shown, so that no invitation is on a screen
        // that a later run cannot find.
        if let Err(error) = steps.note(invitation_id) {
            return Err(unnoted(steps, invitation_id, error).await);
        }
        steps.show_invitation(invitation_id)?;
        let left = wait_for(steps, invitation_id, expires_at_ms).await?;
        match after(steps, invitation_id, left)? {
            After::Over => return Ok(()),
            After::Offer(because) => {
                if !steps.renew(because)? {
                    return Err(CliError::PairingNotRenewed(shown!(
                        "{}, and nothing was paired",
                        because
                    )));
                }
            }
        }
    }
}

/// What the run does once an invitation has ended, and the note of it is of no use any more.
fn after(steps: &mut impl Steps, invitation_id: InvitationId, left: Left) -> Result<After> {
    steps.clear_note(invitation_id);
    match left {
        Left::Approved => Ok(After::Over),
        Left::Paired => {
            say_paired(steps, invitation_id);
            Ok(After::Over)
        }
        Left::Cancelled(reason) => Err(CliError::PairingCancelled(shown!(
            "{}, and nothing was paired",
            ended_because(reason)
        ))),
        Left::Ended(because) => Ok(After::Offer(because)),
    }
}

/// The person did not want an earlier invitation ended. The host is read again before the run ends:
/// that invitation may have been committed, or have ended, while the person was asked.
async fn declined(steps: &mut impl Steps, left: InvitationId) -> Result<()> {
    match steps.earlier().await? {
        Earlier::Paired(paired, device) => {
            steps.clear_note(paired);
            say_earlier_paired(steps, paired, device);
            Ok(())
        }
        Earlier::Open(_) => Err(CliError::PairingNotRenewed(shown!(
            "the earlier invitation {} stays open, and nothing was paired",
            left
        ))),
        Earlier::Nothing => {
            steps.clear_note(left);
            Err(CliError::PairingNotRenewed(shown!(
                "the earlier invitation {} ended, and nothing was paired",
                left
            )))
        }
    }
}

/// An invitation was issued and its note could not be written, so no later run can find it. It is
/// withdrawn, and what the host says of that is said: an invitation that may still stand is named,
/// and it ends by itself.
async fn unnoted(steps: &mut impl Steps, invitation_id: InvitationId, error: CliError) -> CliError {
    let withdrawn = matches!(
        steps.withdraw(invitation_id, false).await,
        Ok(Standing::Ended(_))
    );
    if withdrawn {
        CliError::Other(shown!(
            "the note of invitation {} could not be made ({}), so the invitation was withdrawn",
            invitation_id,
            error.said()
        ))
    } else {
        CliError::Other(shown!(
            "the note of invitation {} could not be made ({}), and the invitation may still be \
             open: it ends by itself within five minutes, and kr pair cancel {} ends it now",
            invitation_id,
            error.said(),
            invitation_id
        ))
    }
}

/// Says that the device is paired. The pairing is the result, so a line that cannot be said does
/// not change it.
fn say_paired(steps: &mut impl Steps, invitation_id: InvitationId) {
    let _ = steps.tell(&stdout_line!(
        "Invitation {} paired the device.",
        invitation_id
    ));
}

/// Says that an earlier run's invitation paired a device, and which, so that nothing new is made.
fn say_earlier_paired(steps: &mut impl Steps, invitation_id: InvitationId, device: Option<Line>) {
    let _ = steps.tell(&stdout_line!(
        "The earlier invitation {} paired a device, so no new invitation was made.",
        invitation_id
    ));
    if let Some(device) = device {
        let _ = steps.tell(&device);
    }
}

/// Reads the invitation until a device waits for approval and is confirmed, or the invitation ends.
async fn wait_for(
    steps: &mut impl Steps,
    invitation_id: InvitationId,
    expires_at_ms: u64,
) -> Result<Left> {
    loop {
        match steps.status(invitation_id).await? {
            Standing::Waiting(lines) => {
                steps.show_device(&lines)?;
                return confirm_device(steps, invitation_id).await;
            }
            Standing::Open => {
                if steps.now_ms() >= expires_at_ms.saturating_add(ENDED_WITHIN_MS) {
                    return withdrawn(
                        steps,
                        invitation_id,
                        false,
                        "the invitation ran out of time",
                    )
                    .await;
                }
                steps.pause().await;
            }
            standing => {
                if let Some(left) = left_by(standing) {
                    return Ok(left);
                }
            }
        }
    }
}

/// Takes the person's confirmation of the device, again after a value that did not match or that
/// the host did not take while the device still waits, up to [`RETYPES`] times, and then denies the
/// device. When the confirmation fails or its answer is lost, the host is asked once, on a new
/// connection, how the invitation stands: that is the result, not the failure, and only a device
/// that no longer waits is withdrawn.
async fn confirm_device(steps: &mut impl Steps, invitation_id: InvitationId) -> Result<Left> {
    let mut retyped = 0;
    loop {
        let cause = match steps.confirm(invitation_id).await {
            Ok(Confirmed::Paired) => return Ok(Left::Approved),
            Ok(Confirmed::WrongValue) => NOT_THE_VALUE,
            Err(failure) => {
                // The connection stood idle while the person typed, and a host that started again
                // in between answers on a new one.
                steps.reconnect();
                let standing = read_after(steps, invitation_id, failure).await?;
                if !matches!(standing, Standing::Waiting(_)) {
                    return match left_by(standing) {
                        Some(left) => Ok(left),
                        None => {
                            withdrawn(
                                steps,
                                invitation_id,
                                false,
                                "the host did not take the confirmation",
                            )
                            .await
                        }
                    };
                }
                // The device still waits: the value was typed too late, or could not be taken.
                // A device that waits is not withdrawn; the value is asked for again.
                VALUE_NOT_TAKEN
            }
        };
        if retyped == RETYPES {
            steps.tell(&stdout_line!(
                "{} Four values were tried, so this run is ending the invitation.",
                cause
            ))?;
            let left = withdrawn(steps, invitation_id, true, "the device was denied").await?;
            if matches!(left, Left::Cancelled(PairingConsumedReason::Denied)) {
                let _ = steps.tell(&stdout_line!("The device is denied."));
            }
            return Ok(left);
        }
        retyped += 1;
        steps.tell(&stdout_line!(
            "{} Look at the new device, and type the value that it shows now.",
            cause
        ))?;
    }
}

/// What is said of a value that is not the one the host sees.
const NOT_THE_VALUE: &str = "That is not the value that the new device shows.";

/// What is said when the host did not take a value and the device still waits: the time that a
/// value is good for ended while it was typed, or it could not be taken.
const VALUE_NOT_TAKEN: &str = "The host did not take that value, and the new device still waits: \
                               a value is good for two minutes.";

/// Withdraws an invitation, or with `deny` denies the device that answered it, and says how it
/// stands. The host's answer to the withdrawal is that: a cancellation is what this run did, and a
/// new invitation may follow. When the withdrawal fails or its answer is lost, the host is asked
/// once, and what it says decides: a pairing it committed, a cancellation or a denial it shows, and
/// an invitation that ended for any other reason are ends of their own, and only an invitation that
/// ran out of time or ended without the person's doing offers a new one. An invitation that is still
/// open or waiting after that is an error that keeps its note: a new one is issued only after the
/// old one has ended, so there are never two open.
async fn withdrawn(
    steps: &mut impl Steps,
    invitation_id: InvitationId,
    deny: bool,
    because: &'static str,
) -> Result<Left> {
    let standing = match steps.withdraw(invitation_id, deny).await {
        Ok(Standing::Ended(PairingConsumedReason::Cancelled)) if !deny => {
            return Ok(Left::Ended(because));
        }
        Ok(standing) => standing,
        Err(failure) => read_after(steps, invitation_id, failure).await?,
    };
    left_by(standing).ok_or_else(|| {
        CliError::Other(shown!(
            "invitation {} still stands, and its note is kept, so no new one was issued: end it \
             with kr pair cancel {}, and then start a new kr pair",
            invitation_id,
            invitation_id
        ))
    })
}

/// How the host says an invitation stands after a call about it failed, read once. A read that
/// fails too leaves the state unknown, which is an error with words and not a guess: the device
/// may be paired.
async fn read_after(
    steps: &mut impl Steps,
    invitation_id: InvitationId,
    failure: CliError,
) -> Result<Standing> {
    steps.status(invitation_id).await.map_err(|_| {
        CliError::Other(shown!(
            "whether invitation {} paired the device is not known ({}), and its note is kept: end \
             it with kr pair cancel {}, and then start a new kr pair",
            invitation_id,
            failure.said(),
            invitation_id
        ))
    })
}

/// How an invitation that has ended stands, and none when it is still open or waiting.
fn left_by(standing: Standing) -> Option<Left> {
    match standing {
        Standing::Paired => Some(Left::Paired),
        Standing::Ended(
            reason @ (PairingConsumedReason::Cancelled | PairingConsumedReason::Denied),
        ) => Some(Left::Cancelled(reason)),
        Standing::Ended(reason) => Some(Left::Ended(ended_because(reason))),
        Standing::Open | Standing::Waiting(_) => None,
    }
}

/// What the host's answer says of an invitation.
fn standing(invitation_id: InvitationId, result: &PairStatusResult) -> Standing {
    match &result.status {
        PairStatus::AwaitingApproval { .. } => {
            Standing::Waiting(device_lines(invitation_id, result))
        }
        PairStatus::Committed { .. } => Standing::Paired,
        PairStatus::Consumed { reason } => Standing::Ended(*reason),
        PairStatus::Open { .. } | PairStatus::Locked { .. } => Standing::Open,
    }
}

/// What the invitation that a note names stands at, from what the host said of it. A pairing the
/// host committed is not nothing: a device is paired. Only the host's code for an unknown
/// invitation says that nothing is open; any other refusal, and a read that failed, leave the state
/// unknown, which is an error with words, and the note stays.
fn earlier_of(left: InvitationId, read: Result<PairStatusResult>) -> Result<Earlier> {
    match read {
        Ok(result) => Ok(match standing(left, &result) {
            Standing::Open | Standing::Waiting(_) => Earlier::Open(left),
            Standing::Paired => Earlier::Paired(left, device_named(&result)),
            Standing::Ended(_) => Earlier::Nothing,
        }),
        Err(CliError::Refused(error)) if error.code == ErrorCode::InvalidArgument => {
            Ok(Earlier::Nothing)
        }
        Err(error) => Err(CliError::Other(shown!(
            "whether invitation {} is still open is not known ({}). Its note, the file {} in this \
             host's runtime folder, is kept, and each kr pair ends here until it is gone: end the \
             invitation with kr pair cancel {}, and then start a new kr pair. Removing the note is \
             safe once kr pair cancel has run",
            left,
            error.said(),
            NOTE_FILE,
            left
        ))),
    }
}

/// The line that names the device of an invitation, when the host's answer holds it.
fn device_named(status: &PairStatusResult) -> Option<Line> {
    status
        .owner
        .0
        .as_ref()
        .and_then(|view| view.candidate.0.as_ref())
        .map(device_line)
}

/// The line that names a device, by the name it gave itself.
fn device_line(candidate: &PairCandidateView) -> Line {
    stdout_line!(
        "The device is {} ({}).",
        device_name(candidate),
        crate::shown::platform(candidate.platform)
    )
}

/// The host's refusal to issue an invitation while it already offers one, in words that say what
/// may have happened and what ends it: an earlier run can have left it open with no note that names
/// it, and no command lists it. Any other refusal passes as it is, and the code, and so the exit
/// status, stays the host's.
fn after_refused_issue(error: CliError) -> CliError {
    let (CliError::Refused(refusal) | CliError::ServiceRefused { error: refusal, .. }) = &error
    else {
        return error;
    };
    if refusal.code != ErrorCode::InvalidArgument
        || !refusal.message.contains("already offering an invitation")
    {
        return error;
    }
    CliError::refused_in_its_own_words(
        refusal.code,
        Shown::said(
            "this host is already offering an invitation: an earlier run that was interrupted may \
             have left it open, and it ends by itself within five minutes. If you have the \
             invitation's identifier from that run, kr pair cancel <invitation> ends it now",
        ),
    )
}

/// The invitation a note names, when there is one.
fn read_note(directory: &Path) -> Result<Option<InvitationId>> {
    let Some(bytes) = kr_ipc::paths::read_owner_only_file(&directory.join(NOTE_FILE), 64)? else {
        return Ok(None);
    };
    Ok(String::from_utf8_lossy(&bytes).trim().parse().ok())
}

/// Notes the invitation this run works on.
fn write_note(directory: &Path, invitation_id: InvitationId) -> Result<()> {
    kr_ipc::paths::write_owner_only_file(
        &directory.join(NOTE_FILE),
        invitation_id.to_string().as_bytes(),
    )?;
    Ok(())
}

/// Removes the note when it names this invitation, and leaves a note that names another one.
fn remove_note_of(directory: &Path, invitation_id: InvitationId) {
    if matches!(read_note(directory), Ok(Some(named)) if named == invitation_id) {
        let _ = std::fs::remove_file(directory.join(NOTE_FILE));
    }
}

/// The hold of a guided run on its environment, for as long as the value lives.
struct RunLock {
    _file: std::fs::File,
}

/// Takes the lock of the guided pairing without waiting, and refuses when another run holds it.
fn take_lock(directory: &Path) -> Result<RunLock> {
    let file = kr_ipc::paths::open_lock_file(&directory.join(LOCK_FILE)).map_err(|error| {
        CliError::Other(shown!(
            "the lock of the guided pairing could not be made: {}",
            Shown::io(&error)
        ))
    })?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(RunLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                return Err(CliError::refused_in_its_own_words(
                    ErrorCode::ResourceUnavailable,
                    match read_note(directory) {
                        Ok(Some(invitation_id)) => shown!(
                            "another kr pair is running here, with invitation {}: finish the \
                             pairing there, or end it with kr pair cancel {}",
                            invitation_id,
                            invitation_id
                        ),
                        _ => Shown::said(
                            "another kr pair is running here and has not issued its invitation \
                             yet: finish the pairing there, or end that run",
                        ),
                    },
                ));
            }
            Err(TryLockError::Error(error)) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(TryLockError::Error(error)) => {
                return Err(CliError::Other(shown!(
                    "the lock of the guided pairing could not be taken: {}",
                    Shown::io(&error)
                )));
            }
        }
    }
}

/// The steps against the host, as the plain subcommands take them.
struct Live<'a> {
    paths: &'a HostPaths,
    build_id: BuildId,
    environment: resolve::KnownEnvironment,
    arguments: PairInviteArguments,
    /// The connection the status is read and an invitation withdrawn over, opened at the first need
    /// and opened again after a call on it failed or was not answered.
    client: Option<LocalClient>,
    /// The controlling terminal, which the device and the questions are shown on.
    terminal: Terminal,
    /// The invitation issued last.
    invited: Option<IssuedInvitation>,
}

impl Live<'_> {
    fn directory(&self) -> &Path {
        self.environment.paths.runtime_dir()
    }

    async fn connection(&mut self) -> Result<&mut LocalClient> {
        if self.client.is_none() {
            self.client = Some(
                resolve::open_controller(&self.environment.paths, self.build_id.clone()).await?,
            );
        }
        self.client
            .as_mut()
            .ok_or_else(|| CliError::Other(shown!("the host's connection was not made")))
    }

    /// Lets go of the connection after a call on it failed or was not answered: a later request on
    /// it would meet the frame of the earlier one.
    fn settle<T>(&mut self, result: Result<T>) -> Result<T> {
        if matches!(&result, Err(error) if !matches!(error, CliError::Refused(_))) {
            self.client = None;
        }
        result
    }

    async fn read(&mut self, invitation_id: InvitationId) -> Result<PairStatusResult> {
        let client = self.connection().await?;
        let read = read_status_within(client, invitation_id).await;
        self.settle(read)
    }
}

/// What the person is shown when a device waits: that one answered, and which. The verification
/// value is not among it: the person types the value that the new device shows, so a value copied
/// from this screen cannot approve a device that was not looked at.
fn device_lines(invitation_id: InvitationId, status: &PairStatusResult) -> Vec<Line> {
    if !matches!(status.status, PairStatus::AwaitingApproval { .. }) {
        return Vec::new();
    }
    let mut lines = vec![stdout_line!(
        "A device answered invitation {}.",
        invitation_id
    )];
    lines.extend(device_named(status));
    lines
}

impl Steps for Live<'_> {
    async fn issue_invitation(&mut self) -> Result<(InvitationId, u64)> {
        let issued = issue(&self.environment, &self.arguments, &self.build_id)
            .await
            .map_err(after_refused_issue)?;
        let ends = (
            issued.invited.invitation_id,
            issued.invited.expires_at_ms.get(),
        );
        self.invited = Some(issued);
        Ok(ends)
    }

    fn show_invitation(&mut self, invitation_id: InvitationId) -> Result<()> {
        match &self.invited {
            Some(issued) if issued.invited.invitation_id == invitation_id => {
                show_guided_invitation(&issued.invited, issued.first_owner)
            }
            _ => Err(CliError::Other(shown!(
                "invitation {} was not issued by this run",
                invitation_id
            ))),
        }
    }

    async fn status(&mut self, invitation_id: InvitationId) -> Result<Standing> {
        let result = self.read(invitation_id).await?;
        Ok(standing(invitation_id, &result))
    }

    fn show_device(&mut self, lines: &[Line]) -> Result<()> {
        lines.iter().try_for_each(|line| self.terminal.say(line))
    }

    async fn confirm(&mut self, invitation_id: InvitationId) -> Result<Confirmed> {
        match approve(
            self.paths,
            &PairInvitationArguments {
                invitation: invitation_id.to_string(),
                environment: None,
            },
            false,
            &self.build_id,
        )
        .await
        {
            Ok(()) => Ok(Confirmed::Paired),
            Err(error) if typed_value_was_wrong(&error) => Ok(Confirmed::WrongValue),
            Err(error) => Err(error),
        }
    }

    async fn withdraw(&mut self, invitation_id: InvitationId, deny: bool) -> Result<Standing> {
        let environment_id = self.environment.environment_id;
        let client = self.connection().await?;
        let withdrawn = plugin::performed_within(
            plugin::PERFORM_WITHIN,
            withdraw_invitation(client, environment_id, invitation_id, deny),
        )
        .await;
        let result = self.settle(withdrawn)?;
        Ok(standing(invitation_id, &result))
    }

    async fn earlier(&mut self) -> Result<Earlier> {
        let Some(left) = read_note(self.directory())? else {
            return Ok(Earlier::Nothing);
        };
        let read = self.read(left).await;
        earlier_of(left, read)
    }

    fn note(&mut self, invitation_id: InvitationId) -> Result<()> {
        write_note(self.directory(), invitation_id)
    }

    fn clear_note(&mut self, invitation_id: InvitationId) {
        remove_note_of(self.directory(), invitation_id);
    }

    fn renew(&mut self, because: &'static str) -> Result<bool> {
        let typed = self
            .terminal
            .ask(&stdout_line!("{}. Make a new invitation? [y/N] ", because))?;
        Ok(matches!(
            typed.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }

    fn reconnect(&mut self) {
        self.client = None;
    }

    fn tell(&mut self, line: &Line) -> Result<()> {
        self.terminal.say(line)
    }

    async fn pause(&mut self) {
        tokio::time::sleep(OWNER_DEVICE_POLL).await;
    }

    fn now_ms(&self) -> u64 {
        kr_ipc::now_ms().get()
    }
}

#[cfg(test)]
mod tests;
