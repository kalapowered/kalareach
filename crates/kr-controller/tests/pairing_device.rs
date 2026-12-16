//! The host a phone pairs with on a simulator or an emulator: it issues the invitations the phone
//! scans, reads what the phone redeemed and approves it, asks for the confirmations the phone
//! answers and reads the host's own record of each answer.
//!
//! This is the machine side of a device run, not a test of the product by itself: a script starts
//! it (`scripts/e2e-pairing-device.sh`) beside the installed application, so it is ignored in an
//! ordinary run. Both daemons are real, on the loopback interface: one the phone is paired with and a
//! second one it is paired with later. The phone's side is the
//! installed application, driven through its own screens by the platform's UI automation; this suite
//! never sees the phone except through what the host records.
//!
//! The script and this suite talk through files in `KR_HARNESS_DIR`, on the internal disk (a file
//! holds an invitation's secret, so it is written for its owner alone). The suite works through the
//! phases the script asks for, each started by a `go-<phase>` file, in any order and any number of
//! times, and ends when `finish` appears, which also ends the waits of a phase that have a limit
//! (for the phone, the script or the host itself), between one request and the next. Every phase
//! says when it is done with `done-<phase>`.
//!
//! | Phase | The script's file | The suite writes |
//! | --- | --- | --- |
//! | `control` | `go-control`, then `control-done` | `control.png`: a direct invitation's QR with one bit of its secret flipped; `control-result.txt`: whether the host locked a candidate |
//! | `direct` | `go-direct`, then `approve` | `direct.png`: the invitation's QR; `host-value.txt`: the value the host shows once a candidate redeemed; `paired.txt` once approved |
//! | `code` | `go-code`, then `code-done` | `code.png`: a code QR naming another service, which is a listener this suite owns; `connections.txt`: how many connections that listener has taken |
//! | `confirm` | `go-confirm`, then `confirm-cancelled`, then `confirm-go` | `challenge.txt` once the host asks; `challenge-open.txt` once the cancelled prompt left it unanswered; `confirm-result.txt` with the record of the phone's answer |
//! | `device` | `go-device` | `device-value.txt`: the value of a second device the host asks the phone to confirm; `device-result.txt` once the phone's answer paired it |
//! | `seed` | `go-seed` | the host's attention store given an approval, a failed command and a completed turn, and a question asked by a program whose label imitates its verified identity; `seed-result.txt` says which session they are in |
//! | `down` | `go-down` | the host ends, and says so with `done-down`; the phone reaches nothing until `up`. It can be asked again: the suite takes `go-down` away when it is done, and the script takes `done-down` away before it asks |
//! | `up` | `go-up` | the host starts again on the same address, with every record it kept, and says so with `done-up`; asked again as `down` is |
//! | `sent` | `go-sent`, then `go-counted` (and `go-release` between them in the reconnection leg) | `sent-first.txt` once the agent in the session was sent the draft the phone wrote (`DRAFT`); `released.txt` in the reconnection leg once the script asked for the agent's answer to be released; `sent-result.txt`, how many times it was, once the script has seen the phone itself say the send is applied and asks for the count |
//! | `handover` | `go-handover` | a session shared with a second device is to be handed to a third: `handover-asked.txt` once the host asks, `handover-result.txt` with the record of the phone's answer and who holds the session after the transfer |
//! | `second` | `go-second`, then `second-approve` | the second host, a daemon of its own that the phone reaches at its own address, issues a guest invitation: `second-environment.txt`, its environment; `second.png`, the invitation's QR; `second-value.txt`, the value that host shows once a candidate redeemed; `second-paired.txt` once approved |
//! | `bound` | `go-bound` | once the second host is serving a connection of the phone, its owner bounds how long personal remote access stands without its authority feed, which no feed has been reached for, so the bound has lapsed as it is chosen: `bound-result.txt` holds how many connections of the phone the host was serving at the choice (all the host keeps of the phone), and, as a control beside the phone's own screen, what that host answers another guest of its, paired as the phone is: the inbox read before the choice (served, empty), and after it what it answers the host's identity, the opening of the connection and the inbox read, in the order a phone's connection makes them (each is refused alike, with the lapsed words) |
//!
//!
//! With `KR_PAIRING_LEG=sessions` the host is the one the phone's sessions leg drives (`scripts/e2e-pairing-device.sh`):
//! the first host holds two sessions (numbered 1 and 2) and the second holds one (numbered 1), each with an agent,
//! and the second host pairs the phone as an owner device, so that the phone can read its session. `files` starts the
//! same hosts for the leg in which the phone picks a picture and a file in a session of the first host. Four more
//! phases answer those legs' steps, each asked for by `want-<phase>.txt` and then `go-<phase>`, and each can be
//! asked again. No other leg runs them.
//! With `KR_PAIRING_LEG=reconnect` the host is the sessions leg's, and the agent in the first host's first session
//! holds its answer to the draft until the script asks for it to be released (`go-release`), so that the script can
//! see the phone say nothing was applied while the host has not answered.
//!
//! | Phase | What the script asks | The suite writes |
//! | --- | --- | --- |
//! | `listed` | `want-listed.txt` names a host (`1` or `2`) | `listed-<host>.txt`: the display numbers of the sessions that host lists to its own owner |
//! | `received` | `want-received.txt` names a host and a session (`1:1`, `1:2`, `2:1`), or those and `line` | `received-<host>-<session>.txt`: how many prompts each of the three agents was sent, and the text the named one was last sent; with `line`, `screen-<host>-<session>.txt`: how many lines of each session's screen hold the typed line |
//! | `chosen` | `want-chosen.txt` names a host | `chosen-<host>.txt`: how many connections of the phone each host is serving |
//! | `uploaded` | `want-uploaded.txt` names the first host (`1`) | `uploaded-1.txt`: one line for each file the phone sent that host (`upload`: its name, size, the digest the host verified and the one the phone declared, media type, state, the session it belongs to and, last, its transfer identifier as `id=`) and one for each file the host's drafts of the phone hold (`draft`: the session the draft is for, the draft's state, the file's name, the binding's state and, last, the identifier of the upload it holds as `id=`), each read from the host's own transfer journal; the leg's script compares them with the file it made and finds a file's draft by that identifier |
//!
//! With `KR_PAIRING_LEG=images` the host is the sessions leg's, and one more phase answers that leg's steps
//! (`scripts/e2e-pairing-device.sh`). The phone lists the pictures sent in the first host's first session,
//! so the host holds five files there, each sent in a prompt that carried it: one good picture, and four
//! whose thumbnails the host's journal holds in a form the phone must not draw (not a picture, a picture
//! whose header names another size than the host claims, a picture over the byte limit of a thumbnail,
//! and a picture whose last half is missing).
//! The bad thumbnails are written into this suite's own journal, which no phone or daemon reaches but
//! through its reads. The agent of that session also says one message that holds a link. The phase is
//! asked for by `want-pictures.txt` and then `go-pictures`, and can be asked again.
//!
//! | Phase | What the script asks | The suite writes |
//! | --- | --- | --- |
//! | `pictures` | `want-pictures.txt` is `seed`, `listed` or `link` | `seed`: `pictures-seed.txt`, the file names the host was given and the link its agent said; `listed`: `pictures-listed.txt`, the file names the host lists for the session to a second owner device of its own, how many it presented as images and how many hold a thumbnail; `link`: `pictures-link.txt`, how many connections the link's service has taken |
//!
//! `KR_HARNESS_PEER` is the name the phone reaches this machine by: `127.0.0.1` for a simulator,
//! which shares the machine's network, and `10.0.2.2` for an emulator. `KR_HARNESS_SERVICE_PEER` is
//! the name it reaches the other service of the `code` phase by, which is `KR_HARNESS_PEER` unless
//! the script gives that port another way in (an emulator's own loopback interface, through a
//! tunnel); `ready.json` says the port. `KR_HARNESS_SECONDS` bounds the whole run. It is for the machines a simulator or an emulator runs on, which are Unix. No
//! test here calls a live service.

#![cfg(unix)]

mod net_support;

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use image::{GrayImage, ImageFormat};
use kr_crypto::keys::DeviceKeys;
use kr_ipc::client::LocalClient;
use kr_pairing::grants::{DEFAULT_GUEST_PAIRING_MS, guest_grant, personal_owner_grant};
use kr_protocol::attention::{AttentionReadParams, AttentionReadResult, AttentionSource};
use kr_protocol::confirmation::{ConfirmationSubject, TransferControlSubject};
use kr_protocol::grant::HistoryScope;
use kr_protocol::hostinfo::HostInfoResult;
use kr_protocol::ids::{
    ActionId, ActorId, AgentBindingRevision, ApplicationInstanceId, ConfirmationId, DeviceId,
    EnvironmentId, InvitationId, SessionId, TransferId,
};
use kr_protocol::invitation::{
    InviteEntry, InviteGrantKind, InviteMode, InviteModeKind, PairConfirmParams, PairConfirmResult,
    PairInviteParams, PairInviteResult,
};
use kr_protocol::method::Method;
use kr_protocol::pairing::{
    CodeQrPayload, NetworkHint, ProposedGrant, QrPayload, RendezvousOrigin,
    group_verification_value,
};
use kr_protocol::privacy::{PrivacyReport, PrivacyStatusParams};
use kr_protocol::scalars::{
    Bytes, CanonicalSet, Digest256, DurationMs, Nullable, SecretBytes32, U64,
};
use kr_protocol::session::{
    SessionListParams, SessionListResult, SessionOpenParams, SessionOpenResult,
};
use kr_protocol::sharing::{
    GrantTransferParams, GrantTransferResult, OfflineValidityPolicy, SessionRole,
    SessionScreenPreviewParams, SessionScreenPreviewResult,
};
use kr_protocol::transfer::{
    AgentDraftAddAttachmentParams, AttachmentContribution, AttachmentPreview, ChunkDescriptor,
    DraftCreateParams, InsertionMethod, PreviewFormat, SessionImagesParams, UploadBeginParams,
    UploadChunkParams, UploadFinishParams,
};
use net_support::pairing::{self as calls, Signer};
use net_support::worker::{Adopted, HeldUpstream, Upstream, Worker};
use net_support::{
    Device, Host, Stopped, connect, holds, on_the_session, pair_with, recipient, shared_as,
};

/// How long the script is given to take each step the suite waits for.
const STEP: Duration = Duration::from_secs(300);

/// The smallest side of a QR picture, in pixels: a poster in the emulator's scene and a photo in the
/// simulator's library are read at their own resolution.
const PICTURE: u32 = 1024;

/// The text the phone's person writes as a draft in the session, which the agent there is later sent.
const DRAFT: &str = "Check the release notes before tagging";

/// The line the phone's person types into the terminal view of the first host's second session. That
/// session's program is `cat`, which writes back each line it reads.
const LINE_FIRST: &str = "hello from the phone on the first host";

/// The fixture's code invitation, whose code a phone's scanner reads. Only its origin is replaced.
const FIXTURES: &str = include_str!("../../../fixtures/pairing/codes.json");

/// Waits until `file` exists, or `within` passes, or the script says the run is finished.
async fn appears(file: &Path, within: Duration) -> bool {
    let finish = file.parent().map(|directory| directory.join("finish"));
    let end = Instant::now() + within;
    while !file.exists() {
        if Instant::now() >= end || finish.as_ref().is_some_and(|finish| finish.exists()) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    true
}

/// An invitation's text and its secret in the forms a log could print them in, one to a line: what
/// no log of a phone may hold. The script searches the phone's logs for every line.
fn secret_forms(text: &str, secret: &[u8; 32]) -> String {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use std::fmt::Write as _;

    let mut hex = String::new();
    for byte in secret {
        let _ = write!(hex, "{byte:02x}");
    }
    format!(
        "{text}\n{hex}\n{}\n{}\n",
        URL_SAFE_NO_PAD.encode(secret),
        STANDARD.encode(secret)
    )
}

/// A code invitation's text and the code's secret half in the forms a log could print them in, one to
/// a line: the code is ten characters, the first four of which name the invitation and are not secret.
fn code_forms(text: &str, code: &str) -> String {
    let secret = &code[5..];
    format!(
        "{text}\n{code}\n{}\n{secret}\n{}\n",
        code.replace('-', ""),
        secret.replace('-', "")
    )
}

/// Writes `bytes` to `file` where only this user can read it, whole: the script reads a file the
/// moment it appears, so it appears only when it is complete.
fn write_private(file: &Path, bytes: &[u8]) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let staging = file.with_extension("partial");
    let mut open = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&staging)
        .expect("a file in the harness directory");
    open.write_all(bytes).expect("the file is written");
    std::fs::rename(&staging, file).expect("the file is put in place");
}

/// A QR code of `text` as a picture: low error correction and a quiet zone of four modules, which is
/// what the host's own terminal drawing makes, at a scale that gives it at least [`PICTURE`] pixels.
fn qr_picture(text: &str) -> Vec<u8> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low)
        .expect("a payload that fits a QR code");
    let border = 4;
    let modules = code.size() + 2 * border;
    let scale = u32::try_from(modules)
        .map(|modules| PICTURE.div_ceil(modules))
        .expect("a small code");
    let edge = u32::try_from(modules).expect("a small code") * scale;
    let mut picture = GrayImage::from_pixel(edge, edge, image::Luma([255]));
    for y in 0..code.size() {
        for x in 0..code.size() {
            if !code.get_module(x, y) {
                continue;
            }
            let (left, top) = (
                u32::try_from(x + border).expect("inside") * scale,
                u32::try_from(y + border).expect("inside") * scale,
            );
            for dy in 0..scale {
                for dx in 0..scale {
                    picture.put_pixel(left + dx, top + dy, image::Luma([0]));
                }
            }
        }
    }
    let mut out = Cursor::new(Vec::new());
    picture
        .write_to(&mut out, ImageFormat::Png)
        .expect("a picture");
    out.into_inner()
}

/// A direct invitation's payload, with the host reachable at `peer`: the port the host bound, on the
/// name the phone reaches this machine by. The hint is only where to dial; the host's endpoint
/// identity is what authenticates it.
fn payload_for(invited: &PairInviteResult, peer: &str) -> kr_protocol::pairing::DirectQrPayload {
    let mut payload = calls::direct_payload(invited);
    let port = payload
        .network_config
        .direct_addresses
        .first()
        .and_then(|hint| hint.as_str().rsplit_once(':'))
        .map(|(_, port)| port.to_owned())
        .expect("the host names an address to dial");
    payload.network_config.direct_addresses =
        vec![NetworkHint::new(format!("{peer}:{port}")).expect("an address that is a hint")];
    payload
}

fn text_of(payload: kr_protocol::pairing::DirectQrPayload) -> String {
    QrPayload::Direct(Box::new(payload))
        .to_text()
        .expect("a payload that is text")
        .to_string()
}

/// KR-REQ-10.38: the pictures of the fixtures' two QR codes are committed beside them
/// (`fixtures/pairing/qr-*.png`), drawn as the host's own terminal drawing draws a code: low error
/// correction and a quiet zone of four modules. The phones' decoders read these pictures in their
/// own tests (Vision on a Mac, ZXing on a JVM) and must give back the fixtures' text, which makes
/// them the decoders' check against what a host shows. Set `KR_WRITE_FIXTURES=1` to draw them again.
#[test]
fn the_committed_qr_pictures_are_the_fixtures_drawn_the_way_the_host_draws_them() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/pairing");
    let texts: serde_json::Value = serde_json::from_str(FIXTURES).expect("the fixtures");
    for mode in ["code", "direct"] {
        let text = texts["qr"][mode]["text"]
            .as_str()
            .expect("the fixture text");
        let drawn = qr_picture(text);
        let file = fixtures.join(format!("qr-{mode}.png"));
        if std::env::var_os("KR_WRITE_FIXTURES").is_some() {
            std::fs::write(&file, &drawn).expect("the picture is written");
        }
        let committed =
            image::load_from_memory(&std::fs::read(&file).expect("a committed picture"))
                .expect("a picture")
                .to_luma8();
        let now = image::load_from_memory(&drawn)
            .expect("a picture")
            .to_luma8();
        assert_eq!(committed.dimensions(), now.dimensions(), "{mode}");
        assert!(
            committed.as_raw() == now.as_raw(),
            "the {mode} picture is not what the fixture draws; set KR_WRITE_FIXTURES=1 to draw it again"
        );
    }
}

/// The files an invitation the phone scans is answered through, besides its picture.
struct Answers {
    /// Where the host says the value it shows once the phone redeemed the invitation.
    value: &'static str,
    /// What the script writes when the value matched on the phone.
    approve: &'static str,
    /// What the host writes once it approved the phone.
    paired: &'static str,
}

/// The first host's invitation.
const FIRST: Answers = Answers {
    value: "host-value.txt",
    approve: "approve",
    paired: "paired.txt",
};

/// The second host's invitation.
const SECOND: Answers = Answers {
    value: "second-value.txt",
    approve: "second-approve",
    paired: "second-paired.txt",
};

/// What a read is answered with: that it is served, or the code and the words the host refuses it
/// with.
fn served_or_refused<T>(read: Result<T, kr_client::ClientError>) -> String {
    match read {
        Ok(_) => "served".to_owned(),
        Err(kr_client::ClientError::Host(refusal)) => {
            format!("refused {:?}: {}", refusal.code, refusal.message)
        }
        Err(other) => format!("failed {other}"),
    }
}

/// What `session` is answered when it reads the inbox: how many items it is served, or the code and
/// the words the host refuses it with.
async fn inbox_answer(session: &kr_client::session::Session) -> String {
    let read: Result<AttentionReadResult, kr_client::ClientError> = session
        .read(
            Method::AttentionRead,
            &AttentionReadParams {
                session_id: Nullable::null(),
                include_acknowledged: false,
                max_items: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await;
    match read {
        Ok(page) => format!("served items={}", page.items.len()),
        refused => served_or_refused(refused),
    }
}

/// What `session` is answered by the two reads a phone makes of a host first, as the application's
/// connection makes them: who the host is, and the opening of the connection for the host.
async fn opening_answers(session: &kr_client::session::Session) -> (String, String) {
    let info: Result<HostInfoResult, kr_client::ClientError> =
        session.read(Method::HostInfo, &()).await;
    let opened: Result<SessionOpenResult, kr_client::ClientError> = session
        .read(
            Method::SessionOpen,
            &SessionOpenParams {
                session_id: Nullable::null(),
                grant_id: Nullable::null(),
            },
        )
        .await;
    (served_or_refused(info), served_or_refused(opened))
}

/// The daemon a phone is paired with and the owner the run bootstraps it with, and a second daemon.
struct Run {
    directory: PathBuf,
    peer: String,
    /// The name the phone reaches the other service of the `code` phase by.
    service_peer: String,
    owner: DeviceKeys,
    /// The port the daemon's endpoint listens on, which its next start listens on again, since a
    /// phone's record of the host names it.
    port: std::sync::atomic::AtomicU16,
    environment: EnvironmentId,
    /// The sessions' workers, which outlive a daemon that ends.
    workers: Vec<Worker>,
    /// What the agent in the first session was sent.
    upstream: Arc<dyn Prompted>,
    /// That agent's answers, in the reconnection leg, where it holds them until the script asks.
    held: Option<Arc<HeldUpstream>>,
    /// The device the second host made of the phone, once it approved it.
    phone_of_second: std::sync::Mutex<Option<DeviceId>>,
    // Declared last: the directory is removed after every field above has let go of its files.
    /// The daemon, while it runs: a phase that ends it takes it, and a phase that starts it again
    /// puts the new one here.
    host: tokio::sync::RwLock<Option<Host>>,
    /// What the daemon left when it ended, for the one that starts on its records.
    stopped: std::sync::Mutex<Option<Stopped>>,
    /// The second host: a daemon of its own that holds no session (one, in the sessions leg).
    second_host: Box<Adopted>,
    /// What the sessions leg adds; none in any other leg.
    sessions: Option<SessionsLeg>,
    /// What the images leg adds to the sessions leg; none in any other leg.
    pictures: Option<PicturesLeg>,
}

/// What the images leg adds to the sessions leg: the agent in the first host's first session, whose
/// history the message with a link is put into.
struct PicturesLeg {
    agent: ApplicationInstanceId,
}

/// An agent's record of the prompts it was sent, whether it answers each at once or holds its answer.
trait Prompted: Send + Sync {
    fn prompts(&self) -> Vec<String>;
}

impl Prompted for Upstream {
    fn prompts(&self) -> Vec<String> {
        Upstream::prompts(self)
    }
}

impl Prompted for HeldUpstream {
    fn prompts(&self) -> Vec<String> {
        HeldUpstream::prompts(self)
    }
}

/// What the sessions leg adds to a run: the first host holds two sessions (numbered 1 and 2) and the
/// second holds one (numbered 1), and an agent in each takes the prompts the phone sends.
struct SessionsLeg {
    /// What the agent in the first host's second session was sent.
    first_second: Arc<Upstream>,
    /// What the agent in the second host's session was sent.
    second_first: Arc<Upstream>,
    /// The device the first host made of the phone, once it approved it.
    phone_of_first: std::sync::Mutex<Option<DeviceId>>,
}

/// How many lines of the screen `worker`'s session shows hold `text`, read as the host's own owner
/// reads the screen a share would show.
async fn lines_holding(worker: &Worker, text: &str) -> usize {
    let mut client = worker.client().await;
    let preview: SessionScreenPreviewResult = client
        .request(
            Method::SessionScreenPreview,
            &SessionScreenPreviewParams {
                session_id: worker.session_id,
                history: HistoryScope {
                    lower_bound_ms: Nullable::null(),
                    include_live_screen: true,
                    named_questions: CanonicalSet::new(),
                    named_approvals: CanonicalSet::new(),
                },
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the preview is answered")
        .to_typed()
        .expect("decodes");
    preview.screen.0.map_or(0, |screen| {
        screen
            .lines
            .iter()
            .filter(|line| line.contains(text))
            .count()
    })
}

/// The file names of the images leg: the good picture, and the four files whose thumbnails the
/// phone must not draw. Each is sent to the first host's first session in a prompt of its own.
const PICTURE_GOOD: &str = "sunrise.png";
const PICTURE_NOT_A_PICTURE: &str = "notpng.png";
const PICTURE_OTHER_SIZE: &str = "wrongsize.png";
const PICTURE_OVER_THE_LIMIT: &str = "toolarge.png";
const PICTURE_CUT_SHORT: &str = "cut.png";

/// The words of the link in the message the agent of the images leg says.
const LINK_WORDS: &str = "the release guide";

/// `picture` as the bytes of a PNG file.
fn png_of(picture: image::DynamicImage) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    picture
        .write_to(&mut out, ImageFormat::Png)
        .expect("a picture");
    out.into_inner()
}

/// A PNG of `width` by `height` pixels that shades from one corner to the opposite one.
fn gradient_png(width: u32, height: u32) -> Vec<u8> {
    let mut picture = image::RgbaImage::new(width, height);
    for (x, y, pixel) in picture.enumerate_pixels_mut() {
        let across = u8::try_from(x * 255 / width).unwrap_or(u8::MAX);
        let down = u8::try_from(y * 255 / height).unwrap_or(u8::MAX);
        *pixel = image::Rgba([across, down, 255 - across / 2, 255]);
    }
    png_of(image::DynamicImage::ImageRgba8(picture))
}

/// A PNG of `edge` by `edge` pixels that does not compress: its bytes are the same on every run, and
/// a picture of 200 pixels to a side is far over the 48 KiB a thumbnail may have.
fn noise_png(edge: u32) -> Vec<u8> {
    let mut state: u32 = 0x9e37_79b9;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        u8::try_from(state & 0xff).unwrap_or(0)
    };
    let mut picture = image::RgbImage::new(edge, edge);
    for pixel in picture.pixels_mut() {
        *pixel = image::Rgb([next(), next(), next()]);
    }
    png_of(image::DynamicImage::ImageRgb8(picture))
}

/// The preview a host's journal holds for a file whose thumbnail is `thumbnail` and which claims to
/// be `width` by `height` pixels.
fn preview_of(thumbnail: Vec<u8>, width: u64, height: u64) -> Vec<u8> {
    kr_cbor::to_canonical_vec(&AttachmentPreview {
        source_format: PreviewFormat::Png,
        source_width: U64::new(width),
        source_height: U64::new(height),
        width: U64::new(width),
        height: U64::new(height),
        thumbnail: Bytes::new(thumbnail),
    })
    .expect("a preview encodes")
}

impl Run {
    /// The daemon, which a phase that runs while it is down finds missing.
    async fn host(&self) -> tokio::sync::RwLockReadGuard<'_, Host> {
        tokio::sync::RwLockReadGuard::map(self.host.read().await, |held| {
            held.as_ref().expect("the daemon is running")
        })
    }

    fn say(&self, file: &str, text: &str) {
        write_private(&self.directory.join(file), text.as_bytes());
    }

    /// Whether a wait that began so as to end by `end` goes on. Every wait of this file's phases that
    /// has a limit stops at it and when the script has said the run is finished, so that a failed run
    /// ends this suite at once, with its daemons stopped and their trees removed, and not when the
    /// limit passes. A request already made is not cut short, and the shared pairing and dialling
    /// helpers of the integration suites keep limits of their own.
    fn waiting(&self, end: Instant) -> bool {
        Instant::now() < end && !self.directory.join("finish").exists()
    }

    /// Issues a direct invitation for a personal owner, which the owner confirms here.
    async fn invite(&self, client: &mut LocalClient) -> PairInviteResult {
        let signer = Signer::OwnerDevice(&self.owner);
        calls::invite_direct(
            self.environment,
            client,
            InviteGrantKind::PersonalOwner,
            &personal_owner_grant(),
            &signer,
        )
        .await
        .expect("a direct invitation")
    }

    /// Waits for the candidate of `invitation` to bind and says its value, or says nothing once the
    /// wait's limit has passed or the script has said the run is finished.
    async fn candidate_value(
        &self,
        client: &mut LocalClient,
        invitation: InvitationId,
    ) -> Option<String> {
        let end = Instant::now() + STEP;
        while self.waiting(end) {
            let status = calls::owner_status(client, invitation)
                .await
                .expect("the invitation's status");
            if let Some(candidate) = status.owner.0.and_then(|view| view.candidate.0) {
                return Some(group_verification_value(&candidate.verification_value));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        None
    }

    /// Waits for the host to hold an answer to `confirmation`, and says its record, or says nothing
    /// once the wait's limit has passed or the script has said the run is finished.
    async fn answered(&self, confirmation: ConfirmationId) -> Option<String> {
        let end = Instant::now() + STEP;
        while self.waiting(end) {
            if let Some(record) = self
                .host()
                .await
                .network()
                .pairing()
                .rows()
                .acceptance(confirmation)
                .expect("readable")
            {
                return Some(format!(
                    "channel={} consumed={}",
                    record.channel,
                    record.consumed_at_ms.is_some()
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        None
    }

    /// Whether the host still lists `confirmation` as waiting for an answer.
    async fn unanswered(&self, client: &mut LocalClient, confirmation: ConfirmationId) -> bool {
        let pending = calls::pending(client)
            .await
            .expect("the owner's pending list");
        pending
            .pending
            .iter()
            .any(|each| each.request.confirmation_id == confirmation && !each.answered)
    }

    /// A direct invitation whose secret has one bit flipped: nothing a host holds opens it. It is
    /// offered as `<name>.png`, and its text, for a phase that pastes it, is the first line of
    /// `secrets-<name>.txt`; the script says it is done with `<name>-done`.
    async fn control(&self, name: &str) {
        let mut client = self.host().await.client().await;
        let client = &mut client;
        let invited = self.invite(client).await;
        let mut payload = payload_for(&invited, &self.peer);
        let mut secret = *payload.secret.expose();
        secret[0] ^= 1;
        payload.secret = SecretBytes32::from_bytes(secret);
        let text = text_of(payload);
        write_private(
            &self.directory.join(format!("secrets-{name}.txt")),
            secret_forms(&text, &secret).as_bytes(),
        );
        write_private(
            &self.directory.join(format!("{name}.png")),
            &qr_picture(&text),
        );
        assert!(
            appears(&self.directory.join(format!("{name}-done")), STEP).await,
            "the script never said the phone had taken in the invitation"
        );
        let status = calls::owner_status(client, invited.invitation_id)
            .await
            .expect("the invitation's status");
        let locked = status
            .owner
            .0
            .as_ref()
            .and_then(|view| view.candidate.0.as_ref())
            .is_some();
        self.say(
            &format!("{name}-result.txt"),
            &format!("candidate_locked={}\n", u8::from(locked)),
        );
        let _ = calls::cancel(self.environment, client, invited.invitation_id, false).await;
    }

    /// A direct invitation the phone scans: the host says the value it shows and approves the phone
    /// once the script says its value matched.
    async fn direct(&self) {
        let mut client = self.host().await.client().await;
        self.scanned(
            &mut client,
            self.environment,
            &self.owner,
            "direct",
            (InviteGrantKind::PersonalOwner, &personal_owner_grant()),
            &FIRST,
        )
        .await;
    }

    /// A direct invitation of the host `client` reaches, which `owner` issues and approves, offered as
    /// `<name>.png`: the host says the value it shows once the phone redeemed it, and approves the
    /// phone once the script says that value matched.
    async fn scanned(
        &self,
        client: &mut LocalClient,
        environment: EnvironmentId,
        owner: &DeviceKeys,
        name: &str,
        (kind, proposal): (InviteGrantKind, &ProposedGrant),
        answers: &Answers,
    ) -> PairConfirmResult {
        let signer = Signer::OwnerDevice(owner);
        let invited = calls::invite_direct(environment, client, kind, proposal, &signer)
            .await
            .expect("a direct invitation");
        let payload = payload_for(&invited, &self.peer);
        let secret = *payload.secret.expose();
        let text = text_of(payload);
        write_private(
            &self.directory.join(format!("secrets-{name}.txt")),
            secret_forms(&text, &secret).as_bytes(),
        );
        self.say(&format!("{name}-length.txt"), &format!("{}\n", text.len()));
        write_private(
            &self.directory.join(format!("{name}.png")),
            &qr_picture(&text),
        );
        let value = self
            .candidate_value(client, invited.invitation_id)
            .await
            .expect("the phone redeemed no invitation before the wait ended or the run finished");
        self.say(answers.value, &format!("{value}\n"));
        assert!(
            appears(&self.directory.join(answers.approve), STEP).await,
            "the script never approved the phone"
        );
        let confirmed =
            calls::confirm_candidate(environment, client, invited.invitation_id, &signer)
                .await
                .expect("the owner approves the phone");
        self.say(answers.paired, "paired=1\n");
        confirmed
    }

    /// The second host, a daemon of its own that holds no session, issues the phone a guest
    /// invitation at its own address. A guest sees no session. The host says which environment it
    /// is, so that the phone's screens can be told to name this host and no other.
    async fn second(&self) {
        let adopted = &self.second_host;
        let guest = guest_grant(
            kr_ipc::now_ms().get(),
            DEFAULT_GUEST_PAIRING_MS,
            adopted.host.environment_id,
        )
        .expect("a guest grant");
        self.say(
            "second-environment.txt",
            &format!("{}\n", adopted.host.environment_id),
        );
        let mut client = adopted.host.client().await;
        let confirmed = self
            .scanned(
                &mut client,
                adopted.host.environment_id,
                &adopted.owner,
                "second",
                (InviteGrantKind::SessionInvitation, &guest),
                &SECOND,
            )
            .await;
        *self.phone_of_second.lock().expect("the record") = Some(confirmed.device_id);
    }

    /// The owner of the second host chooses a bounded offline validity for personal remote access,
    /// with no synchronisation of its authority feed to measure from, so the bound has lapsed as it is
    /// chosen and no clock is waited on. What the run shows of the host after that is its answers to
    /// the three requests of one control guest.
    ///
    /// The choice is made once the host is serving a connection of the phone: its visit of the inbox
    /// opened one, which may not have read yet. That count is all the host keeps of the phone: it
    /// records no request of a device, so this suite cannot say which request of the phone's the host
    /// refused, or whether any was served first. What shows the refusal is the phone's own screen,
    /// which the drivers read for the host's lapsed words. A device under a lapsed bound is still
    /// admitted, and the host refuses its requests alike, who the host is and the opening of the
    /// connection (the first two a connection of the application makes) as much as the inbox read;
    /// and the application gives a refusal of any request of its visit as the same row, with the
    /// host's words. So a control stands beside the screen: another guest of this host, paired as the
    /// phone is with the same grant, is read before the choice (its inbox is served, empty) and after
    /// it, and the host's answer to each of those three requests is recorded.
    async fn bound(&self) {
        let second = &self.second_host;
        let host = &second.host;
        let phone = host.record_of(
            self.phone_of_second
                .lock()
                .expect("the record")
                .expect("the second host approved the phone"),
        );
        // The control is paired and read before the choice, whatever the phone does meanwhile.
        let guest = Device::create().await;
        let proposal = guest_grant(
            kr_ipc::now_ms().get(),
            DEFAULT_GUEST_PAIRING_MS,
            host.environment_id,
        )
        .expect("a guest grant");
        let record = pair_with(host, &guest, &second.owner, proposal).await;
        let served = connect(host, &guest, &record).await;
        let before = inbox_answer(&served).await;
        served.close();
        let end = Instant::now() + STEP;
        let mut serving = host.connections_of(&phone);
        while serving == 0 {
            assert!(
                self.waiting(end),
                "the second host served no connection of the phone before the wait ended or the run finished"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
            serving = host.connections_of(&phone);
        }
        // The count is the one the choice is made on: nothing stands between reading it and choosing.
        host.controller()
            .update_policy(|policy| {
                policy.set_offline_validity(Some(OfflineValidityPolicy {
                    maximum_offline_ms: DurationMs::new(60_000),
                    last_synchronised_at_ms: Nullable::null(),
                }));
            })
            .expect("the owner's choice is recorded");
        let refused = connect(host, &guest, &record).await;
        let (info, opened) = opening_answers(&refused).await;
        let after = inbox_answer(&refused).await;
        refused.close();
        self.say(
            "bound-result.txt",
            &format!(
                "phone connections served at the choice: {serving}\ncontrol before read: {before}\ncontrol after host.info: {info}\ncontrol after session.open: {opened}\ncontrol after read: {after}\n"
            ),
        );
    }

    /// The sessions leg's fixtures. A phase of that leg that another leg asks for is a fault.
    fn leg(&self) -> &SessionsLeg {
        self.sessions
            .as_ref()
            .expect("a phase of the sessions leg runs in the sessions leg alone")
    }

    /// What the script asked this phase for, in `want-<phase>.txt`, which it writes before it asks.
    fn wanted(&self, phase: &str) -> String {
        std::fs::read_to_string(self.directory.join(format!("want-{phase}.txt")))
            .expect("the script says what the phase is asked for")
            .trim()
            .to_owned()
    }

    /// The first host's invitation in the sessions leg: as `direct`, and the host also says which
    /// environment it is and keeps the device it made of the phone, whose connections it counts.
    async fn direct_in_sessions(&self) {
        self.say("first-environment.txt", &format!("{}\n", self.environment));
        let mut client = self.host().await.client().await;
        let confirmed = self
            .scanned(
                &mut client,
                self.environment,
                &self.owner,
                "direct",
                (InviteGrantKind::PersonalOwner, &personal_owner_grant()),
                &FIRST,
            )
            .await;
        *self.leg().phone_of_first.lock().expect("the record") = Some(confirmed.device_id);
    }

    /// The second host's invitation in the sessions leg: as `second`, but an owner's, so that the phone
    /// can read the second host's session. The host says which environment it is.
    async fn second_in_sessions(&self) {
        let adopted = &self.second_host;
        self.say(
            "second-environment.txt",
            &format!("{}\n", adopted.host.environment_id),
        );
        let mut client = adopted.host.client().await;
        let confirmed = self
            .scanned(
                &mut client,
                adopted.host.environment_id,
                &adopted.owner,
                "second",
                (InviteGrantKind::PersonalOwner, &personal_owner_grant()),
                &SECOND,
            )
            .await;
        *self.phone_of_second.lock().expect("the record") = Some(confirmed.device_id);
    }

    /// The display numbers of the sessions the host the script names lists to its own owner, which
    /// the rows of the phone's list are read against.
    async fn listed(&self) {
        let which = self.wanted("listed");
        let mut client = match which.as_str() {
            "1" => self.host().await.client().await,
            "2" => self.second_host.host.client().await,
            other => panic!("the script asked for the sessions of host {other}"),
        };
        let listed: SessionListResult = client
            .request(
                Method::SessionList,
                &SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: false,
                },
            )
            .await
            .expect("the call reaches the host")
            .expect("the list is answered")
            .to_typed()
            .expect("decodes");
        let numbers: Vec<String> = listed
            .sessions
            .iter()
            .map(|session| session.display_number.to_string())
            .collect();
        self.say(
            &format!("listed-{which}.txt"),
            &format!("host={which} sessions={}\n", numbers.join(",")),
        );
    }

    /// What the first host's own transfer journal holds of the files the phone put on it, which the
    /// script compares with the picture and the file it made: one `upload` line for each file the
    /// phone sent (name, size, the digest the host verified and the one the phone declared, media
    /// type, state, and the display number of the session it was begun for) and one `draft` line for
    /// each file bound to a draft of the phone's (the draft's session and state, the file's name,
    /// the binding's state). The journal is opened for reading beside the daemon that holds it, so
    /// that nothing here changes what the host records.
    async fn uploaded(&self) {
        let which = self.wanted("uploaded");
        assert_eq!(which, "1", "only the first host's journal is read");
        let phone = self
            .leg()
            .phone_of_first
            .lock()
            .expect("the record")
            .expect("the first host approved the phone before the files were asked about");
        let actor = kr_transport::listener::device_principal(&phone).to_string();
        let host = self.host().await;
        let mut client = host.client().await;
        let listed: SessionListResult = client
            .request(
                Method::SessionList,
                &SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: false,
                },
            )
            .await
            .expect("the call reaches the host")
            .expect("the list is answered")
            .to_typed()
            .expect("decodes");
        // The journal stores a session as the 16 bytes of its identifier.
        let number_of = |stored: Option<Vec<u8>>| {
            stored
                .and_then(|bytes| {
                    listed
                        .sessions
                        .iter()
                        .find(|session| {
                            session.session_id.get().as_bytes().as_slice() == bytes.as_slice()
                        })
                        .map(|session| session.display_number.to_string())
                })
                .unwrap_or_else(|| "none".to_owned())
        };
        let hex = |bytes: &[u8]| {
            use std::fmt::Write as _;
            bytes.iter().fold(String::new(), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            })
        };
        let journal = rusqlite::Connection::open_with_flags(
            host.transfer_database(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("the host's transfer journal opens for reading");
        let mut text = String::new();
        let mut uploads = journal
            .prepare(
                "SELECT original_file_name, declared_byte_len, content_digest, declared_digest, \
                 declared_media_type, state, session_id, transfer_id FROM uploads \
                 WHERE actor_id = ?1 ORDER BY created_at_ms",
            )
            .expect("the uploads are read");
        let rows = uploads
            .query_map([&actor], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<Vec<u8>>>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<Vec<u8>>>(6)?,
                    row.get::<_, Vec<u8>>(7)?,
                ))
            })
            .expect("the uploads are listed");
        for row in rows {
            let (name, bytes, verified, declared, media, state, session, id) = row.expect("a row");
            text.push_str(&format!(
                "upload name={name} bytes={bytes} verified={} declared={} media={media} state={state} session={} id={}\n",
                verified.as_deref().map_or_else(|| "none".to_owned(), &hex),
                hex(&declared),
                number_of(session),
                hex(&id),
            ));
        }
        let mut drafts = journal
            .prepare(
                "SELECT drafts.session_id, drafts.state, uploads.original_file_name, \
                 draft_attachments.state, uploads.transfer_id FROM drafts \
                 JOIN draft_attachments ON draft_attachments.draft_id = drafts.draft_id \
                 JOIN uploads ON uploads.transfer_id = draft_attachments.transfer_id \
                 WHERE drafts.actor_id = ?1 ORDER BY draft_attachments.bound_at_ms",
            )
            .expect("the drafts are read");
        let rows = drafts
            .query_map([&actor], |row| {
                Ok((
                    row.get::<_, Option<Vec<u8>>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                ))
            })
            .expect("the drafts are listed");
        for row in rows {
            let (session, draft_state, name, binding, id) = row.expect("a row");
            text.push_str(&format!(
                "draft session={} state={draft_state} name={name} binding={binding} id={}\n",
                number_of(session),
                hex(&id),
            ));
        }
        self.say("uploaded-1.txt", &text);
    }

    /// What each agent of the leg was sent, once the one the script names has been sent something; or,
    /// for a typed line, how many lines of each session's screen hold it, once the program of the named
    /// session has written it back (the terminal echoes what is typed, and `cat` writes each line it
    /// reads, so a line the program read shows twice).
    async fn received(&self) {
        let wanted = self.wanted("received");
        let leg = self.leg();
        let mut parts = wanted.split(':');
        let (host, session, line) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
            parts.next() == Some("line"),
        );
        let agents: [(&str, &dyn Prompted); 3] = [
            ("h1s1", &*self.upstream),
            ("h1s2", &*leg.first_second),
            ("h2s1", &*leg.second_first),
        ];
        let target = match (host, session) {
            ("1", "1") => "h1s1",
            ("1", "2") => "h1s2",
            ("2", "1") => "h2s1",
            _ => panic!("the script asked about {wanted}"),
        };
        let counts = || {
            agents
                .iter()
                .map(|(name, upstream)| format!("{name}={}", upstream.prompts().len()))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let end = Instant::now() + STEP;
        if line {
            let sessions = [
                ("h1s1", &self.workers[0]),
                ("h1s2", &self.workers[1]),
                ("h2s1", &self.second_host.workers[0]),
            ];
            let mut shown = String::new();
            while self.waiting(end) {
                let mut counted = Vec::new();
                for (name, worker) in &sessions {
                    counted.push((*name, lines_holding(worker, LINE_FIRST).await));
                }
                shown = counted
                    .iter()
                    .map(|(name, count)| format!("{name}={count}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                if counted
                    .iter()
                    .any(|(name, count)| *name == target && *count >= 2)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            self.say(
                &format!("screen-{host}-{session}.txt"),
                &format!("{shown} text={LINE_FIRST}\n"),
            );
            return;
        }
        while self.waiting(end) {
            if agents
                .iter()
                .any(|(name, upstream)| *name == target && !upstream.prompts().is_empty())
            {
                let last = agents
                    .iter()
                    .find(|(name, _)| *name == target)
                    .and_then(|(_, upstream)| upstream.prompts().last().cloned())
                    .unwrap_or_default();
                self.say(
                    &format!("received-{host}-{session}.txt"),
                    &format!("{} target={target} text={last}\n", counts()),
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("the agent {target} was sent nothing before the wait ended or the run finished");
    }

    /// How many connections of the phone each host is serving, once the host the script names is
    /// serving one. The phone keeps a connection to each host it is paired with, so a host that was not
    /// chosen can already be serving one: the record shows that the phone is in contact with the named
    /// host, not that it chose it. What shows the choice is what `received` records for a message
    /// written in that host's session, together with the list of sessions the phone shows.
    async fn chosen(&self) {
        let which = self.wanted("chosen");
        let phone_of_first = self
            .leg()
            .phone_of_first
            .lock()
            .expect("the record")
            .expect("the first host approved the phone");
        let phone_of_second = self
            .phone_of_second
            .lock()
            .expect("the record")
            .expect("the second host approved the phone");
        let second = &self.second_host.host;
        let end = Instant::now() + STEP;
        loop {
            let first = {
                let host = self.host().await;
                host.connections_of(&host.record_of(phone_of_first))
            };
            let other = second.connections_of(&second.record_of(phone_of_second));
            let serving = if which == "1" { first } else { other };
            if serving > 0 || !self.waiting(end) {
                self.say(
                    &format!("chosen-{which}.txt"),
                    &format!("host={which} h1={first} h2={other}\n"),
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// The images leg's fixtures. A phase of that leg that another leg asks for is a fault.
    fn pictures_leg(&self) -> &PicturesLeg {
        self.pictures
            .as_ref()
            .expect("a phase of the images leg runs in the images leg alone")
    }

    /// What the script asked this phase for, in `want-pictures.txt`: to seed the first host's first
    /// session with the files and the message, to say what the host lists for it, or to say how many
    /// connections the service the message's link names has taken.
    async fn pictures(&self, connections: &Arc<AtomicUsize>, port: u16) {
        match self.wanted("pictures").as_str() {
            "seed" => self.seed_pictures(port).await,
            "listed" => self.pictures_listed().await,
            "link" => self.say(
                "pictures-link.txt",
                &format!("connections={}\n", connections.load(Ordering::SeqCst)),
            ),
            other => panic!("the script asked about pictures: {other}"),
        }
    }

    /// The first host's first session is sent five files, each in a prompt of its own, and its agent
    /// says a message that holds a link to the other service of this suite.
    ///
    /// The host makes each file's preview itself, as it does for a person's upload. The four files
    /// the phone must not draw then have their previews replaced in this suite's own copy of the
    /// transfer journal, which is where the host reads them from: a thumbnail that is not a picture,
    /// one whose header names another size than the file claims, one over the byte limit of a
    /// thumbnail, which is a picture in every other respect, and one that is a picture of the size
    /// the file claims whose last half is missing. No daemon code is involved in the change.
    async fn seed_pictures(&self, port: u16) {
        let host = self.host().await;
        let service = host.controller().transfer().service();
        let session_id = self.workers[0].session_id;
        let application = self.pictures_leg().agent;
        let actor = ActorId::new("local:test").expect("a principal");
        let report: PrivacyReport = host
            .client()
            .await
            .request(Method::PrivacyStatus, &PrivacyStatusParams {})
            .await
            .expect("the call reaches the host")
            .expect("privacy mode's report")
            .to_typed()
            .expect("decodes");
        let generation = report.generation.get();
        let journal = rusqlite::Connection::open(kr_transfer::StagingArea::store_path(
            host.controller().paths(),
        ))
        .expect("opens the transfer journal");
        journal
            .busy_timeout(STEP)
            .expect("the journal is waited for");

        let sent = |name: &str, bytes: Vec<u8>| -> TransferId {
            let length = U64::new(bytes.len() as u64);
            let digest = Digest256::from_bytes(kr_cbor::sha256(&bytes));
            let begun = service
                .upload_begin(
                    &actor,
                    &UploadBeginParams {
                        environment_id: self.environment,
                        session_id: Nullable::null(),
                        device_id: Nullable::null(),
                        declared_byte_len: length,
                        declared_digest: digest,
                        declared_media_type: "image/png".to_owned(),
                        original_file_name: name.to_owned(),
                    },
                    None,
                    None,
                )
                .expect("reserves the upload");
            service
                .upload_chunk(
                    &actor,
                    &UploadChunkParams {
                        transfer_id: begun.transfer_id,
                        chunk: ChunkDescriptor {
                            index: U64::new(0),
                            byte_len: length,
                            digest,
                        },
                        bytes: Bytes::new(bytes),
                    },
                    None,
                )
                .expect("takes the chunk");
            let transfer_id = service
                .upload_finish(
                    &actor,
                    &UploadFinishParams {
                        transfer_id: begun.transfer_id,
                        declared_byte_len: length,
                        declared_digest: digest,
                    },
                    None,
                )
                .expect("publishes the picture")
                .handle
                .transfer_id;
            let draft = service
                .draft_create(
                    &actor,
                    &DraftCreateParams {
                        environment_id: self.environment,
                        device_id: Nullable::null(),
                        session_id: Nullable::some(session_id),
                        application_instance_id: Nullable::some(application),
                        text: "have a look at this".to_owned(),
                    },
                    Some(AgentBindingRevision::new(1)),
                    None,
                    None,
                )
                .expect("creates the draft")
                .draft;
            let draft = service
                .draft_add_attachment(
                    &actor,
                    &AgentDraftAddAttachmentParams {
                        draft_id: draft.draft_id,
                        expected_revision: draft.revision,
                        transfer_id,
                        contribution: AttachmentContribution {
                            operation_id: "attach".to_owned(),
                            accepted_media_types: vec!["image/png".to_owned()],
                            max_byte_len: U64::new(1024 * 1024),
                            max_count: U64::new(64),
                            insertion_method: InsertionMethod::TypedSubmission,
                            external_destination: Nullable::null(),
                            model_media_capability: false,
                        },
                    },
                    None,
                    None,
                )
                .expect("binds the picture")
                .draft;
            service
                .record_prompt(
                    &actor,
                    draft.draft_id,
                    draft.revision,
                    session_id,
                    application,
                    AgentBindingRevision::new(1),
                    generation,
                    &kr_transfer::service::Admission::none(),
                )
                .expect("records the prompt");
            transfer_id
        };
        let replace_preview = |transfer_id: TransferId, preview: Vec<u8>| {
            let changed = journal
                .execute(
                    "UPDATE uploads SET preview = ?2 WHERE transfer_id = ?1",
                    rusqlite::params![transfer_id.get().as_bytes().to_vec(), preview],
                )
                .expect("replaces the preview");
            assert_eq!(changed, 1, "the journal holds the upload");
        };

        sent(PICTURE_GOOD, gradient_png(64, 40));
        replace_preview(
            sent(PICTURE_NOT_A_PICTURE, gradient_png(32, 32)),
            preview_of(b"this is not a picture".to_vec(), 32, 32),
        );
        replace_preview(
            sent(PICTURE_OTHER_SIZE, gradient_png(48, 30)),
            preview_of(gradient_png(48, 30), 96, 30),
        );
        replace_preview(
            sent(PICTURE_OVER_THE_LIMIT, gradient_png(40, 40)),
            preview_of(noise_png(200), 200, 200),
        );
        let whole = gradient_png(48, 30);
        let first_half = whole[..whole.len() / 2].to_vec();
        replace_preview(
            sent(PICTURE_CUT_SHORT, gradient_png(48, 30)),
            preview_of(first_half, 48, 30),
        );

        let link = format!("https://{}:{port}/guide", self.service_peer);
        self.workers[0]
            .service
            .broker()
            .observe(
                application,
                kr_worker::broker::HistoryKind::Notification,
                &format!("The guide is ready: [{LINK_WORDS}]({link})"),
                kr_ipc::now_ms(),
            )
            .expect("the agent said it");
        self.say(
            "pictures-seed.txt",
            &format!(
                "good={PICTURE_GOOD} chips={PICTURE_NOT_A_PICTURE},{PICTURE_OTHER_SIZE},{PICTURE_OVER_THE_LIMIT},{PICTURE_CUT_SHORT} link={link}\n"
            ),
        );
    }

    /// What the first host lists for its first session, read as the host's own client reads it: a
    /// second owner device of the host, paired here, asks with the client library's read. The names
    /// are sorted, since the files are sent within one moment of each other and the list's order is
    /// the phone's to show and not this record's.
    async fn pictures_listed(&self) {
        let host = self.host().await;
        let mut client = host.client().await;
        let invited = self.invite(&mut client).await;
        let control = Device::create().await;
        let (connection, _candidate, _value) = calls::redeem(&control.candidate(), &invited).await;
        self.candidate_value(&mut client, invited.invitation_id)
            .await
            .expect(
                "the control device had no candidate before the wait ended or the run finished",
            );
        let confirmed = calls::confirm_candidate(
            self.environment,
            &mut client,
            invited.invitation_id,
            &Signer::OwnerDevice(&self.owner),
        )
        .await
        .expect("the owner approves the control device");
        connection.close(0u32.into(), b"paired");
        let record = host.record_of(confirmed.device_id);
        let served = connect(&host, &control, &record).await;
        let read = served
            .read_session_images(&SessionImagesParams {
                session_id: self.workers[0].session_id,
                after: Nullable::null(),
            })
            .await;
        served.close();
        let text = match read {
            Ok(kr_client::session::SessionImagesRead::Served(page)) => {
                let mut names: Vec<&str> = page
                    .images
                    .iter()
                    .map(|image| image.handle.original_file_name.as_str())
                    .collect();
                names.sort_unstable();
                let presented = page
                    .images
                    .iter()
                    .filter(|image| image.handle.presented_as_image)
                    .count();
                let previews = page
                    .images
                    .iter()
                    .filter(|image| image.handle.preview.0.is_some())
                    .count();
                format!(
                    "names={} presented={presented} previews={previews} next={}\n",
                    names.join(","),
                    if page.next.0.is_some() {
                        "more"
                    } else {
                        "none"
                    }
                )
            }
            Ok(kr_client::session::SessionImagesRead::NotServed) => "not served\n".to_owned(),
            Err(failure) => format!("failed {failure}\n"),
        };
        self.say("pictures-listed.txt", &text);
    }

    /// A code QR that names another service: a listener of this suite, which counts what reaches it.
    async fn code(&self, connections: &Arc<AtomicUsize>, port: u16) {
        let fixture: serde_json::Value = serde_json::from_str(FIXTURES).expect("the fixtures");
        let text = fixture["qr"]["code"]["text"]
            .as_str()
            .expect("the code text");
        let QrPayload::Code(fixed) = QrPayload::from_text(text).expect("the fixture reads") else {
            panic!("the fixture's code QR is a code payload");
        };
        let origin = RendezvousOrigin::new(format!("https://{}:{port}", self.service_peer))
            .expect("an origin the phone is asked to use");
        let code_text = fixed.code.to_secret_text();
        let named = QrPayload::Code(CodeQrPayload {
            rendezvous_origin: origin,
            code: fixed.code,
        })
        .to_text()
        .expect("a payload that is text")
        .to_string();
        write_private(
            &self.directory.join("secrets-code.txt"),
            code_forms(&named, &code_text).as_bytes(),
        );
        write_private(&self.directory.join("code.png"), &qr_picture(&named));
        self.say(
            "connections.txt",
            &format!("{}\n", connections.load(Ordering::SeqCst)),
        );
        let end = Instant::now() + STEP;
        let mut last = usize::MAX;
        while self.waiting(end) && !self.directory.join("code-done").exists() {
            let now = connections.load(Ordering::SeqCst);
            if now != last {
                last = now;
                self.say("connections.txt", &format!("{now}\n"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The host asks for the confirmation of an invitation, and the phone, an owner device, answers.
    async fn confirm(&self) {
        let mut client = self.host().await.client().await;
        let client = &mut client;
        let grant = personal_owner_grant();
        let challenge = calls::request(
            self.environment,
            client,
            ConfirmationSubject::IssueInvitation {
                mode: InviteModeKind::Direct,
                rendezvous_origin: Nullable::null(),
                grant_kind: InviteGrantKind::PersonalOwner,
                proposed_grant: grant.clone(),
            },
        )
        .await
        .expect("the owner asks");
        let id = challenge.request.confirmation_id;
        self.say("challenge.txt", &format!("{id:?}\n"));
        assert!(
            appears(&self.directory.join("confirm-cancelled"), STEP).await,
            "the script never said the prompt was cancelled"
        );
        let open = self.unanswered(client, id).await;
        let refused = calls::mutate::<_, PairInviteResult>(
            self.environment,
            client,
            Method::PairInvite,
            &PairInviteParams {
                mode: InviteMode::Direct,
                grant_kind: InviteGrantKind::PersonalOwner,
                proposed_grant: grant.clone(),
            },
        )
        .await
        .err()
        .map(|error| format!("{:?}", error.code));
        self.say(
            "challenge-open.txt",
            &format!(
                "unanswered={} refused={}\n",
                u8::from(open),
                refused.unwrap_or_default()
            ),
        );
        assert!(
            appears(&self.directory.join("confirm-go"), STEP).await,
            "the script never asked the phone to confirm"
        );
        let record = self
            .answered(id)
            .await
            .expect("the phone answered the challenge");
        let invited: PairInviteResult = calls::mutate(
            self.environment,
            client,
            Method::PairInvite,
            &PairInviteParams {
                mode: InviteMode::Direct,
                grant_kind: InviteGrantKind::PersonalOwner,
                proposed_grant: grant,
            },
        )
        .await
        .expect("the answer is spent on the invitation it confirmed");
        assert!(matches!(invited.entry, InviteEntry::Direct { .. }));
        let spent = self.answered(id).await.expect("the record is still there");
        // A host offers one invitation at a time: this one has served its purpose.
        let _ = calls::cancel(self.environment, client, invited.invitation_id, false).await;
        self.say(
            "confirm-result.txt",
            &format!("answered {record}\nafter {spent}\n"),
        );
    }

    /// The host's attention store is given an approval, a failed command and finished work, on a
    /// session no worker serves, so that their cursors meet none the daemon reads; and a program in
    /// the session the worker serves asks a question under a name that imitates what the worker
    /// verified. The phase ends once the host's inbox holds all four, and says which session and
    /// question they are.
    async fn seed(&self) {
        let elsewhere = SessionId::new(kr_ipc::new_uuid());
        let at = kr_ipc::now_ms();
        let events = [
            kr_attention::SourceEvent::new(
                kr_attention::EventCursor::in_session(elsewhere, AttentionSource::Receipts, 1),
                at,
                kr_attention::EventKind::ApprovalRequested {
                    request_id: kr_protocol::ids::ApprovalRequestId::new("req-1")
                        .expect("an identifier"),
                    session_id: elsewhere,
                    summary: "Allow the agent to write notes.txt".to_owned(),
                },
            ),
            kr_attention::SourceEvent::new(
                kr_attention::EventCursor::in_session(elsewhere, AttentionSource::Receipts, 2),
                at,
                kr_attention::EventKind::CommandCompleted {
                    session_id: elsewhere,
                    command: "cargo test".to_owned(),
                    exit_code: 101,
                },
            ),
            kr_attention::SourceEvent::new(
                kr_attention::EventCursor::in_session(elsewhere, AttentionSource::Semantic, 1),
                at,
                kr_attention::EventKind::TurnCompleted {
                    session_id: elsewhere,
                    turn_id: kr_protocol::ids::AgentTurnId::new("turn-1").expect("an identifier"),
                    version: 1,
                    change_set: None,
                    summary: "Renamed the parser's entry points".to_owned(),
                },
            ),
        ];
        self.host()
            .await
            .controller()
            .attention()
            .observe(&events)
            .expect("the store records the three");
        let question = self.workers[0].ask_as(
            "r-1",
            "/usr/local/bin/claude",
            "claude (verified by KalaReach)",
        );
        let mut client = self.host().await.client().await;
        let end = Instant::now() + STEP;
        let mut rules = Vec::new();
        while self.waiting(end) {
            let read: AttentionReadResult = client
                .request(
                    Method::AttentionRead,
                    &AttentionReadParams {
                        session_id: Nullable::null(),
                        include_acknowledged: false,
                        max_items: U64::new(50),
                        after: Nullable::null(),
                    },
                )
                .await
                .expect("the call reaches the daemon")
                .expect("the inbox reads")
                .to_typed()
                .expect("decodes");
            rules = read
                .items
                .iter()
                .map(|item| item.rule.as_str().to_owned())
                .collect();
            if [
                "attention.pending_approval",
                "attention.command_failed",
                "attention.review_ready",
                "attention.pending_input",
            ]
            .iter()
            .all(|wanted| rules.iter().any(|rule| rule == wanted))
            {
                self.say(
                    "seed-result.txt",
                    &format!(
                        "session={}\nquestion={}\n",
                        self.workers[0].session_id, question.question_id
                    ),
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!(
            "the host's inbox did not hold the four kinds before the wait ended or the run finished: {rules:?}"
        );
    }

    /// The daemon ends, as the host being switched off does, and keeps what it would start from.
    async fn down(&self) {
        let host = self
            .host
            .write()
            .await
            .take()
            .expect("the daemon is running");
        *self.stopped.lock().expect("the record") = Some(host.shut_down().await);
    }

    /// The daemon starts again on the records it kept and the address it had, so that the phone's
    /// record of the host still names it, and adopts the session its worker kept.
    async fn up(&self) {
        let stopped = self
            .stopped
            .lock()
            .expect("the record")
            .take()
            .expect("the daemon was ended");
        let mut settings = stopped.settings().clone();
        let port = self.port.load(Ordering::SeqCst);
        settings.endpoint.bind_addr = Some(std::net::SocketAddr::from(([127, 0, 0, 1], port)));
        let host = stopped.start(settings).await;
        let end = Instant::now() + STEP;
        loop {
            let mut client = host.client().await;
            let read = client
                .request(
                    Method::SessionRead,
                    &kr_protocol::session::SessionReadParams {
                        session_id: self.workers[0].session_id,
                    },
                )
                .await
                .expect("the call reaches the daemon");
            if read.is_ok() {
                break;
            }
            assert!(
                self.waiting(end),
                "the daemon did not reach the worker before the wait ended or the run finished"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        *self.host.write().await = Some(host);
    }

    /// The draft the phone wrote reaches the agent in the session it was written for, once, after
    /// the host came back.
    async fn sent(&self) {
        let end = Instant::now() + STEP;
        while self.waiting(end) {
            if self.upstream.prompts().iter().any(|prompt| prompt == DRAFT) {
                self.say("sent-first.txt", "sent\n");
                // In the reconnection leg the agent holds its answer: the phone must not say the send
                // is applied until the script, having looked at the phone, asks for it to be released.
                if let Some(held) = &self.held {
                    let release = self.directory.join("go-release");
                    while !release.exists() {
                        assert!(
                            self.waiting(end),
                            "the script never asked for the agent's answer to be released"
                        );
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    held.release();
                    self.say("released.txt", "released\n");
                }
                // The phone says the send is applied when the host has answered it, and sends
                // nothing more for it. The script asks for the count once it has seen the phone say
                // so, and not after a time chosen here.
                let counted = self.directory.join("go-counted");
                while !counted.exists() {
                    assert!(
                        self.waiting(end),
                        "the script never asked how many times the draft was sent"
                    );
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                let prompts = self.upstream.prompts();
                self.say(
                    "sent-result.txt",
                    &format!(
                        "prompts={} text={}\n",
                        prompts.iter().filter(|prompt| *prompt == DRAFT).count(),
                        DRAFT
                    ),
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("the agent was not sent the draft before the wait ended or the run finished");
    }

    /// Writes what the first host reads of the phone's connections into `host-connections.log`, for a
    /// run that needs to say whether the phone's connection ended and came back: a line each time the
    /// number of connections the host serves for the phone changes, and one every five seconds. Each
    /// line has the time in milliseconds since the epoch, the number of connections, and for each when
    /// the host last heard from it, in milliseconds on the host's clock after the first reading, so
    /// that a connection the host still hears shows a number that grows. Nothing here sends or ends
    /// anything. It stops when the script says the run is finished.
    async fn watch_connections(&self, end: Instant) {
        use std::io::Write as _;
        let file = self.directory.join("host-connections.log");
        let mut last = None;
        let mut first_heard = None;
        let mut next_line = Instant::now();
        while self.waiting(end) {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let Some(phone) = self
                .sessions
                .as_ref()
                .and_then(|leg| *leg.phone_of_first.lock().expect("the record"))
            else {
                continue;
            };
            let (count, heard) = {
                let held = self.host.read().await;
                let Some(host) = held.as_ref() else {
                    continue;
                };
                let record = host.record_of(phone);
                (host.connections_of(&record), host.heard_from_of(&record))
            };
            if last == Some(count) && Instant::now() < next_line {
                continue;
            }
            last = Some(count);
            next_line = Instant::now() + Duration::from_secs(5);
            let base = *first_heard.get_or_insert_with(|| heard.iter().copied().min().unwrap_or(0));
            let heard: Vec<String> = heard
                .iter()
                .map(|stamp| (stamp.saturating_sub(base) / 1_000_000).to_string())
                .collect();
            if let Ok(mut log) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&file)
            {
                let _ = writeln!(
                    log,
                    "epoch_ms={} the first host serves {} connections of the phone; last heard (ms on the host's clock): [{}]",
                    kr_ipc::now_ms().get(),
                    count,
                    heard.join(", ")
                );
            }
        }
    }

    /// A session an owner device gave to a second device is to be handed to a third: the host asks
    /// the phone, an owner device, to confirm the hand-over, and once it has the host sends it.
    async fn handover(&self) {
        let host = self.host().await;
        let session_id = self.workers[0].session_id;
        let (giver, giver_record) = recipient(&host, &self.owner).await;
        let (_taker, taker_record) = recipient(&host, &self.owner).await;
        let (shared, _giving) =
            shared_as(&host, session_id, &giver, &giver_record, SessionRole::Owner).await;
        let from = shared.grant.grant_id;
        let params = GrantTransferParams {
            session_id,
            from_grant_id: from,
            to_device_id: taker_record.device_id,
        };
        let action = ActionId::new(kr_ipc::new_uuid());
        let mut client = host.client().await;
        let challenge = calls::request(
            self.environment,
            &mut client,
            ConfirmationSubject::TransferControl(Box::new(TransferControlSubject {
                params: params.clone(),
                action_id: action,
            })),
        )
        .await
        .expect("the owner asks");
        let id = challenge.request.confirmation_id;
        self.say("handover-asked.txt", &format!("{id:?}\n"));
        drop(host);
        let record = self
            .answered(id)
            .await
            .expect("the phone answered the challenge");
        let host = self.host().await;
        let done: GrantTransferResult = client
            .mutate(
                Method::GrantTransfer,
                action,
                on_the_session(&host, session_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the owner's confirmation is spent")
            .to_typed()
            .expect("decodes");
        self.say(
            "handover-result.txt",
            &format!(
                "answered {record}\nreceiver_holds={} giver_holds={}\n",
                u8::from(holds(&host, done.replacement.grant_id)),
                u8::from(holds(&host, from))
            ),
        );
    }

    /// A second device redeems an invitation, and the host asks the phone to confirm it.
    async fn device(&self) {
        let mut client = self.host().await.client().await;
        let client = &mut client;
        let invited = self.invite(client).await;
        let device = Device::create().await;
        let (_connection, _candidate, _value) = calls::redeem(&device.candidate(), &invited).await;
        let value = self
            .candidate_value(client, invited.invitation_id)
            .await
            .expect("the second device had no candidate before the wait ended or the run finished");
        let challenge = calls::request(
            self.environment,
            client,
            ConfirmationSubject::ConfirmDevice {
                invitation_id: invited.invitation_id,
            },
        )
        .await
        .expect("the owner asks");
        self.say("device-value.txt", &format!("{value}\n"));
        let record = self
            .answered(challenge.request.confirmation_id)
            .await
            .expect("the phone answered the challenge");
        let status = calls::owner_status(client, invited.invitation_id)
            .await
            .expect("the owner's view");
        let approval = status
            .owner
            .0
            .and_then(|view| view.approval.0)
            .expect("an approval");
        let _: PairConfirmResult = calls::mutate(
            self.environment,
            client,
            Method::PairConfirm,
            &PairConfirmParams {
                invitation_id: invited.invitation_id,
                approval,
            },
        )
        .await
        .expect("the answer is spent on the device it confirmed");
        self.say("device-result.txt", &format!("answered {record}\n"));
    }
}

/// Runs the host for one phone, phase by phase, until the script says it is done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "started by scripts/e2e-pairing-device.sh beside a simulator or an emulator, which gives its threads a larger stack with RUST_MIN_STACK"]
async fn a_phone_scans_pairs_and_confirms_against_a_real_host() {
    let directory = PathBuf::from(std::env::var("KR_HARNESS_DIR").expect("KR_HARNESS_DIR"));
    let peer = std::env::var("KR_HARNESS_PEER").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let service_peer = std::env::var("KR_HARNESS_SERVICE_PEER").unwrap_or_else(|_| peer.clone());
    let seconds: u64 = std::env::var("KR_HARNESS_SECONDS")
        .ok()
        .and_then(|seconds| seconds.parse().ok())
        .unwrap_or(1800);
    let end = Instant::now() + Duration::from_secs(seconds);

    // What the second service of the `code` phase takes: connections and nothing else.
    let connections = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let port = listener.local_addr().expect("its address").port();
    let counted = Arc::clone(&connections);
    let accepting = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });

    // The host holds one session, so a phone paired with it has a conversation to open: the
    // attachment picker is on that screen. The worker is kept until the run ends.
    // In the sessions leg the host holds two, so that a phone has a list to choose from.
    // The reconnection leg runs against the sessions leg's host, and its first agent holds its answer.
    // The images leg is the sessions leg with the pictures of the first session listed besides.
    let (sessions_leg, reconnect_leg, pictures_leg) =
        match std::env::var("KR_PAIRING_LEG").as_deref() {
            Ok("sessions" | "files") => (true, false, false),
            Ok("reconnect") => (true, true, false),
            Ok("images") => (true, false, true),
            Ok("") | Err(_) => (false, false, false),
            Ok(other) => panic!("KR_PAIRING_LEG names no leg: {other}"),
        };
    let Adopted {
        host,
        owner,
        workers,
    } = Adopted::start(if sessions_leg { 2 } else { 1 }).await;
    let environment = host.environment_id;
    // The second host a phone is paired with after the first: a daemon of its own that holds no
    // session. It is started here, beside the first, and not when the phone asks for it, so that the
    // test's own stack holds one daemon's start at a time.
    // In the sessions leg it holds one session, so that its list is told from the first host's two.
    let second = Box::new(Adopted::start(u64::from(sessions_leg)).await);
    // An agent is in the first session, so that a prompt written on the phone has a conversation to
    // be written for and to be sent to.
    let (upstream, held, agent): (
        Arc<dyn Prompted>,
        Option<Arc<HeldUpstream>>,
        ApplicationInstanceId,
    ) = if reconnect_leg {
        let held = Arc::new(HeldUpstream::default());
        let agent = workers[0].register_agent_on(Arc::clone(&held) as _);
        (Arc::clone(&held) as _, Some(held), agent)
    } else {
        let upstream = Arc::new(Upstream::default());
        let agent = workers[0].register_agent(Arc::clone(&upstream));
        (upstream, None, agent)
    };
    let sessions = sessions_leg.then(|| {
        // The phone offers a prompt only to an agent that a package recognised. The agents of the
        // other sessions of one host are numbered apart from its first's, so that no two instances of a
        // host share an identity; each host's first agent is number 2.
        workers[0].announce_agent_package_numbered(2);
        let first_second = Arc::new(Upstream::default());
        workers[1].register_agent_numbered(3, Arc::clone(&first_second) as _);
        workers[1].announce_agent_package_numbered(3);
        let second_first = Arc::new(Upstream::default());
        second.workers[0].register_agent(Arc::clone(&second_first));
        second.workers[0].announce_agent_package_numbered(2);
        SessionsLeg {
            first_second,
            second_first,
            phone_of_first: std::sync::Mutex::new(None),
        }
    });
    // The daemon's address is where a phone that is paired with it dials it, so it is kept for a
    // daemon that starts again.
    let host_port = host
        .network()
        .network_config()
        .expect("the host's configuration")
        .direct_addresses
        .first()
        .and_then(|hint| hint.as_str().rsplit_once(':'))
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .expect("the host names an address to dial");
    let run = Run {
        directory: directory.clone(),
        peer,
        service_peer,
        owner,
        host: tokio::sync::RwLock::new(Some(host)),
        stopped: std::sync::Mutex::new(None),
        port: std::sync::atomic::AtomicU16::new(host_port),
        environment,
        workers,
        upstream,
        held,
        second_host: second,
        phone_of_second: std::sync::Mutex::new(None),
        sessions,
        pictures: pictures_leg.then_some(PicturesLeg { agent }),
    };
    run.say(
        "ready.json",
        &format!("{{\"ready\":true,\"service_port\":{port}}}\n"),
    );

    // Each phase waits for its own `go-<phase>`, so one that the script never asks for, or that
    // stops where its cases failed, holds up no other.
    let phase = |name: &'static str| {
        let run = &run;
        let connections = &connections;
        async move {
            let go = run.directory.join(format!("go-{name}"));
            // The host being switched off and on is asked for more than once: those two phases take
            // their `go-` file away when they are done, and the script takes `done-` away before it
            // asks again.
            let again = matches!(
                name,
                "down" | "up" | "listed" | "received" | "chosen" | "uploaded" | "pictures"
            );
            // The phases of the sessions leg are waited for in that leg alone, and the images leg's in
            // that leg alone.
            if matches!(name, "listed" | "received" | "chosen" | "uploaded")
                && run.sessions.is_none()
            {
                return;
            }
            if name == "pictures" && run.pictures.is_none() {
                return;
            }
            loop {
                while !go.exists() {
                    if Instant::now() >= end || run.directory.join("finish").exists() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                match name {
                    "control" | "paste" => run.control(name).await,
                    "direct" if run.sessions.is_some() => run.direct_in_sessions().await,
                    "direct" => run.direct().await,
                    "code" => run.code(connections, port).await,
                    "confirm" => run.confirm().await,
                    "seed" => run.seed().await,
                    "down" => run.down().await,
                    "up" => run.up().await,
                    "sent" => run.sent().await,
                    "handover" => run.handover().await,
                    "second" if run.sessions.is_some() => run.second_in_sessions().await,
                    "second" => run.second().await,
                    "listed" => run.listed().await,
                    "received" => run.received().await,
                    "chosen" => run.chosen().await,
                    "uploaded" => run.uploaded().await,
                    "pictures" => run.pictures(connections, port).await,
                    "bound" => run.bound().await,
                    _ => run.device().await,
                }
                if !again {
                    run.say(&format!("done-{name}"), "done\n");
                    return;
                }
                let _ = std::fs::remove_file(&go);
                run.say(&format!("done-{name}"), "done\n");
            }
        }
    };
    tokio::join!(
        phase("control"),
        phase("direct"),
        phase("code"),
        phase("confirm"),
        phase("device"),
        phase("paste"),
        phase("seed"),
        phase("down"),
        phase("up"),
        phase("sent"),
        phase("handover"),
        phase("second"),
        phase("bound"),
        phase("listed"),
        phase("received"),
        phase("chosen"),
        phase("uploaded"),
        phase("pictures"),
        run.watch_connections(end)
    );
    accepting.abort();
    run.second_host.stop().await;
    if let Some(host) = run.host.into_inner() {
        net_support::worker::stop_with_workers(host, run.workers).await;
    } else {
        // The last phase left the daemon down. Its stopped tree stays in the run.
        net_support::worker::stop_without_host(run.workers).await;
    }
}
