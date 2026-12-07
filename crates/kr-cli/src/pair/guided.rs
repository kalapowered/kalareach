//! `kr pair` with no word after it: the whole pairing in one process.
//!
//! One process issues the invitation as `kr pair invite --owner` does, reads `pair.status` until a
//! device waits for approval, shows what to compare, and approves it as `kr pair confirm` does. It
//! calls the functions of those subcommands, so the checks of the ceremony are theirs: the
//! terminal, the refusal inside a session, and what the person types to issue and to approve.
//! When an invitation ends without a pairing it asks whether to make a new one.
//!
//! It ends with 0 only after a confirmed pairing. A refusal by a guard keeps the exit code that
//! the plain subcommands give for it (6 without a terminal, 8 inside a session), a cancelled
//! pairing ends with 10, and an invitation that ended and was not renewed ends with 11.

use std::io::IsTerminal as _;

use kr_client::shown;
use kr_ipc::client::LocalClient;
use kr_ipc::paths::HostPaths;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::ids::{BuildId, InvitationId};
use kr_protocol::invitation::PairCancelParams;
use kr_protocol::method::Method;
use kr_protocol::pairing::{PairStatus, PairingConsumedReason};
use kr_protocol::preauth::{PairStatusParams, PairStatusResult};

use super::{
    OWNER_DEVICE_POLL, Terminal, approve, device_name, ended_because, issue, show_invitation,
};
use crate::bind;
use crate::cli::{PairInvitationArguments, PairInviteArguments};
use crate::error::{CliError, Result};
use crate::output::{self, Line};
use crate::report::Completion;
use crate::resolve;
use crate::stdout_line;

/// How long after an invitation's own expiry the host is given to say that it ended, in
/// milliseconds. An invitation that is still open then is withdrawn.
const ENDED_WITHIN_MS: u64 = 10_000;

/// Runs the guided pairing.
///
/// # Errors
///
/// Returns the refusal of a guard, the host's refusal, a transport failure, or the cancelled or
/// not renewed ending of the pairing.
pub async fn run(paths: &HostPaths, direct: bool, json: bool) -> Result<Completion> {
    if json {
        return Err(CliError::Usage(shown!(
            "kr pair guides the whole pairing and has no --json: use kr pair invite, kr pair \
             status and kr pair confirm, each with --json"
        )));
    }
    if !std::io::stdin().is_terminal() || !output::is_terminal() {
        return Err(CliError::Terminal(shown!(
            "kr pair guides the whole pairing at a terminal, and standard input or output here is \
             not one: run kr pair invite --owner, kr pair status <invitation> and kr pair confirm \
             <invitation> one at a time"
        )));
    }
    let build_id = crate::build_id();
    super::guard(
        &build_id,
        "the guided pairing is held at a terminal outside every session",
    )
    .await?;
    let environment = resolve::select(paths, None)?;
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
    };
    drive(&mut live).await?;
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

/// What the guided pairing asks of the host and of the person, one step at a time. Each step of the
/// pairing is the call that the plain subcommand of the same name makes.
trait Steps {
    /// `kr pair invite --owner`: asks for the owner's confirmation, issues the invitation and shows
    /// it. Returns its identifier and when it expires, in UTC milliseconds.
    async fn invite(&mut self) -> Result<(InvitationId, u64)>;
    /// The host's `pair.status` of an invitation.
    async fn status(&mut self, invitation_id: InvitationId) -> Result<Standing>;
    /// Shows the device that waits and the value to compare.
    fn show_device(&mut self, lines: &[Line]);
    /// `kr pair confirm`: takes the person's answers and approves the device.
    async fn confirm(&mut self, invitation_id: InvitationId) -> Result<()>;
    /// `kr pair cancel`: withdraws an invitation, and returns whether the host says it ended.
    async fn withdraw(&mut self, invitation_id: InvitationId) -> Result<bool>;
    /// Says why an invitation ended and asks whether to make a new one.
    fn renew(&mut self, because: &'static str) -> Result<bool>;
    /// Waits for one poll.
    async fn pause(&mut self);
    /// The time now, in UTC milliseconds.
    fn now_ms(&self) -> u64;
}

/// Runs the pairing to its end: `Ok` only after a confirmed pairing.
async fn drive(steps: &mut impl Steps) -> Result<()> {
    loop {
        let (invitation_id, expires_at_ms) = steps.invite().await?;
        let because = loop {
            match steps.status(invitation_id).await? {
                Standing::Waiting(lines) => {
                    steps.show_device(&lines);
                    steps.confirm(invitation_id).await?;
                    return Ok(());
                }
                Standing::Paired => return Ok(()),
                Standing::Ended(
                    reason @ (PairingConsumedReason::Cancelled | PairingConsumedReason::Denied),
                ) => {
                    return Err(CliError::PairingCancelled(shown!(
                        "{}, and nothing was paired",
                        ended_because(reason)
                    )));
                }
                Standing::Ended(reason) => break ended_because(reason),
                Standing::Open => {
                    if steps.now_ms() >= expires_at_ms.saturating_add(ENDED_WITHIN_MS) {
                        // The new invitation is issued only once the old one has ended.
                        if !steps.withdraw(invitation_id).await? {
                            return Err(CliError::Other(shown!(
                                "invitation {} did not end, so no new one was issued: withdraw \
                                 it with kr pair cancel {}",
                                invitation_id,
                                invitation_id
                            )));
                        }
                        break "the invitation ran out of time";
                    }
                    steps.pause().await;
                }
            }
        };
        if !steps.renew(because)? {
            return Err(CliError::PairingNotRenewed(shown!(
                "{}, and nothing was paired",
                because
            )));
        }
    }
}

/// The steps against the host, as the plain subcommands take them.
struct Live<'a> {
    paths: &'a HostPaths,
    build_id: BuildId,
    environment: resolve::KnownEnvironment,
    arguments: PairInviteArguments,
    /// The connection the status is read and an invitation withdrawn over, opened at the first need.
    client: Option<LocalClient>,
}

impl Live<'_> {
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
}

/// What the person is shown when a device waits.
fn device_lines(invitation_id: InvitationId, status: &PairStatusResult) -> Vec<Line> {
    let PairStatus::AwaitingApproval {
        verification_value, ..
    } = &status.status
    else {
        return Vec::new();
    };
    let mut lines = vec![stdout_line!(
        "A device answered invitation {}. Its verification value is {}.",
        invitation_id,
        crate::shown::verification_value(verification_value)
    )];
    if let Some(candidate) = status
        .owner
        .0
        .as_ref()
        .and_then(|view| view.candidate.0.as_ref())
    {
        lines.push(stdout_line!(
            "The device is {} ({}).",
            device_name(candidate),
            crate::shown::platform(candidate.platform)
        ));
    }
    lines.push(stdout_line!(
        "Check that the new device shows the same value."
    ));
    lines
}

impl Steps for Live<'_> {
    async fn invite(&mut self) -> Result<(InvitationId, u64)> {
        let invited = issue(&self.environment, &self.arguments, &self.build_id).await?;
        show_invitation(&invited, &self.arguments, &self.environment)?;
        Ok((invited.invitation_id, invited.expires_at_ms.get()))
    }

    async fn status(&mut self, invitation_id: InvitationId) -> Result<Standing> {
        let client = self.connection().await?;
        let status: PairStatusResult = bind::read(
            client,
            Method::PairStatus,
            &PairStatusParams { invitation_id },
        )
        .await?;
        Ok(match &status.status {
            PairStatus::AwaitingApproval { .. } => {
                Standing::Waiting(device_lines(invitation_id, &status))
            }
            PairStatus::Committed { .. } => Standing::Paired,
            PairStatus::Consumed { reason } => Standing::Ended(*reason),
            PairStatus::Open { .. } | PairStatus::Locked { .. } => Standing::Open,
        })
    }

    fn show_device(&mut self, lines: &[Line]) {
        output::lines(lines);
    }

    async fn confirm(&mut self, invitation_id: InvitationId) -> Result<()> {
        approve(
            self.paths,
            &PairInvitationArguments {
                invitation: invitation_id.to_string(),
                environment: None,
            },
            false,
            &self.build_id,
        )
        .await
    }

    async fn withdraw(&mut self, invitation_id: InvitationId) -> Result<bool> {
        let target = ActionTarget::environment(self.environment.environment_id);
        let client = self.connection().await?;
        let result: PairStatusResult = bind::mutate(
            client,
            Method::PairCancel,
            target,
            &PairCancelParams {
                invitation_id,
                deny: false,
            },
        )
        .await?;
        Ok(matches!(result.status, PairStatus::Consumed { .. }))
    }

    fn renew(&mut self, because: &'static str) -> Result<bool> {
        let mut terminal = Terminal::open()?;
        let typed = terminal.ask(&stdout_line!("{}. Make a new invitation? [y/N] ", because))?;
        Ok(matches!(
            typed.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }

    async fn pause(&mut self) {
        tokio::time::sleep(OWNER_DEVICE_POLL).await;
    }

    fn now_ms(&self) -> u64 {
        kr_ipc::now_ms().get()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// One thing the pairing did at the host or at the person.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Call {
        Invite(InvitationId),
        Status(InvitationId),
        Show,
        Confirm(InvitationId),
        Withdraw(InvitationId),
        Ask,
    }

    /// The host and the person, played by one stand-in that keeps what reached it. An invitation's
    /// five minutes are not waited for: the clock moves by one poll at each pause.
    struct Recorded {
        calls: Vec<Call>,
        /// What the host says of each invitation, in the order it is read. Open when it runs out.
        script: VecDeque<Standing>,
        /// The invitations the host holds open.
        live: Vec<InvitationId>,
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
            script: script.into(),
            live: Vec::new(),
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
                .filter(|call| matches!(call, Call::Invite(_)))
                .count()
        }
    }

    impl Steps for Recorded {
        async fn invite(&mut self) -> Result<(InvitationId, u64)> {
            let invitation = InvitationId::new(kr_ipc::new_uuid());
            self.issued_while_one_was_live |= !self.live.is_empty();
            self.live.push(invitation);
            self.issued.push(invitation);
            self.calls.push(Call::Invite(invitation));
            Ok((invitation, self.now + 300_000))
        }

        async fn status(&mut self, invitation_id: InvitationId) -> Result<Standing> {
            self.calls.push(Call::Status(invitation_id));
            let standing = self.script.pop_front().unwrap_or(Standing::Open);
            match &standing {
                Standing::Waiting(_) => self.waiting = Some(invitation_id),
                Standing::Ended(_) => self.live.retain(|held| *held != invitation_id),
                Standing::Open | Standing::Paired => {}
            }
            Ok(standing)
        }

        fn show_device(&mut self, _lines: &[Line]) {
            self.calls.push(Call::Show);
        }

        async fn confirm(&mut self, invitation_id: InvitationId) -> Result<()> {
            self.calls.push(Call::Confirm(invitation_id));
            if self.waiting != Some(invitation_id) {
                self.confirmed_with_no_device = true;
                return Err(CliError::Other(shown!("no device waits")));
            }
            self.live.retain(|held| *held != invitation_id);
            Ok(())
        }

        async fn withdraw(&mut self, invitation_id: InvitationId) -> Result<bool> {
            self.calls.push(Call::Withdraw(invitation_id));
            self.live.retain(|held| *held != invitation_id);
            Ok(true)
        }

        fn renew(&mut self, _because: &'static str) -> Result<bool> {
            self.calls.push(Call::Ask);
            Ok(self.renewals.pop_front().unwrap_or(false))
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

    fn position(host: &Recorded, wanted: &Call) -> usize {
        host.calls
            .iter()
            .position(|call| call == wanted)
            .unwrap_or_else(|| panic!("{wanted:?} did not happen: {:?}", host.calls))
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
        drive(&mut host).await.expect("paired");
        assert_eq!(host.confirms(), host.issued, "{:?}", host.calls);
        assert!(!host.confirmed_with_no_device, "{:?}", host.calls);
        assert!(
            position(&host, &Call::Show) < position(&host, &Call::Confirm(host.issued[0])),
            "{:?}",
            host.calls
        );
    }

    /// An invitation that expired is never confirmed, and when the person does not ask for a new
    /// one the pairing ends with the code of a pairing that was not renewed.
    #[tokio::test]
    async fn an_expired_invitation_is_not_confirmed() {
        let mut host = recorded(
            vec![
                Standing::Open,
                Standing::Ended(PairingConsumedReason::Expired),
            ],
            vec![false],
        );
        let error = drive(&mut host).await.expect_err("not paired");
        assert_eq!(error.exit_code(), 11, "{error:?}");
        assert!(host.confirms().is_empty(), "{:?}", host.calls);
        assert!(!host.confirmed_with_no_device, "{:?}", host.calls);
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
        drive(&mut host).await.expect("paired");
        assert_eq!(host.issued.len(), 2, "{:?}", host.calls);
        assert_eq!(host.confirms(), vec![host.issued[1]], "{:?}", host.calls);
        assert!(!host.confirmed_with_no_device, "{:?}", host.calls);
        assert!(
            position(&host, &Call::Ask) < position(&host, &Call::Invite(host.issued[1])),
            "{:?}",
            host.calls
        );
    }

    /// A new invitation is issued only after the old one has ended: one the host still holds open
    /// past its expiry is withdrawn first.
    #[tokio::test]
    async fn a_new_invitation_waits_for_the_old_one_to_end() {
        // The host never says that the first invitation ended: it stays open past its expiry.
        let mut host = recorded(vec![], vec![true, false]);
        let error = drive(&mut host).await.expect_err("the second one ends too");
        assert_eq!(error.exit_code(), 11, "{error:?}");
        assert_eq!(host.issued.len(), 2, "{:?}", host.calls);
        assert!(
            !host.issued_while_one_was_live,
            "an invitation was open when the next was issued: {:?}",
            host.calls
        );
        assert!(
            position(&host, &Call::Withdraw(host.issued[0]))
                < position(&host, &Call::Invite(host.issued[1])),
            "{:?}",
            host.calls
        );
        assert!(host.confirms().is_empty(), "{:?}", host.calls);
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
            let error = drive(&mut host).await.expect_err("cancelled");
            assert_eq!(error.exit_code(), 10, "{error:?}");
            assert!(host.confirms().is_empty(), "{:?}", host.calls);
            assert!(!host.calls.contains(&Call::Ask), "{:?}", host.calls);
            assert_eq!(host.issuing(), 1, "{:?}", host.calls);
        }
    }
}
