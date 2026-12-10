//! The steps that make the host start by itself and keep a laptop awake: the login item, the boot
//! start, lingering and the stay-awake choice.
//!
//! Each step reads what is already done through a command of this program, asks with the answer
//! yes for a bare return (and so under `--yes`), and changes something only through one command
//! with one fixed argument list. Which questions show depends on the machine ([`super::start::Machine`]);
//! no refusal rests on it, since each command refuses root and a keyring host itself.

use kr_client::shown;
use kr_client::shown::Shown;
use serde::Deserialize;

use super::plan::Outcome;
use super::steps::{Call, Environment, Host, Ran, Surface, act};
use crate::linger::End;

/// The `login-item status` answer.
#[derive(Deserialize)]
struct LoginDocument {
    state: Option<String>,
}

/// The `host startup` answer: the boot choice and where the host keeps its keys.
#[derive(Deserialize)]
struct StartupDocument {
    startup: Option<StartupBody>,
}

#[derive(Deserialize)]
struct StartupBody {
    boot_start: Option<BootInfo>,
    definition: Option<DefinitionInfo>,
}

#[derive(Deserialize)]
struct BootInfo {
    keys: String,
    /// Whether a user service manager answers here; the command asks only where the boot choice is
    /// offered, and says nothing otherwise, which is taken as yes.
    #[serde(default)]
    manager: Option<bool>,
}

#[derive(Deserialize)]
struct DefinitionInfo {
    #[serde(default)]
    boot: bool,
    #[serde(default)]
    boot_enabled: bool,
}

/// The `host linger` answer.
#[derive(Deserialize)]
struct LingerDocument {
    linger: Option<String>,
}

/// The `host power` answer.
#[derive(Deserialize)]
struct PowerDocument {
    power: Option<PowerBody>,
}

#[derive(Deserialize)]
struct PowerBody {
    setting: Option<String>,
}

/// What `kr host startup --json` says of the boot choice, where it can be read.
struct Boot {
    keys: Option<String>,
    /// Whether a user service manager answers, where the answer was read.
    manager: bool,
    /// The record has the choice.
    chosen: bool,
    /// The manager, asked now, says the unit is enabled.
    enabled: bool,
}

fn read_boot(surface: &dyn Surface) -> Option<Boot> {
    let ran = surface.invoke(&Call::StartupShow);
    if !ran.ok {
        return None;
    }
    let body = serde_json::from_slice::<StartupDocument>(&ran.output)
        .ok()?
        .startup?;
    Some(Boot {
        manager: body
            .boot_start
            .as_ref()
            .is_none_or(|info| info.manager.unwrap_or(true)),
        keys: body.boot_start.map(|info| info.keys),
        chosen: body
            .definition
            .as_ref()
            .is_some_and(|definition| definition.boot),
        enabled: body
            .definition
            .is_some_and(|definition| definition.boot && definition.boot_enabled),
    })
}

/// Whether the login item is installed, as `login-item status` says.
fn login_item_installed(surface: &dyn Surface) -> bool {
    let ran = surface.invoke(&Call::LoginItemStatus);
    ran.ok
        && serde_json::from_slice::<LoginDocument>(&ran.output)
            .is_ok_and(|document| document.state.as_deref() == Some("installed"))
}

/// Whether the login item applies here (macOS and a Linux desktop) and is not installed. Where no
/// host has started on this account, nothing is read and the item is not there.
pub(super) fn login_item_has_work(host: &Host, surface: &dyn Surface) -> bool {
    (host.macos || host.machine.desktop)
        && (matches!(host.environment, Environment::Absent) || !login_item_installed(surface))
}

/// Installs the login item, on macOS and on a Linux desktop.
pub(super) fn login_item(host: &Host, surface: &dyn Surface) -> Outcome {
    if !(host.macos || host.machine.desktop) {
        surface.say(&Shown::said(
            "   no desktop session here, so there is no login item; on a Linux server the boot \
             start below starts the host at boot",
        ));
        return Outcome::NotNeeded;
    }
    if login_item_installed(surface) {
        surface.say(&Shown::said("   the login item is already installed"));
        return Outcome::AlreadyDone;
    }
    if host.macos {
        surface.say(&Shown::said(
            "   A Mac host serves only while someone is signed in to it.",
        ));
    }
    act(surface, &Call::LoginItemInstall)
}

/// Whether lingering is on, as `host linger` says.
fn linger_on(surface: &dyn Surface) -> bool {
    let ran = surface.invoke(&Call::LingerStatus);
    ran.ok
        && serde_json::from_slice::<LingerDocument>(&ran.output)
            .is_ok_and(|document| document.linger.as_deref() == Some("on"))
}

/// Whether the boot start has work here. It applies on Linux where a user service manager answers
/// and the host keeps its keys in the owner-only directory; the work is the choice itself, or
/// lingering where the choice stands. Where no host has started on this account its keys are not
/// recorded yet and nothing is read: a computer with no desktop session is taken to start at boot.
pub(super) fn boot_has_work(host: &Host, surface: &dyn Surface) -> bool {
    if host.macos {
        return false;
    }
    if matches!(host.environment, Environment::Absent) {
        return !host.machine.desktop;
    }
    let Some(boot) = read_boot(surface) else {
        return false;
    };
    if !boot.manager {
        return false;
    }
    if boot.chosen && boot.enabled {
        return !linger_on(surface);
    }
    boot.keys.as_deref() == Some("directory")
}

/// Starts the host at boot on Linux, where the first start recorded the owner-only directory.
pub(super) fn boot_start(host: &Host, surface: &dyn Surface) -> Outcome {
    if host.macos {
        surface.say(&Shown::said(
            "   macOS has no start at boot: the login item starts the host when you sign in",
        ));
        return Outcome::NotNeeded;
    }
    let Some(boot) = read_boot(surface) else {
        return Outcome::Pending(Shown::said(
            "the host's start could not be read; run `kr host startup` to see it, then `kr setup` again",
        ));
    };
    if boot.chosen && boot.enabled {
        surface.say(&Shown::said(
            "   the boot start is already chosen and enabled",
        ));
        return Outcome::AlreadyDone;
    }
    if !boot.manager {
        // Nothing to ask, and nothing the person can do here: the boot start is a unit of the
        // user's service manager, which does not answer.
        surface.say(&Shown::said(
            "   No user service manager answers on this computer (a container, or a system \
             without systemd), so there is no boot start to set up; nothing to do",
        ));
        return Outcome::NotNeeded;
    }
    if boot.chosen {
        // The record has the choice and the manager does not say the unit is enabled: an enable
        // that failed or was ended. It is asked for again, with its own yes.
        surface.say(&Shown::said(
            "   The boot start is chosen, but the service manager does not say that it is enabled, \
             so nothing starts the host at boot yet.",
        ));
    }
    match boot.keys.as_deref() {
        Some("directory") => {}
        Some("keyring") => {
            surface.say(&Shown::said(
                "   This host keeps its keys in the system's keyring, which opens only while you are \
                 signed in, so it cannot start at boot.",
            ));
            return Outcome::NotNeeded;
        }
        Some("not_chosen") => {
            return Outcome::Pending(Shown::said(
                "the host's first start left no record of where it keeps its keys; start the \
                 host (`kr host restart`), then run `kr setup` again",
            ));
        }
        _ => {
            return Outcome::Pending(Shown::said(
                "the record of where the host keeps its keys could not be read, so no boot start \
                 is offered; `kr host startup` shows what is wrong",
            ));
        }
    }
    act(surface, &Call::StartupBoot)
}

/// Turns lingering on after a boot start, where it is off.
pub(super) fn lingering(host: &Host, surface: &dyn Surface) -> Outcome {
    if host.macos || !read_boot(surface).is_some_and(|boot| boot.chosen && boot.enabled) {
        surface.say(&Shown::said(
            "   lingering matters only with the boot start, which is not chosen and enabled",
        ));
        return Outcome::NotNeeded;
    }
    if linger_on(surface) {
        surface.say(&Shown::said("   lingering is already on"));
        return Outcome::AlreadyDone;
    }
    let uid = host.machine.uid;
    // The command names the end that it reached, and setup says one sentence for each. A document
    // that cannot be read is an end of its own: it is never taken for success, and never for the
    // system's refusal.
    match enable_end(&surface.invoke(&Call::LingerEnable)) {
        Some(End::TurnedOnAndRecorded) => Outcome::Done,
        Some(End::AlreadyOn) => {
            surface.say(&Shown::said("   lingering is already on"));
            Outcome::AlreadyDone
        }
        Some(End::RefusedBySystem) => Outcome::Pending(shown!(
            "the system refused: ask an administrator to run `sudo loginctl enable-linger {}`, \
             then run `kr setup` again",
            uid
        )),
        Some(End::TakenBackRecord) => Outcome::Failed(Shown::said(
            "lingering was turned on and then off again, because kr host linger could not write \
             the record that it turned it on; `kr host linger --enable` shows why",
        )),
        Some(End::TakenBackUnreadable) => Outcome::Failed(Shown::said(
            "lingering was turned on and then off again, because the system did not say whether \
             it is on; `kr host linger` shows the setting",
        )),
        Some(End::TakingBackFailed) => Outcome::Failed(shown!(
            "lingering may be on with no record that kr host linger turned it on; to see it, run \
             `loginctl show-user {} --property=Linger`, and to turn it off, run `loginctl \
             disable-linger {}`",
            uid,
            uid
        )),
        None => Outcome::Failed(Shown::said(
            "setup could not read what `kr host linger --enable` did, so it does not know \
             whether lingering changed; `kr host linger` shows the setting",
        )),
    }
}

/// The `host linger --enable --json` answer: the end that the command reached.
#[derive(Deserialize)]
struct EnableDocument {
    end: Option<String>,
}

/// The end that the command named, where its answer holds one that agrees with how it ended: an
/// end that went well comes with success, any other with a failure.
fn enable_end(ran: &Ran) -> Option<End> {
    let document = serde_json::from_slice::<EnableDocument>(&ran.output).ok()?;
    let end = document.end.as_deref().and_then(End::of)?;
    let went_well = matches!(end, End::TurnedOnAndRecorded | End::AlreadyOn);
    (went_well == ran.ok).then_some(end)
}

/// Whether the power setting is chosen already, as `host power` says: false where no daemon answers.
fn power_chosen(ran: &Ran) -> bool {
    ran.ok
        && serde_json::from_slice::<PowerDocument>(&ran.output)
            .ok()
            .and_then(|document| document.power)
            .and_then(|power| power.setting)
            .is_some_and(|setting| setting != "off")
}

/// Whether staying awake has work here: a computer with a battery whose power setting is not chosen
/// yet. Where no host has started on this account nothing is read, and nothing is chosen.
pub(super) fn keep_awake_has_work(host: &Host, surface: &dyn Surface) -> bool {
    host.machine.battery
        && (matches!(host.environment, Environment::Absent)
            || !power_chosen(&surface.invoke(&Call::PowerShow)))
}

/// Keeps a computer with a battery awake on mains power, after the daemon runs.
pub(super) fn keep_awake(host: &Host, surface: &dyn Surface) -> Outcome {
    if !host.machine.battery {
        surface.say(&Shown::said("   this computer has no battery"));
        return Outcome::NotNeeded;
    }
    let ran = surface.invoke(&Call::PowerShow);
    if !ran.ok {
        return Outcome::Pending(Shown::said(
            "the host's daemon did not answer; run `kr host power --set mains_only` when it runs",
        ));
    }
    if power_chosen(&ran) {
        surface.say(&Shown::said("   the power setting is already chosen"));
        return Outcome::AlreadyDone;
    }
    // Setup keeps the computer awake on mains power only; the battery choice is the person's own.
    act(surface, &Call::PowerMains)
}
