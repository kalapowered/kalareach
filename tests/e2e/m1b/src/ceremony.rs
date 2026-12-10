//! The owner's side of pairing, as `kr pair` runs it.
//!
//! A host with no owner yet has its first owner confirmed at an interactive terminal outside every
//! session: the command issues the invitation at once, and to approve the device that answers it
//! the person types the verification value that device shows. So those two run on a terminal
//! window of their own. On a host that has an owner, the same commands wait for an owner device to
//! confirm and ask nothing of the terminal, so they run as plain commands while the device
//! answers.

use std::process::Output;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::LIVENESS;
use crate::host::Host;
use crate::run::output_within;
use crate::window::Window;

/// The prompt the approving ceremony asks at.
const APPROVE_PROMPT: &[u8] = b"Type the verification value the new device shows: ";

/// How one `kr pair` ended: its status and the document it printed.
#[derive(Clone, Debug)]
pub struct Answered {
    /// The command's exit status.
    pub exit: u32,
    /// What it printed with `--json`.
    pub document: Value,
}

impl Answered {
    /// The document, with the code and the QR text withheld, for a failure message.
    ///
    /// A code's last six characters and a direct QR's secret are an invitation's secret, and a
    /// failure message is written to the leg's log.
    #[must_use]
    pub fn withheld(&self) -> String {
        let mut shown = self.document.clone();
        for secret in ["code", "qr_text"] {
            if let Some(value) = shown.get_mut(secret) {
                *value = Value::String("(withheld)".to_owned());
            }
        }
        shown.to_string()
    }

    /// The code a refusal carries, when this is one.
    #[must_use]
    pub fn refusal(&self) -> Option<&str> {
        if self.document["ok"] == false {
            self.document["code"].as_str()
        } else {
            None
        }
    }
}

/// Issues an invitation at a terminal on a host with no owner. The command asks nothing there: it
/// issues the invitation at once and prints its document.
///
/// `arguments` follow `kr pair invite`.
///
/// # Panics
///
/// Panics when the command does not end within [`LIVENESS`], or it prints no document.
#[must_use]
pub fn issue_first(host: &Host<'_>, arguments: &[&str]) -> Answered {
    let mut command = vec!["pair", "invite"];
    command.extend_from_slice(arguments);
    command.push("--json");
    let mut window = open_at_terminal(host, "kr pair invite", &command);
    ended(&mut window, 0, "kr pair invite")
}

/// Approves the device that answered `invitation_id` at a terminal on a host with no owner,
/// typing the verification value that device shows.
///
/// # Panics
///
/// As [`issue_first`].
#[must_use]
pub fn approve_first(host: &Host<'_>, invitation_id: &str, verification_value: &str) -> Answered {
    let mut window = open_at_terminal(
        host,
        "kr pair confirm",
        &["pair", "confirm", invitation_id, "--json"],
    );
    let _ = window.wait_for(
        0,
        APPROVE_PROMPT,
        "the owner's ceremony asks at the terminal",
    );
    let mark = window.mark();
    let mut line = verification_value.as_bytes().to_vec();
    line.push(b'\r');
    window.type_text(&line);
    ended(&mut window, mark, "kr pair confirm")
}

/// Starts `kr pair invite` on a host that has an owner. It waits for an owner device to confirm;
/// [`finished`] collects it.
#[must_use]
pub fn issue_waiting(host: &Host<'_>, arguments: &[&str]) -> JoinHandle<Result<Output, String>> {
    let mut command = vec!["pair", "invite"];
    command.extend_from_slice(arguments);
    command.push("--json");
    let command = host.command(&command);
    std::thread::spawn(move || output_within(command, LIVENESS))
}

/// Starts `kr pair confirm` on a host that has an owner. It waits for an owner device to confirm;
/// [`finished`] collects it.
#[must_use]
pub fn approve_waiting(host: &Host<'_>, invitation_id: &str) -> JoinHandle<Result<Output, String>> {
    let command = host.command(&["pair", "confirm", invitation_id, "--json"]);
    std::thread::spawn(move || output_within(command, LIVENESS))
}

/// Collects a command started by [`issue_waiting`] or [`approve_waiting`].
///
/// # Panics
///
/// Panics when it did not end or printed no document.
#[must_use]
pub fn finished(waiting: JoinHandle<Result<Output, String>>, what: &str) -> Answered {
    let output = waiting
        .join()
        .unwrap_or_else(|_| panic!("{what}: the thread running it failed"))
        .unwrap_or_else(|error| panic!("{what}: {error}"));
    // What it printed is not repeated: it may carry an invitation's secret.
    let document = first_document(&output.stdout).unwrap_or_else(|| {
        panic!(
            "{what} printed no document ({} bytes) and said: {}",
            output.stdout.len(),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    Answered {
        exit: output
            .status
            .code()
            .and_then(|code| u32::try_from(code).ok())
            .unwrap_or(u32::MAX),
        document,
    }
}

/// Starts `kr` with `arguments` at a terminal window of its own, with what it prints withheld from
/// failure messages.
fn open_at_terminal(host: &Host<'_>, what: &str, arguments: &[&str]) -> Window {
    let run = host.run();
    Window::open(
        run,
        what,
        &run.binary("kr"),
        arguments,
        run.root(),
        &host.variables(),
    )
    .withholding_output()
}

/// How the command in `window` ended: its status and the first document it printed after `mark`.
fn ended(window: &mut Window, mark: usize, what: &str) -> Answered {
    let exit = window.exit_code(LIVENESS);
    let document = document_after(window, mark, what, "after the ceremony");
    Answered { exit, document }
}

/// The first JSON document the window is sent after `mark`, waited for.
///
/// A program that has ended has written everything it printed, but the thread that collects what
/// the window is sent may not have read it yet: the end of the program is not the end of what the
/// window holds. What is waited for is the document itself, which is whole only once its closing
/// brace has arrived.
///
/// # Panics
///
/// Panics with how much arrived when no document has arrived within [`LIVENESS`].
fn document_after(window: &Window, mark: usize, what: &str, when: &str) -> Value {
    let started = Instant::now();
    loop {
        let printed = window.collected().since(mark);
        if let Some(document) = first_document(&printed) {
            return document;
        }
        assert!(
            started.elapsed() < LIVENESS,
            "{what} printed no document {when} ({} bytes)",
            printed.len()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The first JSON document in what a command printed, wherever it starts.
///
/// A terminal carries the ceremony's own lines and the echo of what was typed before the
/// document, and turns every line ending into a carriage return and a line feed.
#[must_use]
pub fn first_document(printed: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(printed).replace('\r', "");
    let start = text.find('{')?;
    serde_json::Deserializer::from_str(&text[start..])
        .into_iter::<Value>()
        .next()?
        .ok()
}

/// Pairs `device` as the first owner of a host that has none, by direct QR over loopback: the
/// person issues the invitation and approves the device at the terminal, and the device redeems it
/// and connects with its paired proof.
///
/// # Panics
///
/// Panics when any step fails, naming it.
#[must_use]
pub fn pair_first_owner(
    host: &Host<'_>,
    device: &crate::device::Device,
    runtime: &tokio::runtime::Runtime,
) -> (crate::device::PairedHost, crate::device::Remote) {
    let invited = issue_first(host, &["--owner", "--direct"]);
    assert_eq!(
        invited.exit,
        0,
        "the owner invitation: {}",
        invited.withheld()
    );
    let candidate = runtime
        .block_on(device.redeem(invited.document["qr_text"].as_str().expect("a QR text")))
        .unwrap_or_else(|why| panic!("the redemption: {why}"));
    let approved = approve_first(
        host,
        invited.document["invitation_id"]
            .as_str()
            .expect("an invitation"),
        &candidate.verification_value,
    );
    assert_eq!(
        approved.exit, 0,
        "the owner approves: {}",
        approved.document
    );
    let paired = runtime
        .block_on(candidate.committed(LIVENESS))
        .unwrap_or_else(|why| panic!("the pairing: {why}"));
    let remote = runtime
        .block_on(device.connect(&paired))
        .unwrap_or_else(|why| panic!("the paired connection: {why}"));
    (paired, remote)
}

/// The prompt `kr share invite` asks at before it issues a share that carries a consequence or the
/// live screen.
const SHARE_PROMPT: &[u8] = b"Type share to issue this invitation: ";

/// Runs `kr share invite` at a terminal outside every session and types `typed` at its question.
///
/// `arguments` follow `kr share invite`. Returns what the command showed the person before it
/// asked, and how it ended.
///
/// # Panics
///
/// Panics when the command never asks, does not end within [`LIVENESS`], or prints no document.
#[must_use]
pub fn share_at_terminal(host: &Host<'_>, arguments: &[&str], typed: &[u8]) -> (String, Answered) {
    let run = host.run();
    let mut command = vec!["share", "invite"];
    command.extend_from_slice(arguments);
    command.push("--json");
    let mut window = Window::open(
        run,
        "kr share invite",
        &run.binary("kr"),
        &command,
        run.root(),
        &host.variables(),
    );
    let shown = window.wait_for(0, SHARE_PROMPT, "the share asks at the terminal");
    let shown = String::from_utf8_lossy(&shown).replace('\r', "");
    let mark = window.mark();
    let mut line = typed.to_vec();
    line.push(b'\r');
    window.type_text(&line);
    let exit = window.exit_code(LIVENESS);
    let document = document_after(&window, mark, "kr share invite", "after the question");
    (shown, Answered { exit, document })
}

/// Pairs `device` as a guest of `host` for `minutes`, by direct QR over loopback, on the
/// confirmation of the owner device `owner`, and connects it.
///
/// # Panics
///
/// Panics when any step fails, naming it.
#[must_use]
pub fn pair_guest(
    host: &Host<'_>,
    owner: &crate::device::Remote,
    device: &crate::device::Device,
    runtime: &tokio::runtime::Runtime,
    minutes: &str,
) -> (crate::device::PairedHost, crate::device::Remote) {
    let issuing = issue_waiting(host, &["--guest", minutes, "--direct"]);
    let _ = runtime
        .block_on(owner.confirm_pending(|_| true))
        .unwrap_or_else(|why| panic!("the owner device confirms issuing: {why}"));
    let issued = finished(issuing, "kr pair invite --guest");
    assert_eq!(
        issued.exit,
        0,
        "the guest invitation: {}",
        issued.withheld()
    );
    let candidate = runtime
        .block_on(device.redeem(issued.document["qr_text"].as_str().expect("a QR text")))
        .unwrap_or_else(|why| panic!("the guest's redemption: {why}"));
    let approving = approve_waiting(
        host,
        issued.document["invitation_id"]
            .as_str()
            .expect("an invitation"),
    );
    let _ = runtime
        .block_on(owner.confirm_pending(|_| true))
        .unwrap_or_else(|why| panic!("the owner device confirms the guest: {why}"));
    let approved = finished(approving, "kr pair confirm");
    assert_eq!(
        approved.exit, 0,
        "the owner approves: {}",
        approved.document
    );
    let paired = runtime
        .block_on(candidate.committed(LIVENESS))
        .unwrap_or_else(|why| panic!("the guest's pairing: {why}"));
    let remote = runtime
        .block_on(device.connect(&paired))
        .unwrap_or_else(|why| panic!("the guest's paired connection: {why}"));
    (paired, remote)
}

/// Starts `kr` with `arguments` and `--json` on a host that has an owner, and lets it wait for an
/// owner device; [`finished`] collects it.
#[must_use]
pub fn waiting(host: &Host<'_>, arguments: &[&str]) -> JoinHandle<Result<Output, String>> {
    let mut command = arguments.to_vec();
    command.push("--json");
    let command = host.command(&command);
    std::thread::spawn(move || output_within(command, LIVENESS))
}
