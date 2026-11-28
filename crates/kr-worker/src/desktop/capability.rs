//! What may actually be done on a desktop, and how each answer was reached.
//!
//! Selecting a desktop is not evidence for anything. A session can be running in the user's own
//! graphical login and still be unable to take a screen image, because that needs an
//! operating-system permission granted per signed application, and the desktop selection does not
//! carry it. Section 3 says so outright, and this module is where that shows up as data: one
//! [`CapabilityRecord`] per capability, in the shared section 11 shape, each saying which state it
//! is in, what produced the answer and what a person is told when it is not available.
//!
//! # What a probe may do
//!
//! A probe here is bounded and disclosed, and it stays inside two rules from section 11: it never
//! mutates unrelated user data, and it declares its own effects. So the probes are platform
//! queries: is there a graphical login, which display server, is the facility installed and
//! executable, and what exactly is the facility. Nothing here changes a user's screen, clipboard
//! or input, and nothing here performs an operation that would ask the person at the machine for
//! an operating-system permission.
//!
//! That boundary is what the states are about. A platform query can refuse a capability outright:
//! there is no desktop, the tool is not installed, the screen is locked, this is a container.
//! What it cannot do is establish that a screen image can be taken or a keystroke delivered,
//! because on every platform the operation itself is the check. Those records therefore say
//! [`CapabilityState::NotTested`] and name what is missing: what establishes such a capability is
//! the tool in the session performing the operation, under the permissions the operating system
//! granted it, and until a check has done so this host holds no result for it.
//!
//! # What the display server changes
//!
//! On X11 a client that holds the display and its authority needs no further permission, so what
//! is left unestablished is only whether the display opens. On Wayland neither a screen image nor
//! synthetic input goes through the display server: capture is the compositor's own business and
//! injection needs a compositor-specific facility, so the answer depends on the compositor and the
//! tool together. A compositor that asks the user for a screen image each time is a
//! [`CapabilityState::PermissionRequired`] the platform itself establishes. That pair is what
//! [`decide_unix`] reads, and it is why two Linux hosts running the same distribution give
//! different answers.

use kr_protocol::desktop::{
    CapabilityEvidenceSource, CapabilityIdentity, CapabilityInvalidation, CapabilityRecord,
    CapabilityState, CapabilitySubject, DesktopAvailability, DesktopCapabilityReport,
    DesktopContext, DisplayServer, capabilities,
};
use kr_protocol::hostinfo::export::{ContentClass, Sentence};
use kr_protocol::ids::{CapabilityId, CapabilityRevision, EnvironmentId, SessionId};
use kr_protocol::scalars::{Nullable, U64};
use std::path::Path;

use super::probe::Deadline;

/// The version of the capability contracts this host writes records against.
pub const CAPABILITY_VERSION: u64 = 1;

/// What a capability answer came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// The state.
    pub state: CapabilityState,
    /// What produced it.
    pub evidence: CapabilityEvidenceSource,
    /// What a person is told, when the capability is not available: this host's words, with a
    /// facility's path and a compositor's name said as their class and length.
    pub reason: Option<Sentence>,
    /// The facility the answer is about, where one was found.
    pub tool: Option<String>,
}

impl Answer {
    /// An answer that refuses a capability, for a reason in this host's words.
    fn refused(
        state: CapabilityState,
        evidence: CapabilityEvidenceSource,
        reason: &'static str,
    ) -> Self {
        Self::refused_because(state, evidence, Sentence::new().stated(reason))
    }

    /// An answer that refuses a capability, for a reason composed here.
    const fn refused_because(
        state: CapabilityState,
        evidence: CapabilityEvidenceSource,
        reason: Sentence,
    ) -> Self {
        Self {
            state,
            evidence,
            reason: Some(reason),
            tool: None,
        }
    }
}

/// Builds the capability report for one desktop.
///
/// The revision is the caller's: it advances when the evidence can have changed, which a new
/// login, a changed profile and a changed permission all do. Every record carries it, so a caller
/// holding an earlier record can see that what it read has been superseded rather than taking a
/// stale answer for a current one.
#[must_use]
pub fn report(
    environment_id: EnvironmentId,
    session_id: Option<SessionId>,
    desktop: DesktopContext,
    revision: CapabilityRevision,
) -> DesktopCapabilityReport {
    let observed_at_ms = kr_ipc::now_ms();
    let subject = CapabilitySubject {
        environment_id,
        desktop_session_id: desktop.desktop_session_id.clone(),
        session_id: Nullable(session_id),
        application: Nullable::null(),
        terminal: Nullable::null(),
    };
    // In capability-name order, which is the order the shared namespace reads in.
    let names = [
        capabilities::ACCESSIBILITY,
        capabilities::APPLICATION_LAUNCH,
        capabilities::DISPLAY_SERVER,
        capabilities::INPUT_INJECTION,
        capabilities::SCREEN_CAPTURE,
    ];
    let records = names
        .into_iter()
        .filter_map(|name| {
            let (answer, identity) = identified(name, answer(name, &desktop));
            let capability = CapabilityId::new(name).ok()?;
            // The display server's record is about the server, not a binary: the protocol it
            // speaks is its schema and the compositor is the application it is about, so a
            // compositor or a protocol that changes changes the record as a replaced tool does.
            let server = name == capabilities::DISPLAY_SERVER;
            let subject = if server {
                CapabilitySubject {
                    application: desktop.compositor.clone(),
                    ..subject.clone()
                }
            } else {
                subject.clone()
            };
            Some(CapabilityRecord {
                capability,
                version: U64::new(CAPABILITY_VERSION),
                subject,
                revision,
                state: answer.state,
                evidence_source: answer.evidence,
                identity: CapabilityIdentity {
                    version: Nullable(identity),
                    binary: Nullable(answer.tool),
                    package: Nullable::null(),
                    schema: Nullable(server.then(|| desktop.display_server.as_str().to_owned())),
                    profile: Nullable::some(desktop.worker_profile),
                },
                invalidation: invalidation(name, desktop.display_server),
                disabled_reason: Nullable(answer.reason),
                observed_at_ms,
            })
        })
        .collect();
    DesktopCapabilityReport { desktop, records }
}

/// Returns an answer together with the identity of the facility it is about.
///
/// An answer about a facility this host cannot identify is not an answer. Section 11 requires the
/// record to name the exact thing the evidence is about, so that replacing the facility
/// invalidates it; a record that named a path and nothing else would go on describing whatever was
/// put there. So a facility that cannot be identified turns the answer into a refusal that says
/// so, and nothing is claimed about the capability.
///
/// A capability whose evidence does not turn on a binary identity has no file in it. The display
/// server is the one of those: the answer is about the server itself, which the platform names,
/// and there is no installed thing whose replacement could invalidate it.
fn identified(capability: &str, answer: Answer) -> (Answer, Option<Sentence>) {
    if capability == capabilities::DISPLAY_SERVER {
        return (answer, None);
    }
    let Some(tool) = answer.tool.as_deref() else {
        return (answer, None);
    };
    match facility_identity(tool) {
        Some(identity) => (answer, Some(identity)),
        None => {
            let reason = Sentence::new()
                .stated("this host could not identify ")
                .path(Path::new(tool))
                .stated(
                    " within the work a diagnostic may do, so nothing about this capability is \
                     established",
                );
            (
                Answer {
                    state: CapabilityState::TemporarilyUnavailable,
                    evidence: CapabilityEvidenceSource::PlatformQuery,
                    reason: Some(reason),
                    tool: answer.tool,
                },
                None,
            )
        }
    }
}

/// Returns what invalidates one capability's evidence on a display server.
///
/// A grant belongs to the signed application on macOS only, so only there can the operating system
/// change what a record says. No other platform has a grant that a finding of this host depends
/// on, and a record that listed one would claim an ending nothing can cause.
fn invalidation(capability: &str, display_server: DisplayServer) -> Vec<CapabilityInvalidation> {
    let mut triggers = vec![
        CapabilityInvalidation::DesktopGeneration,
        CapabilityInvalidation::WorkerProfile,
    ];
    if capability != capabilities::DISPLAY_SERVER {
        if display_server == DisplayServer::Quartz {
            triggers.push(CapabilityInvalidation::OsPermission);
        }
        triggers.push(CapabilityInvalidation::BinaryIdentity);
    }
    triggers
}

/// Answers one capability for one desktop.
///
/// The context is asked first, and it can only refuse: a container, a context with no graphical
/// login and a desktop that is not usable right now each end the question before any facility is
/// looked for. What is left is settled only where the desktop and the installed facility are the
/// whole of the condition, as they are for the display server and for launching an application;
/// a capability whose check is the operation itself is never answered available here.
#[must_use]
pub fn answer(capability: &str, desktop: &DesktopContext) -> Answer {
    if let Some(refusal) = context_refusal(capability, desktop) {
        return refusal;
    }
    // The display server is the one capability whose evidence turns on no binary: the answer is
    // about the server, which the record names by its protocol and its compositor.
    if capability == capabilities::DISPLAY_SERVER {
        return Answer {
            state: CapabilityState::QualifiedAvailable,
            evidence: CapabilityEvidenceSource::PlatformQuery,
            reason: None,
            tool: None,
        };
    }
    let tool = facility(capability, desktop.display_server);
    // Starting an application on a desktop this context is in needs no permission on any of these
    // platforms, but a launcher being there says nothing about whether an application starts. On
    // macOS the platform's own launcher is the whole of the operation, so its presence settles it.
    // Elsewhere only the check that starts an application establishes it, and until it has run the
    // record says it has not been checked.
    if capability == capabilities::APPLICATION_LAUNCH {
        if matches!(
            desktop.display_server,
            DisplayServer::X11 | DisplayServer::Wayland | DisplayServer::WindowsDesktop
        ) {
            return Answer::refused(
                CapabilityState::NotTested,
                CapabilityEvidenceSource::NotProbed,
                "not checked: the check has not started an application on this desktop, and no \
                 application it would start here is established",
            );
        }
        return match tool {
            Some(tool) => Answer {
                state: CapabilityState::QualifiedAvailable,
                evidence: CapabilityEvidenceSource::PlatformQuery,
                reason: None,
                tool: Some(tool),
            },
            None => Answer::refused(
                CapabilityState::MissingInstallation,
                CapabilityEvidenceSource::PlatformQuery,
                "no installed launcher on this host starts an application on this desktop",
            ),
        };
    }
    match desktop.display_server {
        DisplayServer::X11 | DisplayServer::Wayland | DisplayServer::Unknown => {
            decide_unix(capability, desktop, tool)
        }
        DisplayServer::Quartz => decide_macos(capability, tool),
        DisplayServer::WindowsDesktop => decide_windows(capability, tool),
        DisplayServer::None => Answer::refused(
            CapabilityState::TemporarilyUnavailable,
            CapabilityEvidenceSource::PlatformQuery,
            "this execution context is not in a graphical login session, so there is no desktop \
             to act on",
        ),
    }
}

/// Whether the execution context itself refuses a capability: a container, a context without a
/// graphical login session's access, a locked desktop, an ended one and one in the background.
///
/// The disclosed checks are performed only where this is false, and an answer they produced is
/// shown only where it is false, so a screen that has locked since is never reported as one that
/// can be captured.
///
/// A session that a user switch has moved off the screen is there and its processes run, but the
/// desktop it belongs to is not the one displayed, so a check that acts on it would take an image
/// of a screen nobody sees. The platform's own answer for such a session is not changed here.
#[must_use]
pub fn context_refuses(capability: &str, desktop: &DesktopContext) -> bool {
    context_refusal(capability, desktop).is_some()
        || (desktop.availability == DesktopAvailability::Background
            && capability != capabilities::DISPLAY_SERVER)
}

/// Returns the refusal the execution context itself produces, where there is one.
fn context_refusal(capability: &str, desktop: &DesktopContext) -> Option<Answer> {
    if !desktop.container.reaches_parent_desktop() {
        return Some(Answer::refused_because(
            CapabilityState::Incompatible,
            CapabilityEvidenceSource::PlatformQuery,
            Sentence::new()
                .stated("this session runs in a ")
                .stated(desktop.container.as_str())
                .stated(
                    " with its own process namespace and its own display; it does not reach the \
                     desktop of the machine hosting it",
                ),
        ));
    }
    if !desktop.is_desktop() || !desktop.graphic_access {
        // What a headless context means differs by platform, and the record says which one this
        // is. Where the platform puts every one of a user's processes in that user's own
        // interactive session, a headless worker is started on a desktop of its own and inherits
        // no access to the interactive one. That is not a boundary against a process of the same
        // account, which can still open the interactive desktop by name, so it would be untrue to
        // say the session cannot reach one.
        #[cfg(windows)]
        return Some(Answer::refused(
            CapabilityState::NotTested,
            CapabilityEvidenceSource::PlatformQuery,
            "this session is in the headless user profile: its worker is started on a desktop of \
             its own and inherits no access to the interactive desktop. This platform runs every \
             one of a user's processes in that user's own interactive session, and a process of \
             the same account can open the interactive desktop by name, so nothing here \
             establishes that the desktop cannot be reached",
        ));
        // On a Mac the state stays what it was: a headless worker is started in launchd's
        // background domain, which holds no graphical login's session, and this host does not
        // establish that a process of the same account cannot still ask launchd for the graphical
        // domain. A test build that holds a detached process keeps its daemon's launch context
        // instead, so the sentence names the shipped build.
        #[cfg(target_os = "macos")]
        return Some(Answer::refused(
            CapabilityState::TemporarilyUnavailable,
            CapabilityEvidenceSource::PlatformQuery,
            "this execution context has no graphical login session's access, which is what the \
             headless profile means: on a shipped build, a headless worker is started in \
             launchd's background domain, which holds no graphical login's session, and this host \
             does not establish that a process of the same account cannot still ask launchd for \
             the graphical domain",
        ));
        #[cfg(not(any(windows, target_os = "macos")))]
        return Some(Answer::refused(
            CapabilityState::TemporarilyUnavailable,
            CapabilityEvidenceSource::PlatformQuery,
            "this execution context has no graphical login session's access, which is what the \
             headless profile means",
        ));
    }
    // A desktop that is there and not usable right now is a separate fact from the session's
    // processes, which keep running. Naming the display server is still answerable; acting on the
    // screen is not.
    if desktop.availability == DesktopAvailability::Locked
        && capability != capabilities::DISPLAY_SERVER
    {
        return Some(Answer::refused(
            CapabilityState::TemporarilyUnavailable,
            CapabilityEvidenceSource::PlatformQuery,
            "the desktop is locked; the session and the processes it owns are unaffected",
        ));
    }
    if desktop.availability == DesktopAvailability::Ended {
        return Some(Answer::refused(
            CapabilityState::TemporarilyUnavailable,
            CapabilityEvidenceSource::PlatformQuery,
            "the login session this desktop belonged to has ended",
        ));
    }
    None
}

/// The answer on macOS.
///
/// Launching an application needs no privacy permission, so a present facility settles it. Screen
/// capture, input injection and the accessibility tree each need one that is granted per signed
/// application. Only the operation itself establishes it, and this answer is what stands where the
/// host holds no result of a check for it: before the first run, after a restart and after the
/// findings were withdrawn. So the record names the permission and says that the host holds no
/// result, which is true in each of those, and not that nothing was ever performed, which is not.
fn decide_macos(capability: &str, tool: Option<String>) -> Answer {
    let Some(tool) = tool else {
        return Answer::refused(
            CapabilityState::MissingInstallation,
            CapabilityEvidenceSource::PlatformQuery,
            "the platform facility this capability uses is not installed",
        );
    };
    if capability == capabilities::APPLICATION_LAUNCH {
        return Answer {
            state: CapabilityState::QualifiedAvailable,
            evidence: CapabilityEvidenceSource::PlatformQuery,
            reason: None,
            tool: Some(tool),
        };
    }
    let permission = match capability {
        capabilities::SCREEN_CAPTURE => "Screen & System Audio Recording",
        capabilities::INPUT_INJECTION | capabilities::ACCESSIBILITY => "Accessibility",
        _ => "a privacy permission",
    };
    // The input check is never performed, so a run cannot give a result for it and the sentence
    // does not send a person to one.
    let remedy = if capability == capabilities::INPUT_INJECTION {
        " per signed application. The desktop checks do not perform this operation, so this host \
         holds no result for it and nothing establishes it either way"
    } else {
        " per signed application. This host holds no result of the check for it, so nothing \
         establishes it either way. Run the desktop checks"
    };
    Answer {
        state: CapabilityState::NotTested,
        evidence: CapabilityEvidenceSource::NotProbed,
        reason: Some(
            Sentence::new()
                .stated("macOS grants ")
                .stated(permission)
                .stated(remedy),
        ),
        tool: Some(tool),
    }
}

/// The answer on Windows.
///
/// A process attached to an interactive logon session can start an application there. Taking an
/// image of that session's screen, and sending it input, act on whatever is on the screen, so
/// nothing here does either.
fn decide_windows(capability: &str, tool: Option<String>) -> Answer {
    let Some(tool) = tool else {
        return Answer::refused(
            CapabilityState::MissingInstallation,
            CapabilityEvidenceSource::PlatformQuery,
            "the platform facility this capability uses is not installed",
        );
    };
    if capability == capabilities::APPLICATION_LAUNCH {
        return Answer {
            state: CapabilityState::QualifiedAvailable,
            evidence: CapabilityEvidenceSource::PlatformQuery,
            reason: None,
            tool: Some(tool),
        };
    }
    Answer {
        state: CapabilityState::NotTested,
        evidence: CapabilityEvidenceSource::NotProbed,
        reason: Some(Sentence::new().stated(
            "nothing here has taken an image of this session's screen or sent it input, and \
             neither is something to try on a screen somebody may be looking at, so this is not \
             established either way",
        )),
        tool: Some(tool),
    }
}

/// The answer on X11, from the tool found and whether this process holds a display name.
///
/// This process is the control daemon, which is a service with no display of its own, and the
/// record is read in it. A display it does not hold is therefore not a permission a person grants
/// and not a finding about the desktop: what a worker's own context holds is what a check reads.
/// A display name is all that is read here. The authority that opens the display is not checked,
/// so the record does not say this process holds it.
///
/// With no tool, the screen capture says which tools it looked for, because they are the four that
/// a check of the screen image runs on X11 and a host with another tool installed, such as
/// `spectacle`, has none of them. Any other capability keeps the general sentence.
fn decide_x11(capability: &str, tool: Option<String>, holds_display_name: bool) -> Answer {
    match tool {
        Some(tool) if holds_display_name => Answer {
            state: CapabilityState::NotTested,
            evidence: CapabilityEvidenceSource::NotProbed,
            reason: Some(
                Sentence::new()
                    .stated(
                        "X11 grants this to a client that holds the display and its authority. \
                         This process holds a display name. This host holds no result of a \
                         check that opened the display with ",
                    )
                    .path(Path::new(&tool))
                    .stated(", so whether it opens is not established"),
            ),
            tool: Some(tool),
        },
        Some(tool) => Answer {
            state: CapabilityState::NotTested,
            evidence: CapabilityEvidenceSource::NotProbed,
            reason: Some(Sentence::new().stated(
                "this process holds no X11 display; a worker's own context is what a check reads",
            )),
            tool: Some(tool),
        },
        None => Answer::refused(
            CapabilityState::MissingInstallation,
            CapabilityEvidenceSource::PlatformQuery,
            if capability == capabilities::SCREEN_CAPTURE {
                "none of maim, import, scrot or xwd, the tools a check of the screen image runs \
                 on X11, is installed on this host"
            } else {
                "no installed tool on this host serves this capability on X11"
            },
        ),
    }
}

/// The answer on a Unix desktop, which depends on the display server and the tool together.
///
/// X11 hands a client that holds the display and its authority everything, so what is left
/// unestablished there is only whether the display opens: the record says so and names the tool.
/// Wayland hands it nothing. Capture goes through the compositor's own portal, injection through a
/// compositor-specific facility, and a tool built for one compositor family does not work on
/// another, so the answer turns on the compositor as well as the tool. A compositor that asks the
/// user for the operation each time is the one case the platform itself settles, and it settles it
/// as a permission the user grants rather than one a tool holds.
///
/// The tool's path and the compositor's name are what this host found rather than words of its
/// own, so a reason says each as its class and its length; the record's own `binary` names the
/// tool.
#[must_use]
pub fn decide_unix(capability: &str, desktop: &DesktopContext, tool: Option<String>) -> Answer {
    let compositor = desktop
        .compositor
        .as_ref()
        .map_or_else(String::new, |value| value.to_ascii_lowercase());
    // The compositor's name is what the platform supplied, so a reason says its class and length.
    let named_compositor = if compositor.is_empty() {
        Sentence::new().stated("this compositor")
    } else {
        Sentence::new().withheld(ContentClass::Name, &compositor)
    };
    match desktop.display_server {
        DisplayServer::X11 => decide_x11(capability, tool, holds_display_name()),
        DisplayServer::Wayland => match tool {
            Some(tool) => {
                let route = wayland_route(capability);
                let reason = match wayland_path(capability, &tool, &compositor) {
                    // The compositor implements the protocol this tool uses, so nothing stands in
                    // the way that a permission could remove. What is left is whether it works.
                    WaylandPath::Protocol => Sentence::new()
                        .sentence(&named_compositor)
                        .stated(" implements the protocol ")
                        .path(Path::new(&tool))
                        .stated(" uses for ")
                        .stated(route)
                        .stated(
                            ", so no per-use permission stands in the way. This host holds no \
                             result of a check for it",
                        ),
                    // The tool does not go through the compositor at all.
                    WaylandPath::Device => Sentence::new()
                        .path(Path::new(&tool))
                        .stated(" does not ask the compositor for ")
                        .stated(route)
                        .stated(
                            ": it goes through its own service and the input devices, which need \
                             their own permission. This host holds no result of a check for it",
                        ),
                    // Which route the pair takes is not something a name settles.
                    WaylandPath::Unqualified => Sentence::new()
                        .stated("on Wayland ")
                        .stated(route)
                        .stated(
                            " goes through the compositor rather than the display server, and \
                             whether ",
                        )
                        .sentence(&named_compositor)
                        .stated(" grants it to ")
                        .path(Path::new(&tool))
                        .stated(" or asks the user for it each time is not established here"),
                };
                Answer {
                    state: CapabilityState::NotTested,
                    evidence: CapabilityEvidenceSource::NotProbed,
                    reason: Some(reason),
                    tool: Some(tool),
                }
            }
            None => Answer::refused_because(
                CapabilityState::MissingInstallation,
                CapabilityEvidenceSource::PlatformQuery,
                if compositor.is_empty() {
                    Sentence::new()
                        .stated("no installed tool on this host serves this capability on Wayland")
                } else {
                    Sentence::new()
                        .stated("no installed tool on this host serves this capability on ")
                        .withheld(ContentClass::Name, &compositor)
                },
            ),
        },
        _ => Answer::refused(
            CapabilityState::NotTested,
            CapabilityEvidenceSource::NotProbed,
            "this host did not name the display server of the login session, so nothing \
             establishes what may be done on it",
        ),
    }
}

/// Returns what a capability goes through on Wayland.
///
/// Naming it is the difference between an answer a person can act on and a shrug: a screen image
/// and a keystroke are refused by different parts of a Wayland desktop, and the fix for one is not
/// the fix for the other.
fn wayland_route(capability: &str) -> &'static str {
    match capability {
        capabilities::SCREEN_CAPTURE => "a screen image",
        capabilities::INPUT_INJECTION => "synthetic input",
        capabilities::ACCESSIBILITY => "the accessibility tree",
        _ => "this capability",
    }
}

/// How one tool reaches one capability on a Wayland desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaylandPath {
    /// A Wayland protocol this compositor implements.
    Protocol,
    /// The tool's own service and the input devices, rather than the compositor.
    Device,
    /// Something this host cannot name from the compositor and the tool alone.
    Unqualified,
}

/// Returns how one tool would reach one capability on this compositor.
///
/// The routes a Wayland desktop offers are genuinely different, and which one a tool takes is a
/// property of the tool rather than of the capability: a permission prompt cannot supply a
/// protocol a compositor does not implement, and a tool that goes through the input devices is not
/// asking the compositor for anything at all.
///
/// The compositor alone does not settle it: the protocol route needs a compositor that implements
/// those protocols *and* a tool built against them, because a compositor that implements them does
/// nothing for a tool that asks its desktop's own service instead.
///
/// What this cannot do from a name is establish that a tool needs the user's permission each time.
/// A desktop's own capture service and its portal are different routes with the same command in
/// front of them, so the answer says the route is not established rather than blaming a
/// permission.
fn wayland_path(capability: &str, tool: &str, compositor: &str) -> WaylandPath {
    let tool = tool.rsplit('/').next().unwrap_or(tool);
    if DEVICE_TOOLS.iter().any(|known| tool.contains(known)) {
        return WaylandPath::Device;
    }
    if !wlroots(compositor) {
        return WaylandPath::Unqualified;
    }
    if capability == capabilities::ACCESSIBILITY {
        // The accessibility bus is not a Wayland protocol, so a compositor family says nothing
        // about it.
        return WaylandPath::Unqualified;
    }
    if !PROTOCOL_TOOLS.iter().any(|known| tool.contains(known)) {
        // The compositor family is qualified and this tool is not one built for it. A desktop's
        // own capture service and the portal are different routes, and which one this tool takes
        // is not something the compositor's name settles.
        return WaylandPath::Unqualified;
    }
    WaylandPath::Protocol
}

/// Tools that reach the input devices through their own service rather than the compositor.
const DEVICE_TOOLS: &[&str] = &["ydotool", "dotool"];

/// Tools built against the Wayland protocols the compositor family below implements.
///
/// The pair has to match, not just the compositor: a compositor that implements the screen-copy
/// and virtual-input protocols does nothing for a tool that asks its desktop's own service
/// instead. Naming both is what makes the answer about this host rather than about Wayland.
const PROTOCOL_TOOLS: &[&str] = &["grim", "grimblast", "wtype"];

/// Returns whether a compositor is one of the family whose protocols the protocol tools use.
///
/// These compositors implement the screen-copy and virtual-input protocols directly, so a tool
/// built against those protocols is not waiting on a permission. Both halves are checked: this
/// list is about the compositor and [`PROTOCOL_TOOLS`] is about the tool. A compositor that is not
/// on it leaves the answer unestablished rather than claimed either way.
pub(super) fn wlroots(compositor: &str) -> bool {
    ["sway", "river", "hyprland", "wayfire", "labwc", "niri"]
        .iter()
        .any(|known| compositor.contains(known))
}

/// Returns whether this process holds an X11 display name: a `DISPLAY` that is not blank. Its
/// authority is not read, because nothing here has checked that it opens the display.
fn holds_display_name() -> bool {
    names_a_display(std::env::var("DISPLAY").ok().as_deref())
}

/// Returns whether a value of `DISPLAY` is a display name: one that is set and not blank.
fn names_a_display(display: Option<&str>) -> bool {
    display.is_some_and(|value| !value.trim().is_empty())
}

/// Returns the first installed facility that serves one capability on this display server.
fn facility(capability: &str, display_server: DisplayServer) -> Option<String> {
    facility_in(
        capability,
        display_server,
        std::env::var_os("PATH").as_deref(),
    )
}

/// [`facility`], looking for a facility given by a bare name in `search` as the search path.
fn facility_in(
    capability: &str,
    display_server: DisplayServer,
    search: Option<&std::ffi::OsStr>,
) -> Option<String> {
    candidates(capability, display_server)
        .iter()
        .find_map(|candidate| installed_in(candidate, search))
}

/// Returns the facilities that serve one capability, most specific first.
fn candidates(capability: &str, display_server: DisplayServer) -> &'static [&'static str] {
    match (capability, display_server) {
        (capabilities::SCREEN_CAPTURE, DisplayServer::Quartz) => &["/usr/sbin/screencapture"],
        (capabilities::SCREEN_CAPTURE, DisplayServer::X11) => super::x11::PROGRAMS,
        (capabilities::SCREEN_CAPTURE, DisplayServer::Wayland) => {
            &["grim", "grimblast", "spectacle", "gnome-screenshot"]
        }
        (capabilities::SCREEN_CAPTURE, DisplayServer::WindowsDesktop) => &["powershell.exe"],
        (capabilities::INPUT_INJECTION, DisplayServer::Quartz) => &["/usr/bin/osascript"],
        (capabilities::INPUT_INJECTION, DisplayServer::X11) => &["xdotool", "xte"],
        (capabilities::INPUT_INJECTION, DisplayServer::Wayland) => &["wtype", "ydotool", "dotool"],
        (capabilities::INPUT_INJECTION, DisplayServer::WindowsDesktop) => &["powershell.exe"],
        (capabilities::ACCESSIBILITY, DisplayServer::Quartz) => &["/usr/bin/osascript"],
        (capabilities::ACCESSIBILITY, DisplayServer::X11 | DisplayServer::Wayland) => {
            &["accerciser", "dbus-send"]
        }
        (capabilities::ACCESSIBILITY, DisplayServer::WindowsDesktop) => &["powershell.exe"],
        (capabilities::APPLICATION_LAUNCH, DisplayServer::Quartz) => &["/usr/bin/open"],
        (capabilities::APPLICATION_LAUNCH, DisplayServer::X11 | DisplayServer::Wayland) => {
            &["gio", "xdg-open"]
        }
        (capabilities::APPLICATION_LAUNCH, DisplayServer::WindowsDesktop) => &["cmd.exe"],
        _ => &[],
    }
}

/// Returns the absolute path of an installed facility, where one is installed and runnable.
///
/// A candidate given as an absolute path is checked where it is. A bare name is looked for in the
/// execution context's own search path, because a facility installed for the user is as real as
/// one installed for everybody, and the search path is part of the context the session runs in.
/// A file that is not executable is not a facility: it would fail at the first attempt to run it.
///
/// The answer is always an absolute path, which is what is digested and what is run. An entry of the
/// search path that is not absolute, a relative one or an empty one, is skipped: it names a place
/// relative to the folder the lookup happens in, and a program started from the check's own folder
/// would be another file than the one found.
pub(super) fn installed_in(candidate: &str, search: Option<&std::ffi::OsStr>) -> Option<String> {
    let path = std::path::Path::new(candidate);
    if path.is_absolute() {
        return runnable(path).then(|| candidate.to_owned());
    }
    absolute_entries(search?)
        .map(|directory| directory.join(candidate))
        .find(|full| runnable(full))
        .map(|full| full.display().to_string())
}

/// The entries of a search path that name a place on their own: the absolute ones.
fn absolute_entries(search: &std::ffi::OsStr) -> impl Iterator<Item = std::path::PathBuf> + '_ {
    std::env::split_paths(search).filter(|entry| entry.is_absolute())
}

/// Returns whether a path is a file this context could run.
fn runnable(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Returns the identity of the file an answer was established about.
///
/// Section 11 requires the record to name the exact thing the answer was about, so that an
/// installed upgrade invalidates it rather than silently changing what the record describes. This
/// is the file's own contents, digested, together with the number of bytes digested: a replacement
/// at the same path is a different file here even when it kept the path, the length and the
/// timestamps.
///
/// The work is bounded twice over. The file is read a block at a time, so identifying it costs one
/// block of memory whatever its size, and the read stops once more than `MAX_IDENTIFIED` bytes
/// have been taken, so it reads at most that much plus the block that crossed the line. A file
/// with more than that in it has no identity here, and neither has one that cannot be read: both
/// are answered as the facility this host could not identify rather than as a facility described
/// by its metadata, because a length and a timestamp are what an installer keeps.
///
/// The bound is on the work and not on the clock, and that is deliberate rather than an omission.
/// How long reading those bytes takes is the filesystem's business, and a deadline would make the
/// answer depend on how busy the host was: a facility identified a moment ago and unidentifiable
/// now would advance the capability revision without anything about the facility having changed.
///
/// The digest is for noticing a change rather than for proving one: a capability record is
/// evidence about what is feasible, never authority, and nothing here signs it.
pub fn facility_identity(tool: &str) -> Option<Sentence> {
    identified_until(tool, || false)
}

/// [`facility_identity`], for a check that has a deadline: a file not digested by the time the
/// deadline has nothing left has no identity here.
///
/// The check's time is the one clock this takes: what the digest reads is the same as without it,
/// and it is cut short only where the check itself has run out of time.
pub(super) fn facility_identity_within(tool: &str, deadline: &Deadline) -> Option<Sentence> {
    identified_until(tool, || deadline.expired())
}

/// Digests a file a block at a time, and gives up where `over` says so between two blocks.
///
/// The file is opened without waiting and refused if it is not a regular file: a pipe opened for
/// reading waits for whoever is on its other end, and a path that names one has no identity to
/// give.
fn identified_until(tool: &str, over: impl Fn() -> bool) -> Option<Sentence> {
    use std::io::Read as _;

    let mut file = super::probe::open_without_waiting(std::path::Path::new(tool)).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut hasher = std::hash::DefaultHasher::new();
    let mut block = [0_u8; DIGEST_BLOCK];
    let mut digested: u64 = 0;
    loop {
        if over() {
            return None;
        }
        match file.read(&mut block) {
            Ok(0) => break,
            Ok(count) => {
                std::hash::Hasher::write(&mut hasher, &block[..count]);
                digested = digested.saturating_add(count as u64);
                if digested > MAX_IDENTIFIED {
                    return None;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(
        Sentence::new()
            .number(digested)
            .stated(" bytes, digest ")
            .hexadecimal(std::hash::Hasher::finish(&hasher)),
    )
}

/// How much of a facility is held in memory while it is being digested.
const DIGEST_BLOCK: usize = 64 * 1024;

/// The most of a facility this host reads to identify it.
///
/// Every facility in the table above is a few megabytes. Reading a bounded amount is what a
/// diagnostic can afford; reading a file that keeps growing is not, and a host that spent
/// unbounded time on a capability answer would be a host that stopped answering.
const MAX_IDENTIFIED: u64 = 64 * 1024 * 1024;

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::super::probe::Check;
    #[cfg(unix)]
    use super::super::routes::resolve;
    use super::*;
    use kr_protocol::desktop::{ContainerEnvironment, DesktopGenerationSource, DesktopSessionKind};
    use kr_protocol::identity::{BootIdentity, BootIdentitySource, WorkerProfile};
    use kr_protocol::ids::DesktopSessionId;
    use kr_protocol::scalars::{Bytes, Uuid};

    fn environment() -> EnvironmentId {
        EnvironmentId::new(Uuid::from_bytes([5; 16]))
    }

    fn desktop(server: DisplayServer, compositor: Option<&str>) -> DesktopContext {
        DesktopContext {
            desktop_session_id: Nullable::some(
                DesktopSessionId::new("test:uid=1:session=1:generation=1:boot=00").expect("a name"),
            ),
            kind: DesktopSessionKind::LinuxLogind,
            platform_session: Nullable::some("1".to_owned()),
            login_generation: Nullable::some(U64::new(1)),
            generation_source: DesktopGenerationSource::LinuxSessionLeader,
            os_user: "someone".to_owned(),
            uid: Nullable::some(U64::new(1_000)),
            boot_identity: BootIdentity {
                source: BootIdentitySource::LinuxBootId,
                value: Bytes::new(vec![0]),
            },
            graphic_access: true,
            remote: false,
            availability: DesktopAvailability::Available,
            container: ContainerEnvironment::Host,
            display_server: server,
            compositor: Nullable(compositor.map(str::to_owned)),
            worker_profile: WorkerProfile::DesktopBound,
        }
    }

    fn headless() -> DesktopContext {
        let mut context = desktop(DisplayServer::None, None);
        context.desktop_session_id = Nullable::null();
        context.kind = DesktopSessionKind::None;
        context.platform_session = Nullable::null();
        context.graphic_access = false;
        context.worker_profile = WorkerProfile::HeadlessUser;
        context
    }

    /// KR-REQ-03.29, S-1: what a check runs on a desktop is what its route resolves to. A desktop
    /// with no route for a check resolves it to nothing, whatever programs the search path holds:
    /// the candidates of the platform's own record are not what a check runs.
    #[cfg(unix)]
    #[test]
    fn a_check_resolves_to_the_tool_its_route_runs_and_to_nothing_without_one() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = std::env::temp_dir().join(format!("kr-tools-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&directory).expect("a directory of this test's own");
        for name in [
            "accerciser",
            "dbus-send",
            "gio",
            "xdg-open",
            "maim",
            "import",
            "scrot",
            "xwd",
            "spectacle",
            "grim",
            "grimblast",
            "gnome-screenshot",
            "powershell.exe",
            "cmd.exe",
        ] {
            let tool = directory.join(name);
            std::fs::write(&tool, b"a stand-in").expect("the tool");
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                .expect("makes it runnable");
        }
        let search = std::ffi::OsString::from(&directory);
        for (server, compositor) in [
            (DisplayServer::Wayland, "gnome"),
            (DisplayServer::WindowsDesktop, "dwm"),
        ] {
            for check in [
                Check::AccessibleElement,
                Check::ApplicationLaunch,
                Check::ScreenImage,
            ] {
                assert_eq!(
                    resolve(
                        check,
                        &desktop(server, Some(compositor)),
                        Some(search.as_os_str())
                    ),
                    None,
                    "{server:?} has no route for {check:?} yet, so it names no tool for it"
                );
            }
        }
        // A compositor of the wlroots family has a route for the screen image, and it names the
        // program that route runs and no other.
        let sway = desktop(DisplayServer::Wayland, Some("sway"));
        let operation = resolve(Check::ScreenImage, &sway, Some(search.as_os_str()))
            .expect("the wlroots family has a route for the screen image");
        assert_eq!(
            operation.program.named_path(),
            Some(format!("{}/grim", directory.display()).as_str()),
            "names grim and not grimblast"
        );
        for check in [Check::AccessibleElement, Check::ApplicationLaunch] {
            assert_eq!(
                resolve(check, &sway, Some(search.as_os_str())),
                None,
                "no route for {check:?}"
            );
        }
        // X11 names the first of its screen image tools that is installed, and no other check's.
        let x11 = desktop(DisplayServer::X11, Some("x"));
        let operation = resolve(Check::ScreenImage, &x11, Some(search.as_os_str()))
            .expect("X11 has a route for the screen image");
        assert_eq!(
            operation.program.named_path(),
            Some(format!("{}/maim", directory.display()).as_str()),
            "names maim, the first row, and no other tool"
        );
        for check in [Check::AccessibleElement, Check::ApplicationLaunch] {
            assert_eq!(
                resolve(check, &x11, Some(search.as_os_str())),
                None,
                "no route for {check:?}"
            );
        }
        #[cfg(target_os = "macos")]
        for (check, tool) in [
            (Check::ScreenImage, "/usr/sbin/screencapture"),
            (Check::AccessibleElement, "/usr/bin/osascript"),
            (Check::ApplicationLaunch, "/usr/bin/open"),
        ] {
            let operation = resolve(check, &desktop(DisplayServer::Quartz, Some("Aqua")), None)
                .expect("macOS has a route for the check");
            assert_eq!(
                operation.program.named_path(),
                Some(tool),
                "macOS runs {tool} for {check:?}"
            );
        }
        std::fs::remove_dir_all(&directory).expect("removes the test's directory");
    }

    /// KR-REQ-03.29, LP-8: a bare name is found only in an absolute entry of the search path, and
    /// the answer is an absolute path. A relative entry that reaches the tool's folder from the
    /// folder this lookup runs in finds nothing, and an absolute entry after it is still searched.
    #[cfg(unix)]
    #[test]
    fn a_relative_entry_of_the_search_path_finds_no_program() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = std::env::temp_dir().join(format!("kr-search-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&directory).expect("a directory of this test's own");
        let tool = directory.join("kr-stand-in");
        std::fs::write(&tool, b"a stand-in").expect("the tool");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
            .expect("makes it runnable");
        // The same folder as a relative path from wherever this lookup runs: up to the root, which
        // is where `..` stops, and down again.
        let relative = std::path::PathBuf::from("../".repeat(64)).join(
            directory
                .strip_prefix("/")
                .expect("a temporary folder is absolute"),
        );
        assert!(relative.is_relative());
        assert!(runnable(&relative.join("kr-stand-in")), "it does reach it");

        let found = tool.display().to_string();
        assert_eq!(
            installed_in("kr-stand-in", Some(directory.as_os_str())),
            Some(found.clone())
        );
        assert_eq!(
            installed_in("kr-stand-in", Some(relative.as_os_str())),
            None,
            "a relative entry names a place relative to the folder the lookup is in"
        );
        let both = std::env::join_paths([relative.as_path(), directory.as_path()]).expect("joins");
        assert_eq!(
            installed_in("kr-stand-in", Some(both.as_os_str())),
            Some(found),
            "the absolute entry after it is searched, and the answer is absolute"
        );
        std::fs::remove_dir_all(&directory).expect("removes the test's directory");
    }

    /// KR-REQ-03.29, LP-8: an empty entry of a search path, which a shell reads as the current
    /// folder, is not an entry that names a place: only the absolute entries are searched.
    #[cfg(unix)]
    #[test]
    fn an_empty_or_relative_entry_is_not_searched() {
        let search = std::ffi::OsString::from(":relative:/usr/bin::./here:/bin:");
        let entries: Vec<_> = absolute_entries(&search).collect();
        assert_eq!(
            entries,
            [
                std::path::PathBuf::from("/usr/bin"),
                std::path::PathBuf::from("/bin")
            ]
        );
    }

    /// KR-REQ-03.26, the part about selecting a macOS desktop: selecting a desktop alone never
    /// reports screen capture or input injection as available. Each is refused with a reason,
    /// whatever the platform's own facility is on this host, while the display server is nameable and
    /// launching an application is the launcher's own answer.
    #[test]
    fn selecting_a_desktop_never_reports_capture_or_injection_as_available() {
        let report = report(
            environment(),
            None,
            desktop(DisplayServer::Quartz, Some("Aqua")),
            CapabilityRevision::new(1),
        );
        for capability in [capabilities::SCREEN_CAPTURE, capabilities::INPUT_INJECTION] {
            let record = report.record(capability).expect("a record per capability");
            assert!(
                !record.state.is_available(),
                "{capability} was reported available on a desktop selection alone"
            );
            // Which refusal this is depends on whether the platform's own facility is installed
            // and identifiable, which differs between hosts: a facility this host identified
            // leaves the operation itself unestablished, and anything else is a refusal about the
            // facility. Neither of them is the capability being available on a desktop selection.
            assert_eq!(
                record.state == CapabilityState::NotTested,
                record.identity.version.is_present(),
                "{capability}: {record:?}"
            );
            assert_eq!(
                record.evidence_source == CapabilityEvidenceSource::NotProbed,
                record.identity.version.is_present(),
                "{capability}: {record:?}"
            );
            assert!(
                record.disabled_reason.is_present(),
                "{capability} says why it is unavailable"
            );
        }
        let server = report
            .record(capabilities::DISPLAY_SERVER)
            .expect("the display server is a capability of its own");
        assert!(server.state.is_available());
        // Launching an application on a desktop needs no permission on any of these platforms, so
        // the answer depends on the launcher: one this host found and identified is available, one
        // that is not installed is a missing installation, and one it found and could not identify
        // establishes nothing. Which of the three a host gives differs between hosts.
        let launch = report
            .record(capabilities::APPLICATION_LAUNCH)
            .expect("a record");
        assert!(
            matches!(
                launch.state,
                CapabilityState::QualifiedAvailable
                    | CapabilityState::MissingInstallation
                    | CapabilityState::TemporarilyUnavailable
            ),
            "{launch:?}"
        );
        assert_eq!(
            launch.state.is_available(),
            launch.identity.version.is_present(),
            "a launcher this host found and identified is the whole of that answer"
        );
    }

    /// KR-REQ-11.17: the platform answer a person reads where the host holds no result of a check,
    /// as it does before the first run, after a restart and after the findings were withdrawn. It
    /// says the host holds none, which is true in each of them, and where a run can give one it
    /// says to run the checks. The input check is never performed, so it is not told to run them.
    #[test]
    fn the_macos_answer_says_the_host_holds_no_result_of_the_check() {
        let tool = || Some("/usr/sbin/screencapture".to_owned());
        for capability in [capabilities::SCREEN_CAPTURE, capabilities::ACCESSIBILITY] {
            let answer = decide_macos(capability, tool());
            assert_eq!(answer.state, CapabilityState::NotTested);
            let said = answer.reason.expect("a reason").as_str().to_owned();
            assert!(
                said.contains("This host holds no result of the check for it"),
                "{capability}: {said}"
            );
            assert!(
                said.ends_with("Run the desktop checks"),
                "{capability}: {said}"
            );
        }
        let said = decide_macos(capabilities::INPUT_INJECTION, tool())
            .reason
            .expect("a reason")
            .as_str()
            .to_owned();
        assert!(said.contains("Accessibility"), "{said}");
        assert!(said.contains("do not perform this operation"), "{said}");
        assert!(!said.contains("Run the desktop checks"), "{said}");
    }

    /// KR-REQ-11.17: no answer that nothing performed says that nothing here ever performed the
    /// operation or read the permission. A run on this host has done the one, and a read of a
    /// permission is what the host does for the two it can read, so the sentence would be false
    /// after a run and after a withdrawal.
    #[test]
    fn no_unperformed_answer_claims_that_nothing_ever_performed_it() {
        let tool = || Some("/usr/bin/tool".to_owned());
        let names = [
            capabilities::ACCESSIBILITY,
            capabilities::APPLICATION_LAUNCH,
            capabilities::DISPLAY_SERVER,
            capabilities::INPUT_INJECTION,
            capabilities::SCREEN_CAPTURE,
        ];
        let mut answers = Vec::new();
        for name in names {
            answers.push(decide_macos(name, tool()));
            answers.push(decide_windows(name, tool()));
            answers.push(decide_x11(name, tool(), true));
            answers.push(decide_x11(name, tool(), false));
            for compositor in ["sway", "gnome-shell", "kwin_wayland", "weston"] {
                let desktop = desktop(DisplayServer::Wayland, Some(compositor));
                answers.push(decide_unix(name, &desktop, tool()));
                // A tool built for the compositor's protocols and a tool that goes through its
                // own service each have a sentence of their own, which the tool above never reaches.
                for qualified in ["/usr/bin/grim", "/usr/bin/ydotool"] {
                    answers.push(decide_unix(name, &desktop, Some(qualified.to_owned())));
                }
            }
        }
        let mut scanned = 0;
        let mut protocol = 0;
        let mut device = 0;
        for answer in &answers {
            if answer.evidence != CapabilityEvidenceSource::NotProbed {
                continue;
            }
            let said = answer.reason.as_ref().expect("a reason").as_str();
            if said.contains("so no per-use permission stands in the way") {
                protocol += 1;
            }
            if said.contains("which need their own permission") {
                device += 1;
            }
            // "Nothing here has ..." says that no check was ever made, which is untrue where a
            // withdrawal took a result the platform's answer now stands in for.
            for claim in [
                "has performed the operation",
                "reads the permission itself",
                "Nothing here has run it",
                "Nothing here has checked",
            ] {
                assert!(!said.contains(claim), "{claim}: {said}");
            }
            scanned += 1;
        }
        assert!(scanned >= 20, "the scan read {scanned} sentences");
        // The scan keeps its reach: a later change to the names or to the routes must not let it
        // skip the two sentences that only a qualified tool reaches.
        assert!(
            protocol > 0,
            "the scan read no sentence of a tool built for the compositor's protocols"
        );
        assert!(
            device > 0,
            "the scan read no sentence of a tool that goes through its own service"
        );
    }

    /// KR-REQ-03.26, the part about selecting a Windows desktop: whatever facility the host has,
    /// selecting a Windows desktop alone never reports screen capture, input injection or the
    /// accessibility tree as available, because nothing here takes an image of a screen somebody
    /// may be looking at or sends it input. Launching an application is the launcher's own answer,
    /// and no facility at all is a missing installation for every capability.
    #[test]
    fn selecting_a_windows_desktop_never_reports_capture_or_injection_as_available() {
        let tool = || Some(r"C:\Windows\System32\powershell.exe".to_owned());
        for capability in [
            capabilities::SCREEN_CAPTURE,
            capabilities::INPUT_INJECTION,
            capabilities::ACCESSIBILITY,
        ] {
            let answer = decide_windows(capability, tool());
            assert!(
                !answer.state.is_available(),
                "{capability} was reported available on a desktop selection alone: {answer:?}"
            );
            assert_eq!(answer.state, CapabilityState::NotTested, "{capability}");
            assert_eq!(answer.evidence, CapabilityEvidenceSource::NotProbed);
            assert!(answer.reason.is_some(), "{capability} says why");
        }
        let launch = decide_windows(capabilities::APPLICATION_LAUNCH, tool());
        assert!(launch.state.is_available(), "{launch:?}");
        for capability in [
            capabilities::SCREEN_CAPTURE,
            capabilities::INPUT_INJECTION,
            capabilities::ACCESSIBILITY,
            capabilities::APPLICATION_LAUNCH,
        ] {
            assert_eq!(
                decide_windows(capability, None).state,
                CapabilityState::MissingInstallation,
                "{capability} with no facility installed"
            );
        }
    }

    /// KR-REQ-03.26, the Windows desktop as the report gives it: the report is what reaches a
    /// caller, so this goes through it rather than through the Windows decision alone, which
    /// launching an application does not reach. Selecting the desktop reports the display server and
    /// never capture, injection or the accessibility tree as available, whatever the host has
    /// installed; launching is the launcher's own answer.
    #[cfg(windows)]
    #[test]
    fn the_report_for_a_windows_desktop_never_shows_capture_or_injection_as_available() {
        let report = report(
            environment(),
            None,
            desktop(DisplayServer::WindowsDesktop, None),
            CapabilityRevision::new(1),
        );
        for capability in [
            capabilities::SCREEN_CAPTURE,
            capabilities::INPUT_INJECTION,
            capabilities::ACCESSIBILITY,
        ] {
            let record = report.record(capability).expect("a record per capability");
            assert!(
                !record.state.is_available(),
                "{capability} was reported available on a desktop selection alone: {record:?}"
            );
            assert_eq!(
                record.state == CapabilityState::NotTested,
                record.identity.version.is_present(),
                "{capability}: a facility this host identified leaves the operation unestablished, \
                 and anything else is a refusal about the facility: {record:?}"
            );
            assert!(
                record.disabled_reason.is_present(),
                "{capability} says why it is unavailable"
            );
        }
        let server = report
            .record(capabilities::DISPLAY_SERVER)
            .expect("the display server is a capability of its own");
        assert!(server.state.is_available());
        let launch = report
            .record(capabilities::APPLICATION_LAUNCH)
            .expect("a record");
        assert_eq!(
            launch.state.is_available(),
            launch.identity.version.is_present(),
            "a launcher this host found and identified is the whole of that answer: {launch:?}"
        );
    }

    /// A path of this test's own, in this host's temporary directory.
    fn temporary(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "kalareach-facility-{name}-{}-{}",
            std::process::id(),
            kr_ipc::now_ms().get()
        ))
    }

    #[test]
    fn a_facility_this_host_cannot_identify_establishes_nothing() {
        let asked = |tool: &str| {
            identified(
                capabilities::SCREEN_CAPTURE,
                Answer {
                    state: CapabilityState::NotTested,
                    evidence: CapabilityEvidenceSource::NotProbed,
                    reason: None,
                    tool: Some(tool.to_owned()),
                },
            )
        };

        // A facility this host can read within its bound is identified by its contents. The
        // fixture is a file of this test's own making, because the answer depends on the file's
        // size and a file that came from somewhere else could be any size.
        let small = temporary("small");
        std::fs::write(&small, b"a facility").expect("a file");
        let (answer, identity) = asked(&small.display().to_string());
        let _ = std::fs::remove_file(&small);
        assert_eq!(answer.state, CapabilityState::NotTested);
        let identity = identity.expect("a facility this host read has an identity");
        assert!(identity.as_str().contains("digest"), "{identity}");
        assert!(identity.as_str().contains("10 bytes"), "{identity}");

        // One it cannot read has no identity, and an answer about a facility with no identity
        // would be an answer about whatever is at that path later.
        let (answer, identity) = asked("/this/path/holds/no/facility");
        assert_eq!(answer.state, CapabilityState::TemporarilyUnavailable);
        assert!(identity.is_none());
        assert!(
            answer
                .reason
                .as_ref()
                .is_some_and(|reason| reason.as_str().contains("could not identify")),
            "{answer:?}"
        );

        // And one larger than this host reads to identify it is the same answer. The file is made
        // by its length rather than by writing to it, so the test costs the reading and nothing
        // else.
        let large = temporary("large");
        std::fs::File::create(&large)
            .expect("a file")
            .set_len(MAX_IDENTIFIED + 1)
            .expect("a length");
        let (answer, identity) = asked(&large.display().to_string());
        let _ = std::fs::remove_file(&large);
        assert_eq!(answer.state, CapabilityState::TemporarilyUnavailable);
        assert!(identity.is_none(), "{identity:?}");
    }

    /// KR-REQ-03.29, R9: a path that names a pipe has no identity, and asking for it does not wait
    /// for somebody to write to the pipe.
    #[cfg(unix)]
    #[test]
    fn a_pipe_at_a_named_path_has_no_identity_and_is_not_waited_for() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let pipe = root.path().join("a-pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .expect("mkfifo runs")
                .success(),
            "a pipe"
        );
        let named = pipe.display().to_string();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(facility_identity(&named));
        });
        let answered = receiver.recv_timeout(std::time::Duration::from_secs(5));
        if answered.is_err() {
            // The case's own cleanup: a writer lets the reader that waited for one go.
            drop(std::fs::OpenOptions::new().write(true).open(&pipe));
        }
        assert_eq!(
            answered,
            Ok(None),
            "the digest waited for the other end of a pipe"
        );
    }

    /// KR-REQ-03.29, S-8: a program is digested inside the check's time, and one not digested by the
    /// time it is gone has no identity.
    #[test]
    fn a_digest_gives_up_where_the_checks_time_is_gone() {
        let file = temporary("digest-time");
        std::fs::write(&file, b"a program").expect("a file");
        let path = file.display().to_string();
        let with_time =
            facility_identity_within(&path, &Deadline::after(std::time::Duration::from_secs(60)));
        let without = facility_identity_within(&path, &Deadline::after(std::time::Duration::ZERO));
        let _ = std::fs::remove_file(&file);
        assert!(with_time.is_some(), "a digest with time to take it");
        assert!(
            without.is_none(),
            "a digest after the time was gone: {without:?}"
        );
    }

    #[test]
    fn a_container_says_it_cannot_control_the_desktop_of_the_machine_hosting_it() {
        for environment_kind in [ContainerEnvironment::Container, ContainerEnvironment::Wsl] {
            let mut context = desktop(DisplayServer::X11, Some("sway"));
            context.container = environment_kind;
            let report = report(environment(), None, context, CapabilityRevision::new(2));
            for record in &report.records {
                assert_eq!(
                    record.state,
                    CapabilityState::Incompatible,
                    "{} was not refused inside a {}",
                    record.capability,
                    environment_kind.as_str()
                );
                let reason = record
                    .disabled_reason
                    .as_ref()
                    .expect("a refusal says why")
                    .clone();
                assert!(
                    reason
                        .as_str()
                        .contains("does not reach the desktop of the machine hosting it"),
                    "{reason}"
                );
            }
        }
    }

    #[test]
    fn a_headless_context_has_no_desktop_capability_at_all() {
        let report = report(environment(), None, headless(), CapabilityRevision::new(3));
        assert_eq!(
            report.records.len(),
            5,
            "every capability still has a record"
        );
        for record in &report.records {
            assert!(!record.state.is_available(), "{}", record.capability);
            // What a headless context means differs by platform: on one that keeps every one of a
            // user's processes in that user's own session, nothing establishes that the desktop
            // cannot be reached either, and the record says so instead of claiming it cannot.
            assert!(
                matches!(
                    record.state,
                    CapabilityState::TemporarilyUnavailable | CapabilityState::NotTested
                ),
                "{}: {:?}",
                record.capability,
                record.state
            );
            assert!(record.disabled_reason.is_present());
        }
    }

    /// KR-REQ-03.24: on a Mac a headless record keeps its state, and its reason says where a
    /// shipped build starts the worker and what this host does not establish about a process of
    /// the same account, as the Windows record does for its own desktop.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_headless_record_on_a_mac_says_what_the_background_domain_does_not_establish() {
        let report = report(environment(), None, headless(), CapabilityRevision::new(3));
        let hedged: Vec<_> = report
            .records
            .iter()
            .filter_map(|record| record.disabled_reason.as_ref())
            .filter(|reason| reason.as_str().contains("headless profile"))
            .collect();
        assert!(!hedged.is_empty(), "a headless record names its profile");
        for reason in hedged {
            let reason = reason.as_str();
            assert!(
                reason.contains("on a shipped build, a headless worker is started in launchd's background domain"),
                "{reason}"
            );
            assert!(
                reason.contains(
                    "does not establish that a process of the same account cannot still ask launchd for the graphical domain"
                ),
                "{reason}"
            );
        }
        for record in &report.records {
            assert_eq!(
                record.state,
                CapabilityState::TemporarilyUnavailable,
                "{}: the state stays what it was",
                record.capability
            );
        }
    }

    #[test]
    fn a_locked_desktop_refuses_the_screen_and_keeps_the_session() {
        let mut context = desktop(DisplayServer::X11, Some("i3"));
        context.availability = DesktopAvailability::Locked;
        let report = report(environment(), None, context, CapabilityRevision::new(4));
        let capture = report
            .record(capabilities::SCREEN_CAPTURE)
            .expect("a record");
        assert_eq!(capture.state, CapabilityState::TemporarilyUnavailable);
        assert!(
            capture
                .disabled_reason
                .as_ref()
                .is_some_and(|reason| reason.as_str().contains("processes it owns are unaffected")),
            "a locked desktop is a separate fact from process life"
        );
        assert!(
            report
                .record(capabilities::DISPLAY_SERVER)
                .is_some_and(|record| record.state.is_available()),
            "the display server is still nameable while the screen is locked"
        );
    }

    /// KR-REQ-03.29, LX-5: the daemon builds the platform's records in its own process, which holds
    /// no display. An X11 context with a tool installed and no display in this process is not a
    /// permission a person grants and not a finding about the desktop: the record says this
    /// process holds none and that a worker's own context is what a check reads.
    #[test]
    fn kr_req_03_29_the_daemons_x11_record_without_a_display_is_not_a_permission() {
        let tool = Some("/usr/bin/maim".to_owned());
        let without = decide_x11(capabilities::SCREEN_CAPTURE, tool.clone(), false);
        assert_eq!(without.state, CapabilityState::NotTested);
        assert_eq!(without.evidence, CapabilityEvidenceSource::NotProbed);
        let reason = without.reason.expect("a reason").as_str().to_owned();
        assert!(
            reason.contains("this process holds no X11 display"),
            "{reason}"
        );
        assert!(
            reason.contains("a worker's own context is what a check reads"),
            "{reason}"
        );
        assert!(!reason.contains("permission"), "{reason}");
        assert_eq!(without.tool, tool);
        // With a display name the words say that this process holds a name and that this host holds
        // no result of a check that opened the display, and no tool is no installation.
        let with = decide_x11(capabilities::SCREEN_CAPTURE, tool, true);
        assert_eq!(with.state, CapabilityState::NotTested);
        let reason = with.reason.expect("a reason").as_str().to_owned();
        assert!(
            reason.contains("This process holds a display name."),
            "{reason}"
        );
        assert!(
            reason.contains("This host holds no result of a check that opened the display with "),
            "{reason}"
        );
        assert!(!reason.contains("holds both"), "{reason}");
        assert!(!reason.contains("this context"), "{reason}");
        let none = decide_x11(capabilities::SCREEN_CAPTURE, None, true);
        assert_eq!(none.state, CapabilityState::MissingInstallation);
        // What counts as a display name is `DISPLAY` and nothing else: an unset, an empty and a
        // blank value are none, and `HOME` or `XAUTHORITY` is no part of it.
        for (display, named) in [
            (None, false),
            (Some(""), false),
            (Some("  "), false),
            (Some(":0"), true),
        ] {
            assert_eq!(names_a_display(display), named, "{display:?}");
        }
    }

    /// KR-REQ-03.29, LX-17: the screen capture on an X11 host with none of the four tools says
    /// that none of them is installed and names them, so a host with only another tool is not told
    /// that no tool is installed. Another capability keeps the general sentence.
    #[test]
    fn kr_req_03_29_the_x11_screen_record_with_no_tool_names_the_four_the_check_runs() {
        let words = |capability: &str| {
            decide_x11(capability, None, true)
                .reason
                .expect("a reason")
                .as_str()
                .to_owned()
        };
        let capture = words(capabilities::SCREEN_CAPTURE);
        assert_eq!(
            capture,
            "none of maim, import, scrot or xwd, the tools a check of the screen image runs on \
             X11, is installed on this host"
        );
        // The four are the tools the platform record looks for.
        for tool in candidates(capabilities::SCREEN_CAPTURE, DisplayServer::X11) {
            assert!(capture.contains(tool), "{tool}: {capture}");
        }
        assert_eq!(
            words(capabilities::INPUT_INJECTION),
            "no installed tool on this host serves this capability on X11"
        );
    }

    /// KR-REQ-03.29, LX-1: the platform's own record looks for the tools the check runs.
    #[test]
    fn kr_req_03_29_the_platform_record_looks_for_the_x11_tools_the_check_runs() {
        assert_eq!(
            candidates(capabilities::SCREEN_CAPTURE, DisplayServer::X11),
            ["maim", "import", "scrot", "xwd"]
        );
    }

    /// KR-REQ-03.26: the Linux results distinguish X11, Wayland and the compositor and tool
    /// combinations. X11 with a tool, a wlroots compositor with its tool, a compositor whose route
    /// this host cannot name and Wayland with nothing installed each give a different answer, none
    /// of them reports the capability as available, and each says why without naming the
    /// compositor or the tool as itself.
    #[test]
    fn the_linux_answer_distinguishes_x11_wayland_and_the_compositor_and_tool_pair() {
        // X11 with a tool present: the display server grants this to any client that holds the
        // display, so the only thing left is whether the display opens.
        let x11 = decide_unix(
            capabilities::INPUT_INJECTION,
            &desktop(DisplayServer::X11, Some("i3")),
            Some("/usr/bin/xdotool".to_owned()),
        );
        // Wayland on a compositor whose own protocols the tool uses.
        let wlroots = decide_unix(
            capabilities::INPUT_INJECTION,
            &desktop(DisplayServer::Wayland, Some("sway")),
            Some("/usr/bin/wtype".to_owned()),
        );
        // The same operation on a compositor whose route for it this host cannot name.
        let portal = decide_unix(
            capabilities::SCREEN_CAPTURE,
            &desktop(DisplayServer::Wayland, Some("GNOME")),
            Some("/usr/bin/gnome-screenshot".to_owned()),
        );
        // Wayland with nothing installed for it.
        let bare = decide_unix(
            capabilities::SCREEN_CAPTURE,
            &desktop(DisplayServer::Wayland, Some("KDE")),
            None,
        );

        // None of the four claims the capability is available: nothing here runs the operation.
        for answer in [&x11, &wlroots, &portal, &bare] {
            assert!(
                !answer.state.is_available(),
                "a tool on a disk is not a capability: {answer:?}"
            );
            assert!(answer.reason.is_some(), "{answer:?}");
        }
        // And each of the four says something different about why. The compositor's name and the
        // tool's path are what this host found, so a reason says each as its class and its length
        // and never as itself.
        let said = |reason: &Option<Sentence>| {
            reason
                .as_ref()
                .map(|reason| reason.as_str().to_owned())
                .unwrap_or_default()
        };
        let name = |value: &str| kr_protocol::hostinfo::export::withheld(ContentClass::Name, value);
        let path = |value: &str| kr_protocol::hostinfo::export::withheld(ContentClass::Path, value);
        assert_eq!(portal.state, CapabilityState::NotTested);
        let reason = said(&portal.reason);
        assert!(
            reason.contains(&name("gnome"))
                && reason.contains(&path("/usr/bin/gnome-screenshot"))
                && reason.contains("screen image")
                && reason.contains("not established"),
            "an answer a tool's name cannot settle says the compositor, the tool and the \
             operation, and says it is not established: {reason}"
        );
        assert_eq!(bare.state, CapabilityState::MissingInstallation);
        let reason = said(&bare.reason);
        assert!(reason.contains(&name("kde")), "{reason}");
        assert_eq!(wlroots.state, CapabilityState::NotTested);
        let reason = said(&wlroots.reason);
        assert!(
            reason.contains(&name("sway"))
                && reason.contains(&path("/usr/bin/wtype"))
                && reason.contains("synthetic input"),
            "a wlroots answer says the compositor, the tool and the operation: {reason}"
        );
        for reason in [&portal.reason, &bare.reason, &wlroots.reason, &x11.reason] {
            let reason = said(reason);
            for found in ["gnome", "kde", "sway", "/usr/bin/"] {
                assert!(!reason.contains(found), "{found} in {reason}");
            }
        }
        // The X11 answer depends on whether this context holds a display, which a test host may
        // not. Both answers are about X11 and neither is the Wayland one.
        assert!(
            matches!(
                x11.state,
                CapabilityState::NotTested | CapabilityState::PermissionRequired
            ),
            "{x11:?}"
        );
        assert!(
            x11.reason
                .as_ref()
                .is_some_and(|reason| reason.as_str().contains("X11")
                    || reason.as_str().contains("X server")),
            "an X11 answer says it is about X11: {x11:?}"
        );
    }

    #[test]
    fn every_record_names_what_makes_it_stale() {
        let report = report(
            environment(),
            None,
            desktop(DisplayServer::Quartz, Some("Aqua")),
            CapabilityRevision::new(9),
        );
        for record in &report.records {
            assert_eq!(record.revision, CapabilityRevision::new(9));
            assert!(
                record
                    .invalidation
                    .contains(&CapabilityInvalidation::DesktopGeneration),
                "a new login invalidates {}",
                record.capability
            );
            assert!(
                record
                    .invalidation
                    .contains(&CapabilityInvalidation::WorkerProfile),
                "a changed profile invalidates {}",
                record.capability
            );
            assert_eq!(
                record.identity.profile.as_ref().copied(),
                Some(WorkerProfile::DesktopBound),
                "the record says which profile it was established under"
            );
        }
        let capture = report
            .record(capabilities::SCREEN_CAPTURE)
            .expect("a record");
        assert!(
            capture
                .invalidation
                .contains(&CapabilityInvalidation::OsPermission),
            "a permission change invalidates a permission-gated capability"
        );
    }

    /// KR-REQ-03.29, S-7: off macOS a launcher being present is not a success, because only the
    /// check that starts an application establishes it; the record says it was not checked.
    #[test]
    fn the_platform_launch_record_off_macos_is_not_a_success_by_presence() {
        for (server, compositor) in [
            (DisplayServer::X11, "x"),
            (DisplayServer::Wayland, "sway"),
            (DisplayServer::WindowsDesktop, "dwm"),
        ] {
            let answer = answer(
                capabilities::APPLICATION_LAUNCH,
                &desktop(server, Some(compositor)),
            );
            assert_eq!(answer.state, CapabilityState::NotTested, "{server:?}");
            assert_eq!(
                answer.evidence,
                CapabilityEvidenceSource::NotProbed,
                "{server:?}"
            );
            assert!(
                answer
                    .reason
                    .as_ref()
                    .is_some_and(|reason| reason.as_str().starts_with("not checked: ")),
                "{server:?}"
            );
        }
        #[cfg(target_os = "macos")]
        assert_eq!(
            answer(
                capabilities::APPLICATION_LAUNCH,
                &desktop(DisplayServer::Quartz, Some("Aqua"))
            )
            .state,
            CapabilityState::QualifiedAvailable,
            "macOS keeps the launcher's own answer"
        );
    }

    /// KR-REQ-03.29, S-11, the platform's side: a grant belongs to the signed application on
    /// macOS only, so no other platform's record lists a permission as what ends it.
    #[test]
    fn only_a_macos_record_lists_a_permission_as_what_ends_it() {
        for (server, compositor, listed) in [
            (DisplayServer::Quartz, "Aqua", true),
            (DisplayServer::X11, "x", false),
            (DisplayServer::Wayland, "sway", false),
            (DisplayServer::WindowsDesktop, "dwm", false),
        ] {
            let report = report(
                environment(),
                None,
                desktop(server, Some(compositor)),
                CapabilityRevision::new(1),
            );
            let server_name = capabilities::DISPLAY_SERVER;
            for record in &report.records {
                let has = record
                    .invalidation
                    .contains(&CapabilityInvalidation::OsPermission);
                assert_eq!(
                    has,
                    listed && record.capability.as_str() != server_name,
                    "{server:?} {}",
                    record.capability
                );
            }
        }
    }

    /// KR-REQ-03.26, the part about the compositor: the display-server record is a different
    /// record for X11, for Wayland and for each Wayland compositor; it names no binary, and no other
    /// record names the compositor.
    #[test]
    fn the_display_server_record_names_no_binary_and_changes_with_its_compositor() {
        // A record in the form two reports are compared in: everything but the revision and the
        // moment it was observed, which is how the daemon decides whether the evidence changed.
        let server = |context: DesktopContext| {
            let report = report(environment(), None, context, CapabilityRevision::new(1));
            let mut record = report
                .record(capabilities::DISPLAY_SERVER)
                .expect("the display server is a capability of its own")
                .clone();
            record.revision = CapabilityRevision::new(0);
            record.observed_at_ms = kr_protocol::scalars::TimestampMs::new(0);
            record
        };
        let sway = server(desktop(DisplayServer::Wayland, Some("sway")));
        let gnome = server(desktop(DisplayServer::Wayland, Some("gnome")));
        let x11 = server(desktop(DisplayServer::X11, Some("sway")));
        for record in [&sway, &gnome, &x11] {
            // A field named for a binary names one or nothing, and there is no binary here.
            assert!(!record.identity.binary.is_present(), "{record:?}");
            assert!(!record.identity.version.is_present(), "{record:?}");
        }
        // The compositor is the application the record is about, and the protocol the server
        // speaks is its schema.
        assert_eq!(
            sway.subject.application.as_ref().map(String::as_str),
            Some("sway")
        );
        assert_eq!(
            sway.identity.schema.as_ref().map(String::as_str),
            Some("wayland")
        );
        assert_eq!(
            x11.identity.schema.as_ref().map(String::as_str),
            Some("x11")
        );
        // So a compositor that changed, and a display server that changed, are each a record that
        // changed, and the daemon moves the revision it stamps on the report.
        assert_ne!(sway, gnome);
        assert_ne!(sway, x11);
        // The compositor is not the application any other record is about.
        let report = report(
            environment(),
            None,
            desktop(DisplayServer::Wayland, Some("sway")),
            CapabilityRevision::new(1),
        );
        for record in &report.records {
            if record.capability.as_str() != capabilities::DISPLAY_SERVER {
                assert!(!record.subject.application.is_present(), "{record:?}");
                assert!(!record.identity.schema.is_present(), "{record:?}");
            }
        }
    }

    #[test]
    fn an_absolute_facility_is_checked_where_it_is() {
        assert!(installed_in("/definitely/not/here", None).is_none());
        let shell = crate::testing::posix_shell();
        assert!(
            installed_in(&shell, None).is_some(),
            "this host has a shell"
        );
    }
}
