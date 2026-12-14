//! What the page is told of a session's launch surface, and what it presses to start something.
//!
//! The surface is read from the session's worker, which answers whether a launch could be made at
//! the root editor now. A host that does not serve the read is not an error: the page is told so,
//! and says the launch is not available there.
//!
//! A press is made on a raw terminal view's own link, since only a link that holds the session's
//! input can have a launch accepted. The page names the command to install and the prompt it was
//! drawn at; the session is the view's own and no other.

use std::sync::atomic::{AtomicU32, Ordering};

use kr_protocol::ids::SessionId;
use kr_protocol::launch_commands::ShellLaunchCommandsListResult;
use kr_protocol::root::{
    EditorBufferRevision, LaunchCommand, PromptGeneration, ShellLaunchParams,
    ShellLaunchSurfaceResult,
};
use kr_protocol::scalars::Uuid;
use serde::{Deserialize, Serialize};

pub(crate) mod contact;

/// The identity of a phone shortcut. None of these fields goes to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub(crate) foreground: u32,
    pub(crate) number: u64,
    pub(crate) contact: Uuid,
}

impl Shortcut {
    pub(crate) fn read(
        foreground: Option<u32>,
        number: Option<u64>,
        contact: Option<Uuid>,
    ) -> Result<Option<Self>, &'static str> {
        match (foreground, number, contact) {
            (None, None, None) => Ok(None),
            (Some(foreground), Some(number), Some(contact)) => Ok(Some(Self {
                foreground,
                number,
                contact,
            })),
            _ => Err(
                "a shortcut requires expected_foreground, shortcut and expected_contact together",
            ),
        }
    }
    #[cfg(test)]
    pub(crate) const fn test(foreground: u32) -> Self {
        Self {
            foreground,
            number: 1,
            contact: Uuid::NIL,
        }
    }
}

pub(crate) fn generation<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    u32::deserialize(d).map(Some)
}

pub(crate) fn number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(d)
        .ok()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("invalid shortcut number"))
}

pub(crate) fn contact_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Uuid>, D::Error> {
    String::deserialize(d)
        .ok()
        .filter(|text| !text.bytes().any(|byte| byte.is_ascii_uppercase()))
        .and_then(|text| text.parse().ok())
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("invalid shortcut contact"))
}

// The native view can dequeue a launch before the page receives a pause event.
// A generation can only veto a shortcut. It never goes to the host.
static PAUSED: std::sync::LazyLock<tokio::sync::watch::Sender<()>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(()).0);

pub(crate) fn pauses() -> tokio::sync::watch::Receiver<()> {
    PAUSED.subscribe()
}

static FOREGROUND: AtomicU32 = AtomicU32::new(0);

static WRITING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Keep a pause out of the interval between admission and the stream write.
/// Drop the guard on every pending poll, before waiting for capacity.
pub(crate) fn shortcut_poll() -> std::sync::RwLockReadGuard<'static, ()> {
    WRITING
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn foreground() -> u32 {
    FOREGROUND.load(Ordering::SeqCst)
}

#[cfg(any(mobile, feature = "testing"))]
fn advance_foreground() -> u32 {
    advance_while_idle(
        WRITING
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

#[cfg(any(mobile, feature = "testing"))]
fn advance_while_idle(idle: std::sync::RwLockWriteGuard<'_, ()>) -> u32 {
    let next = FOREGROUND.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    drop(idle);
    PAUSED.send_replace(());
    next
}

#[cfg(all(test, feature = "testing"))]
pub(crate) fn try_pause_shortcuts_for_test() -> bool {
    WRITING.try_write().map(advance_while_idle).is_ok()
}

/// Advance the native pause counter without a mobile event loop.
#[cfg(feature = "testing")]
pub fn pause_shortcuts_for_test() {
    advance_foreground();
}

/// The generation a shortcut takes from its palette.
#[cfg(feature = "testing")]
pub fn shortcut_generation_for_test() -> u32 {
    foreground()
}

#[cfg(mobile)]
pub(crate) fn pause_shortcuts(app: &tauri::AppHandle) {
    use tauri::Emitter as _;

    let next = advance_foreground();
    let _ = app.emit("kr://shortcut-paused", next);
}

/// The two native publications current when the view began reading an offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ContactQuote {
    pub(crate) contact: Uuid,
    pub(crate) host_revision: u64,
    pub(crate) session_revision: u64,
}

impl ContactQuote {
    pub(crate) const LOCAL: Self = Self {
        contact: Uuid::NIL,
        host_revision: 0,
        session_revision: 0,
    };
}

#[derive(Serialize)]
pub(crate) struct PaletteRead {
    #[serde(skip_serializing_if = "Option::is_none")]
    foreground: Option<u32>,
    #[serde(flatten)]
    contact: Option<ContactQuote>,
    #[serde(flatten)]
    answer: LaunchSurfaceAnswer,
}

impl PaletteRead {
    pub(crate) fn new(
        answer: LaunchSurfaceAnswer,
        generation: u32,
        contact: Option<ContactQuote>,
    ) -> Self {
        let served = matches!(answer, LaunchSurfaceAnswer::Served { .. });
        Self {
            foreground: served.then_some(generation),
            contact: contact.filter(|_| served),
            answer,
        }
    }
}

/// What a read of a launch surface came to, as the page is told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LaunchSurfaceAnswer {
    /// The worker answered.
    Served {
        /// What it answered.
        surface: ShellLaunchSurfaceResult,
    },
    /// The host is of a release that does not serve the read, or so is its session's worker.
    NotServed,
}

impl From<kr_client::LaunchSurfaceRead> for LaunchSurfaceAnswer {
    fn from(read: kr_client::LaunchSurfaceRead) -> Self {
        match read {
            kr_client::LaunchSurfaceRead::Served(surface) => Self::Served { surface },
            kr_client::LaunchSurfaceRead::NotServed => Self::NotServed,
        }
    }
}

/// What a read of the host's saved launch commands came to, as the page is told.
///
/// The answer holds the commands, which may name a secret, so it has no `Debug` that shows them.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LaunchCommandsAnswer {
    /// The host served the list.
    Served {
        /// The list as the host holds it, and its revision.
        list: ShellLaunchCommandsListResult,
    },
    /// The host is of a release that does not serve the list.
    NotServed,
    /// This connection does not hold the right to read the list.
    Refused,
}

impl From<kr_client::LaunchCommandsRead> for LaunchCommandsAnswer {
    fn from(read: kr_client::LaunchCommandsRead) -> Self {
        match read {
            kr_client::LaunchCommandsRead::Served(list) => Self::Served { list },
            kr_client::LaunchCommandsRead::NotServed => Self::NotServed,
            kr_client::LaunchCommandsRead::Refused => Self::Refused,
        }
    }
}

impl std::fmt::Debug for LaunchCommandsAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Served { .. } => "LaunchCommandsAnswer::Served",
            Self::NotServed => "LaunchCommandsAnswer::NotServed",
            Self::Refused => "LaunchCommandsAnswer::Refused",
        })
    }
}

/// A launch as the page presses it: the command to install, and the prompt generation and the
/// buffer revision of the read its button was drawn from.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "PagePress")]
pub struct Press {
    /// A phone shortcut and the original control take. Desktop actions have neither.
    pub(crate) shortcut: Option<(Shortcut, u64)>,
    /// What to install in the editor.
    pub command: LaunchCommand,
    /// The prompt generation the read named.
    pub expected_prompt_generation: PromptGeneration,
    /// The buffer revision the read named.
    pub expected_buffer_revision: EditorBufferRevision,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PagePress {
    #[serde(default, deserialize_with = "generation")]
    expected_foreground: Option<u32>,
    #[serde(default, deserialize_with = "number")]
    shortcut: Option<u64>,
    #[serde(default, deserialize_with = "contact_id")]
    expected_contact: Option<Uuid>,
    #[serde(default, deserialize_with = "number")]
    expected_take: Option<u64>,
    command: LaunchCommand,
    expected_prompt_generation: PromptGeneration,
    expected_buffer_revision: EditorBufferRevision,
}

impl TryFrom<PagePress> for Press {
    type Error = &'static str;
    fn try_from(value: PagePress) -> Result<Self, Self::Error> {
        let shortcut = Shortcut::read(
            value.expected_foreground,
            value.shortcut,
            value.expected_contact,
        )?;
        if shortcut.is_some() != value.expected_take.is_some() {
            return Err("a shortcut requires the original take");
        }
        Ok(Self {
            shortcut: shortcut.zip(value.expected_take),
            command: value.command,
            expected_prompt_generation: value.expected_prompt_generation,
            expected_buffer_revision: value.expected_buffer_revision,
        })
    }
}

impl Press {
    /// The launch for `session_id`.
    #[must_use]
    pub(crate) fn for_session(
        self,
        session_id: SessionId,
        current: u32,
    ) -> Option<ShellLaunchParams> {
        if self
            .shortcut
            .is_some_and(|(expected, _)| expected.foreground != current)
        {
            return None;
        }
        Some(ShellLaunchParams {
            session_id,
            command: self.command,
            expected_prompt_generation: self.expected_prompt_generation,
            expected_buffer_revision: self.expected_buffer_revision,
            after_input: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_queued_shortcut_cannot_cross_a_pause() {
        let session = SessionId::new(kr_ipc::new_uuid());
        let mut direct = json!({
            "command": {"arguments": ["example"]},
            "expected_prompt_generation": "5",
            "expected_buffer_revision": "2"
        });
        let mut pending = direct.clone();
        pending["expected_foreground"] = json!(7);
        pending["shortcut"] = json!(1);
        pending["expected_contact"] = json!(Uuid::NIL);
        pending["expected_take"] = json!(1);
        let queued: Press = serde_json::from_value(pending).unwrap();
        assert!(queued.clone().for_session(session, 8).is_none());
        let same = queued.for_session(session, 7).unwrap();
        let manual: Press = serde_json::from_value(direct.clone()).unwrap();
        assert_eq!(manual.for_session(session, 8), Some(same.clone()));
        direct["session_id"] = json!(session);
        assert_eq!(serde_json::to_value(same).unwrap(), direct);
    }
}
