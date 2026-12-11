//! The steps that make the host start by itself and keep a laptop awake: the login item, the boot
//! start, lingering and the stay-awake choice.
//!
//! Each step reads what is already done through a command of this program, asks nothing (the run
//! asks once, at its opening), and changes something only through one command with one fixed
//! argument list. Which steps have work depends on the machine ([`super::start::Machine`]); no
//! refusal rests on it, since each command refuses root and a keyring host itself.

use kr_client::shown;
use kr_client::shown::Shown;
use serde::Deserialize;

use super::course::Go;
use super::plan::{Outcome, Record, Step};
use super::steps::{
    Call, Environment, Host, Ran, Surface, Unread, act, not_in_the_course, run_action, unread,
};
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

/// The `host power` answer: whether the host's configuration declares a setting. The setting
/// itself reads `off` for the default and for a chosen `off` alike, so it says nothing of a choice.
/// The member is `null` where the configuration could not be read.
#[derive(Deserialize)]
struct PowerDocument {
    setting_declared: Option<bool>,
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

/// Whether the login item is installed, as `login-item status` says: what the read wrote on its
/// errors where the command failed or its answer holds no state. A status that cannot be read is
/// not "not installed".
fn login_item_installed(surface: &dyn Surface) -> Result<bool, Unread> {
    let ran = surface.invoke(&Call::LoginItemStatus);
    if !ran.ok {
        return Err(Unread::of(&ran));
    }
    let state = serde_json::from_slice::<LoginDocument>(&ran.output)
        .ok()
        .and_then(|document| document.state)
        .ok_or_else(|| Unread::of(&ran))?;
    Ok(state == "installed")
}

/// Whether the login item applies here (macOS and a Linux desktop) and is not installed. Where no
/// host has started on this account, nothing is read and the item is not there. A status that
/// cannot be read is no work: the step then says that it could not read it.
pub(super) fn login_item_has_work(host: &Host, surface: &dyn Surface) -> bool {
    (host.macos || host.machine.desktop)
        && (matches!(host.environment, Environment::Absent)
            || login_item_installed(surface) == Ok(false))
}

/// Installs the login item, on macOS and on a Linux desktop.
pub(super) fn login_item(host: &Host, surface: &dyn Surface, go: Option<Go>) -> Outcome {
    if !(host.macos || host.machine.desktop) {
        return Outcome::NotNeeded;
    }
    match login_item_installed(surface) {
        Ok(true) => return Outcome::AlreadyDone,
        Err(why) => {
            why.show(surface);
            return unread(&Call::LoginItemStatus);
        }
        Ok(false) => {}
    }
    let Some(go) = go else {
        return not_in_the_course(Call::LoginItemInstall.retry());
    };
    act(surface, &Call::LoginItemInstall, go)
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
/// recorded yet and nothing is read: a computer with no desktop session is taken to start at boot,
/// but only where this run starts the host (`starting`), as the power step's work is. A run that
/// starts none has no boot start to make: the later read would make the host's identity.
pub(super) fn boot_has_work(host: &Host, surface: &dyn Surface, starting: bool) -> bool {
    if host.macos {
        return false;
    }
    if matches!(host.environment, Environment::Absent) {
        return starting && !host.machine.desktop;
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

/// Whether the person turned off what an earlier run did for the boot pair: the record holds the
/// boot start and it does not stand now, or the record holds lingering and it is off now. A half
/// whose work an earlier run did not do is not turned off, and a pair that the record does not hold
/// is taken again. Nothing is read where no identity is recorded: the record of an earlier run says
/// nothing of the host that stands now.
pub(super) fn boot_pair_turned_off(host: &Host, surface: &dyn Surface, record: &Record) -> bool {
    if matches!(host.environment, Environment::Absent) {
        return false;
    }
    (record.holds(Step::Boot)
        && !read_boot(surface).is_some_and(|boot| boot.chosen && boot.enabled))
        || (record.holds(Step::Linger) && !linger_on(surface))
}

/// Starts the host at boot on Linux, where the first start recorded the owner-only directory.
pub(super) fn boot_start(host: &Host, surface: &dyn Surface, go: Option<Go>) -> Outcome {
    if host.macos {
        return Outcome::NotNeeded;
    }
    let Some(boot) = read_boot(surface) else {
        return Outcome::Pending(Shown::said(
            "the host's start could not be read; run `kr host startup` to see it, then `kr setup` again",
        ));
    };
    if boot.chosen && boot.enabled {
        return Outcome::AlreadyDone;
    }
    // Where no user service manager answers (a container, or a system without systemd) there is no
    // boot start to make: it is a unit of that manager. Where the record has the choice and the
    // manager does not say that the unit is enabled, an enable failed or was ended, and it is made
    // again.
    if !boot.manager {
        return Outcome::NotNeeded;
    }
    match boot.keys.as_deref() {
        Some("directory") => {}
        // A keyring opens only while the person is signed in, so the host cannot start at boot.
        Some("keyring") => return Outcome::NotNeeded,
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
    let Some(go) = go else {
        return not_in_the_course(Call::StartupBoot.retry());
    };
    act(surface, &Call::StartupBoot, go)
}

/// Turns lingering on after a boot start, where it is off.
pub(super) fn lingering(host: &Host, surface: &dyn Surface, go: Option<Go>) -> Outcome {
    // Lingering matters only with the boot start, which has to be chosen and enabled.
    if host.macos || !read_boot(surface).is_some_and(|boot| boot.chosen && boot.enabled) {
        return Outcome::NotNeeded;
    }
    if linger_on(surface) {
        return Outcome::AlreadyDone;
    }
    let Some(go) = go else {
        return not_in_the_course(Call::LingerEnable.retry());
    };
    let uid = host.machine.uid;
    // The command names the end that it reached, and setup says one sentence for each. A document
    // that cannot be read is an end of its own: it is never taken for success, and never for the
    // system's refusal. The document stands on the command's output alone; a failure shows what the
    // command printed on both of its streams, as every other step does.
    match enable_end(&run_action(surface, &Call::LingerEnable, go)) {
        Some(End::TurnedOnAndRecorded) => Outcome::Done,
        Some(End::AlreadyOn) => Outcome::AlreadyDone,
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

/// Whether the host's configuration declares a power setting, as `host power` says, a declared
/// `off` included: nothing where no daemon answers, the answer is not the document, or the
/// configuration could not be read. An unread configuration is not the default, and setup leaves
/// the setting as it is.
fn power_declared(ran: &Ran) -> Option<bool> {
    if !ran.ok {
        return None;
    }
    serde_json::from_slice::<PowerDocument>(&ran.output)
        .ok()?
        .setting_declared
}

/// Whether staying awake has work here: a computer with a battery whose power setting is not chosen
/// yet. The setting is the daemon's to read and to change. Where the daemon answers (`daemon`) the
/// setting is read; where none answers, the step has work only where this run starts the daemon
/// (`starting`), and it reads again then. A run that starts no daemon cannot keep the computer
/// awake, so it has no line for it. An answer that says the configuration could not be read is no
/// work: the run takes no step for it, and the step says that it could not read the setting and
/// changes nothing.
pub(super) fn keep_awake_has_work(
    host: &Host,
    surface: &dyn Surface,
    daemon: bool,
    starting: bool,
) -> bool {
    host.machine.battery
        && if daemon {
            power_work_in(&surface.invoke(&Call::PowerShow))
        } else {
            starting
        }
}

/// Whether what `host power` said leaves the setting to be made: a read that failed does, and an
/// answer does only where it says that no value is declared.
fn power_work_in(ran: &Ran) -> bool {
    !ran.ok || power_declared(ran) == Some(false)
}

/// Keeps a computer with a battery awake on mains power, after the daemon runs. Where no identity is
/// recorded (`no_identity`: nothing has started, here or in this run) nothing is read, since the read
/// would make the identity.
pub(super) fn keep_awake(
    host: &Host,
    surface: &dyn Surface,
    no_identity: bool,
    go: Option<Go>,
) -> Outcome {
    if !host.machine.battery {
        return Outcome::NotNeeded;
    }
    if no_identity {
        return Outcome::Pending(shown!(
            "the host has not started, so the power setting was not read; run `{}` when it runs",
            Call::PowerMains.retry()
        ));
    }
    let ran = surface.invoke(&Call::PowerShow);
    if !ran.ok {
        return Outcome::Pending(Shown::said(
            "the host's daemon did not answer; run `kr host power --set mains_only` when it runs",
        ));
    }
    match power_declared(&ran) {
        // A value that the person set stays, `off` too.
        Some(true) => Outcome::AlreadyDone,
        // Setup keeps the computer awake on mains power only; the battery choice is the person's
        // own.
        Some(false) => match go {
            Some(go) => act(surface, &Call::PowerMains, go),
            None => not_in_the_course(Call::PowerMains.retry()),
        },
        // The configuration could not be read: it may declare a value, so nothing is chosen over it.
        None => Outcome::Pending(shown!(
            "could not read the power setting, so it was left as it is; run `{}` when you can",
            Call::PowerShow.retry()
        )),
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::hostinfo::configuration;
    use kr_protocol::hostinfo::export::Sentence;

    use super::*;
    use crate::output::Document;
    use crate::report::power_report;

    /// What `kr host power --json` writes where the configuration is `loaded`, as the command
    /// writes it, read back as the process runner hands it to setup.
    fn written(loaded: &configuration::Loaded) -> Ran {
        let document = power_report(
            Shown::said("environment"),
            crate::doctor::configuration::sleep_inhibition_declared(loaded),
            Document::new().with("setting", "off"),
        );
        Ran {
            ok: true,
            output: serde_json::to_vec(&document.json()).expect("a document"),
            ..Ran::default()
        }
    }

    fn document_with(setting: &str) -> configuration::Loaded {
        let bytes = format!(
            r#"{{"version":1,"revision":3,"preferences":{{"sleep_inhibition":"{setting}"}}}}"#
        );
        configuration::load(Some(bytes.as_bytes()))
    }

    #[test]
    fn the_reader_takes_each_state_that_the_writer_prints_for_the_power_setting() {
        let states: [(&str, configuration::Loaded, Option<bool>); 7] = [
            ("never chosen", configuration::load(None), Some(false)),
            (
                "chosen battery_too",
                document_with("battery_too"),
                Some(true),
            ),
            ("chosen off", document_with("off"), Some(true)),
            ("chosen mains_only", document_with("mains_only"), Some(true)),
            (
                "unreadable",
                configuration::unreadable(Sentence::new().stated("no access")),
                None,
            ),
            (
                "not valid",
                configuration::load(Some(b"this is not a document")),
                None,
            ),
            (
                "a version this build does not know",
                configuration::load(Some(br#"{"version":9999,"preferences":{}}"#)),
                None,
            ),
        ];
        for (name, loaded, expected) in states {
            let ran = written(&loaded);
            assert_eq!(power_declared(&ran), expected, "{name}: {:?}", ran.output);
        }
    }

    #[test]
    fn an_unreadable_configuration_is_null_and_never_not_declared() {
        let loaded = configuration::unreadable(Sentence::new().stated("no access"));
        let ran = written(&loaded);
        let document: serde_json::Value = serde_json::from_slice(&ran.output).expect("JSON");
        assert!(document["setting_declared"].is_null(), "{document}");
        assert_eq!(power_declared(&ran), None);
    }

    #[test]
    fn a_failed_read_and_a_setting_never_chosen_are_work_and_no_other_state_is() {
        assert!(power_work_in(&Ran::default()), "the daemon did not answer");
        let states: [(&str, configuration::Loaded, bool); 5] = [
            ("never chosen", configuration::load(None), true),
            ("chosen off", document_with("off"), false),
            ("chosen mains_only", document_with("mains_only"), false),
            (
                "unreadable",
                configuration::unreadable(Sentence::new().stated("no access")),
                false,
            ),
            (
                "not valid",
                configuration::load(Some(b"this is not a document")),
                false,
            ),
        ];
        for (name, loaded, work) in states {
            assert_eq!(power_work_in(&written(&loaded)), work, "{name}");
        }
    }
}
