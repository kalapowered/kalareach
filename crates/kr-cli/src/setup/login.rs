//! The steps that make the host start by itself and keep a computer awake: the login item, the boot
//! start, lingering and the stay-awake choice.
//!
//! Each step reads what is already done through a command of this program at its own time, asks
//! nothing (the run asks once, at its opening), and changes something only through one command with
//! one fixed argument list. Each reader takes every state that its writer prints: a state that is
//! read is acted on or said, and one that could not be read is said as such and changes nothing.

use kr_client::shown;
use kr_client::shown::Shown;
use serde::Deserialize;

use super::course::Go;
use super::plan::{Outcome, Record, Step, Words};
use super::steps::{
    Call, Environment, Ran, Setting, Surface, Unread, act, left_off, left_off_both, run_action,
    unread, unread_because, unread_further, without_the_host,
};
use crate::linger::End;
use crate::service_manager::State;

/// The `login-item status` answer. Named limit: the writer's `pending` member is not read.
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
    /// Why the definition could not be established, where it could not.
    #[serde(default)]
    definition_unestablished: Option<String>,
}

#[derive(Deserialize)]
struct BootInfo {
    keys: String,
    /// Whether a user service manager answers here. The command asks only where the boot choice is
    /// offered and says nothing otherwise, which is taken as yes; it says null, with
    /// `manager_unread` beside it, where the tool was asked and gave no answer in time.
    #[serde(default)]
    manager: Option<bool>,
    /// Why the tool gave no answer, where it gave none.
    #[serde(default)]
    manager_unread: Option<String>,
}

#[derive(Deserialize)]
struct DefinitionInfo {
    /// What the definition's file is, in the writer's own word: one of the seven of
    /// `service_manager::State`.
    state: String,
    #[serde(default)]
    boot: bool,
    /// Whether the manager says that the unit is enabled; null where the manager could not be read.
    #[serde(default)]
    boot_enabled: Option<bool>,
    /// Why the manager could not be read, where it could not.
    #[serde(default)]
    boot_enabled_unread: Option<String>,
    /// Whether the keys' record was read and names another place than the owner-only directory, so
    /// that the boot unit cannot open them. A record that could not be read is never this: it reads
    /// as `unreadable` in the boot start's `keys`.
    #[serde(default)]
    boot_keys_moved: bool,
}

/// The `host linger` answer.
#[derive(Deserialize)]
struct LingerDocument {
    linger: Option<String>,
}

/// The `host power` answer: whether the host's configuration declares a setting, and the setting.
/// The setting reads `off` for the default and for a chosen `off` alike, so it says nothing of a
/// choice where none is declared. The declared member is `null` where the configuration could not
/// be read.
#[derive(Deserialize)]
struct PowerDocument {
    setting_declared: Option<bool>,
    power: Option<PowerBody>,
}

#[derive(Deserialize)]
struct PowerBody {
    setting: String,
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
    /// The host's keys record names another place than the owner-only directory.
    keys_moved: bool,
    /// What the definition's file is, where a definition is there.
    definition: Option<State>,
}

impl Boot {
    /// Whether the boot start stands: chosen, enabled in the manager, and its file is what this
    /// installation writes.
    fn stands(&self) -> bool {
        self.chosen && self.enabled && self.definition == Some(State::Matches)
    }

    /// Whether the boot start is chosen and enabled, and its file needs the install and nothing else
    /// (the writer's remedy for `outdated`). The words `earlier` and `unrecorded` are printed only
    /// where the record has no boot section, so no boot start is chosen beside them: an `earlier`
    /// file is cured by the boot install that the step makes where the keys allow it, and an
    /// `unrecorded` one is not cured by it (the install reads it as foreign and refuses), so it is
    /// the person's to put right.
    ///
    /// A boot start that is off, where the record says that setup set it up before, is 'left off'
    /// for keys in the owner-only directory, whatever the definition's word is: a person's choice is
    /// not undone, and the install that this would run is not made.
    fn to_cure(&self) -> bool {
        self.chosen && self.enabled && self.definition == Some(State::Outdated)
    }

    /// Whether the work of the boot start is absent: the record's choice is gone, the manager does
    /// not enable the unit, or the file is missing. A file that needs the person's hand or the
    /// install alone is not absent.
    fn absent(&self) -> bool {
        !self.chosen || !self.enabled || self.definition == Some(State::Missing)
    }
}

/// What the words call the definition's file: where no boot start is chosen, it is the service
/// definition and no more.
const fn subject_of(chosen: bool) -> &'static str {
    if chosen {
        "the boot start's service definition"
    } else {
        "the service definition"
    }
}

/// What a boot start that was left off says of a definition's file in the states that the writer
/// cures only by the person's hand: what is wrong with the file and what to do with the file. The
/// words name no command that sets the boot start, since a person who turned it off is not told to
/// turn it on; `kr host startup` says more.
fn left_off_by_hand(state: State, chosen: bool) -> Option<Words> {
    let subject = subject_of(chosen);
    let show = Call::StartupShow.shows();
    let text = match state {
        State::Changed => shown!(
            "{} was changed after kr wrote it; restore it or remove it; `{}` says more",
            subject,
            show
        ),
        State::Foreign => shown!(
            "a file that kr did not write stands where the service definition belongs; remove it; `{}` says more",
            show
        ),
        State::Unrecorded => shown!(
            "{} is what kr writes, and kr has no record of writing it; remove it; `{}` says more",
            subject,
            show
        ),
        _ => return None,
    };
    Some(Words::naming(text, [show]))
}

/// What a definition's file in the states that the writer cures only by the person's hand needs,
/// by the writer's own words (`service_manager::State::trouble`). The boot install is named only
/// where the keys are in the owner-only directory: the writer refuses it for any other keys, and
/// there `kr host startup` is the one command, whose own output names the one that fits.
fn by_hand(state: State, chosen: bool, directory: bool) -> Option<Words> {
    let subject = subject_of(chosen);
    let (install, show) = (Call::StartupBoot.retry(), Call::StartupShow.shows());
    match (state, directory) {
        (State::Changed, true) => Some(Words::naming(
            shown!(
                "{} was changed after kr wrote it; restore it or remove it, then run `{}`; `{}` says more",
                subject,
                install,
                show
            ),
            [install, show],
        )),
        (State::Changed, false) => Some(Words::naming(
            shown!(
                "{} was changed after kr wrote it; restore it or remove it; `{}` says what to run then",
                subject,
                show
            ),
            [show],
        )),
        (State::Foreign, true) => Some(Words::naming(
            shown!(
                "a file that kr did not write stands where the service definition belongs; remove it, then run `{}`; `{}` says more",
                install,
                show
            ),
            [install, show],
        )),
        (State::Foreign, false) => Some(Words::naming(
            shown!(
                "a file that kr did not write stands where the service definition belongs; remove it; `{}` says what to run then",
                show
            ),
            [show],
        )),
        (State::Unrecorded, true) => Some(Words::naming(
            shown!(
                "{} is what kr writes, and kr has no record of writing it; remove it, then run `{}`; `{}` says more",
                subject,
                install,
                show
            ),
            [install, show],
        )),
        (State::Unrecorded, false) => Some(Words::naming(
            shown!(
                "{} is what kr writes, and kr has no record of writing it; remove it; `{}` says what to run then",
                subject,
                show
            ),
            [show],
        )),
        _ => None,
    }
}

/// The start document of `kr host startup --json`, or why it could not be read: a failed command,
/// a document that is not the startup document, and a definition that could not be established.
fn parse_startup(ran: &Ran) -> Result<StartupBody, Unread> {
    if !ran.ok {
        return Err(Unread::of(ran));
    }
    let body = serde_json::from_slice::<StartupDocument>(&ran.output)
        .ok()
        .and_then(|document| document.startup)
        .ok_or_else(|| Unread::of(ran))?;
    if let Some(reason) = &body.definition_unestablished {
        return Err(Unread::saying(reason));
    }
    Ok(body)
}

/// The writer's word for the definition's file: one of the seven. The ONE place that reads it, for
/// the start choice and for the boot step alike; a word that this kr does not know is not read.
fn word_of(definition: &DefinitionInfo) -> Result<State, Unread> {
    State::from_word(&definition.state).ok_or_else(|| {
        Unread::saying("the service definition's state is a word that this kr does not know")
    })
}

/// The word of the definition in the start document that `ran` holds, where the document has a
/// definition: what the start choice reads, by the same reader as the boot step's.
pub(super) fn definition_word(ran: &Ran) -> Result<Option<State>, Unread> {
    parse_startup(ran)?
        .definition
        .as_ref()
        .map(word_of)
        .transpose()
}

/// What the writer says of the boot choice, or why it could not be read: a failed command, a
/// document that is not the startup document, a definition that could not be established, and a
/// service manager that could not be asked while the boot choice is recorded.
fn read_boot(surface: &dyn Surface) -> Result<Boot, Unread> {
    boot_of(&surface.invoke(&Call::StartupShow))
}

/// What the start document that `ran` holds says of the boot choice: the one reader of it, for the
/// boot step and for the start choice that asks whether the boot step takes the definition's word.
fn boot_of(ran: &Ran) -> Result<Boot, Unread> {
    let body = parse_startup(ran)?;
    if let Some(info) = &body.boot_start {
        // A key record that could not be read is no moved one: it ends here, before any other
        // branch.
        if info.keys == "unreadable" {
            return Err(Unread::saying(
                "the record of where the host keeps its keys cannot be read",
            ));
        }
        // The tool was asked and gave no answer in time: that says nothing of a manager.
        if info.manager.is_none()
            && let Some(reason) = &info.manager_unread
        {
            return Err(Unread::saying(reason));
        }
    }
    let manager = body
        .boot_start
        .as_ref()
        .is_none_or(|info| info.manager.unwrap_or(true));
    let keys = body.boot_start.map(|info| info.keys);
    let Some(definition) = body.definition else {
        return Ok(Boot {
            keys,
            manager,
            chosen: false,
            enabled: false,
            keys_moved: false,
            definition: None,
        });
    };
    let state = word_of(&definition)?;
    if !definition.boot {
        return Ok(Boot {
            keys,
            manager,
            chosen: false,
            enabled: false,
            keys_moved: false,
            definition: Some(state),
        });
    }
    // Moved keys are read before the manager's word on the unit: the boot unit cannot open the keys
    // whatever the manager says, so a manager that did not answer does not end it as 'could not
    // read'; the step ends 'not done yet' on the moved keys.
    if definition.boot_keys_moved {
        return Ok(Boot {
            keys,
            manager,
            chosen: true,
            enabled: definition.boot_enabled.unwrap_or(false),
            keys_moved: true,
            definition: Some(state),
        });
    }
    let enabled = definition.boot_enabled.ok_or_else(|| {
        Unread::saying(
            definition
                .boot_enabled_unread
                .as_deref()
                .unwrap_or("the service manager did not say whether the unit is enabled"),
        )
    })?;
    Ok(Boot {
        keys,
        manager,
        chosen: true,
        enabled,
        keys_moved: definition.boot_keys_moved,
        definition: Some(state),
    })
}

/// What `host login-item status` says: its state, where it could be read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginState {
    /// The item is installed.
    Installed,
    /// No record and no file: nothing was made here.
    None,
    /// The record names a file that is gone.
    Gone,
    /// The file is exactly what this installation writes, and kr has no record of writing it.
    Unrecorded,
    /// The file was changed after kr wrote it.
    Changed,
    /// The file is not what this installation writes, and kr has no record of writing it.
    Foreign,
    /// The file is as kr wrote it, and this installation writes it differently now.
    Outdated,
    /// The file the record names is not where this command puts the item.
    Elsewhere,
}

/// The state of the login item, as `login-item status` says: what the read wrote on its errors
/// where the command failed or its answer holds no state that its writer prints.
fn login_item_state(surface: &dyn Surface) -> Result<LoginState, Unread> {
    let ran = surface.invoke(&Call::LoginItemStatus);
    if !ran.ok {
        return Err(Unread::of(&ran));
    }
    let state = serde_json::from_slice::<LoginDocument>(&ran.output)
        .ok()
        .and_then(|document| document.state)
        .ok_or_else(|| Unread::of(&ran))?;
    match state.as_str() {
        "installed" => Ok(LoginState::Installed),
        "none" => Ok(LoginState::None),
        "gone" => Ok(LoginState::Gone),
        "unrecorded" => Ok(LoginState::Unrecorded),
        "changed" => Ok(LoginState::Changed),
        "foreign" => Ok(LoginState::Foreign),
        "outdated" => Ok(LoginState::Outdated),
        "elsewhere" => Ok(LoginState::Elsewhere),
        _ => Err(Unread::of(&ran)),
    }
}

/// Installs the login item, on macOS and on a Linux desktop. Each state of the writer has its own
/// end, by the writer's own words: an install cures `none`, `gone` and `unrecorded` and runs; for
/// the others it changes nothing, and the step ends not done and names the status command.
pub(super) fn login_item(at: &Setting<'_>, go: Go) -> Outcome {
    let surface = at.surface;
    let state = match login_item_state(surface) {
        Ok(state) => state,
        Err(why) => return unread_because(&Call::LoginItemStatus, &why, surface),
    };
    let status = Call::LoginItemStatus.shows();
    match state {
        LoginState::Installed => Outcome::AlreadyDone,
        // An item that an earlier setup made and that is gone now, where an identity is recorded,
        // was taken out by the person.
        LoginState::None | LoginState::Gone
            if at.before.holds(Step::Login)
                && matches!(surface.identity(), Environment::Recorded) =>
        {
            left_off(Call::LoginItemInstall.retry())
        }
        LoginState::None | LoginState::Gone | LoginState::Unrecorded => {
            act(surface, &Call::LoginItemInstall, go)
        }
        LoginState::Changed => Outcome::Pending(Words::naming(
            shown!(
                "the login item's file was changed after kr wrote it, so it is no longer kr's to replace or remove; `{}` says more",
                status
            ),
            [status],
        )),
        LoginState::Foreign => Outcome::Pending(Words::naming(
            shown!(
                "a login item file that kr did not write stands there, and kr leaves it as it is; `{}` says more",
                status
            ),
            [status],
        )),
        LoginState::Outdated => {
            let (remove, install) = ("kr host login-item remove", Call::LoginItemInstall.retry());
            Outcome::Pending(Words::naming(
                shown!(
                    "the login item is as kr wrote it, but this kr writes it differently now: `{}` takes it out, then `{}` writes this one; `{}` says more",
                    remove,
                    install,
                    status
                ),
                [remove, install, status],
            ))
        }
        // The writer makes no promise about the remedy of this state; setup names the status
        // command alone.
        LoginState::Elsewhere => Outcome::Pending(Words::naming(
            shown!("the recorded login item is elsewhere. Run `{}`", status),
            [status],
        )),
    }
}

/// Whether lingering is on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lingering {
    On,
    Off,
}

/// Whether lingering is on, as `host linger` says. A failed read, and a system that does not say
/// (`unknown`), are not "off".
fn linger_read(surface: &dyn Surface) -> Result<Lingering, Unread> {
    let ran = surface.invoke(&Call::LingerStatus);
    if !ran.ok {
        return Err(Unread::of(&ran));
    }
    let document =
        serde_json::from_slice::<LingerDocument>(&ran.output).map_err(|_| Unread::of(&ran))?;
    match document.linger.as_deref() {
        Some("on") => Ok(Lingering::On),
        Some("off") => Ok(Lingering::Off),
        _ => Err(Unread::saying(
            "the system did not say whether lingering is on",
        )),
    }
}

/// Starts the host at boot on Linux, where the first start recorded the owner-only directory. The
/// pair of the boot start and lingering is judged as one at this step, before either changes: where
/// the record holds a half whose work is absent now, the person turned it off and both stay as they
/// are; a half that failed before and was never recorded is completed. Lingering follows this
/// step's result in this run.
pub(super) fn boot_start(at: &Setting<'_>, go: Go) -> Outcome {
    let surface = at.surface;
    if let Some(outcome) = without_the_host(at) {
        return outcome;
    }
    let boot = match read_boot(surface) {
        Ok(boot) => boot,
        Err(why) => return unread_because(&Call::StartupShow, &why, surface),
    };
    if let Some(early) = early(&boot) {
        return early.outcome();
    }
    // The pair is one decision on two reads, both made before either half changes: a read that
    // failed ends the pair, and nothing was changed.
    let linger = if pair_applies(&boot, at.before) {
        match linger_read(surface) {
            Ok(state) => Some(state),
            Err(why) => return unread_because(&Call::LingerStatus, &why, surface),
        }
    } else {
        None
    };
    match late(&boot, at.before, linger) {
        Late::LeftOff(outcome) => outcome,
        Late::ByHand(words) => Outcome::Pending(words.about_the_definition()),
        Late::Stands => Outcome::AlreadyDone,
        Late::Install => act(surface, &Call::StartupBoot, go),
        Late::NoBootStart => Outcome::NotNeeded,
        Late::NotRead => unread(&Call::StartupShow),
    }
}

/// The ends of the boot step that the boot choice's own read decides, before lingering is asked
/// about.
enum Early {
    /// No user service manager answers (a container, or a system without systemd): there is no boot
    /// start to make, because it is a unit of that manager.
    NoManager,
    /// The host has not chosen where it keeps its keys. The writer refuses the boot install until it
    /// has, and the step waits for the host as every step that needs it does.
    KeysNotChosen,
    /// The keys moved: a boot unit cannot open them when the system starts, whatever else stands or
    /// is absent, and no install runs that cannot cure it.
    KeysMoved { changed: bool },
}

impl Early {
    fn outcome(self) -> Outcome {
        match self {
            Self::NoManager => Outcome::NotNeeded,
            Self::KeysNotChosen => Outcome::Blocked(Words::host_waiting()),
            Self::KeysMoved { changed: false } => Outcome::Pending(Words::naming(
                shown!(
                    "the record of the host's keys no longer names the owner-only directory, so the unit cannot open them at boot; `{}` takes the boot start back",
                    "kr host startup --set service"
                ),
                ["kr host startup --set service"],
            )),
            Self::KeysMoved { changed: true } => Outcome::Pending(Words::naming(
                shown!(
                    "the record of the host's keys no longer names the owner-only directory, so the unit cannot open them at boot, and the unit's file was changed by hand; `{}` says how the start stands",
                    Call::StartupShow.shows()
                ),
                [Call::StartupShow.shows()],
            )),
        }
    }
}

/// How the boot step ends on what it read, where the read alone decides: the facts of the host,
/// before the record is looked at.
fn early(boot: &Boot) -> Option<Early> {
    if !boot.manager {
        return Some(Early::NoManager);
    }
    if boot.keys.as_deref() == Some("not_chosen") {
        return Some(Early::KeysNotChosen);
    }
    if boot.keys_moved {
        return Some(Early::KeysMoved {
            changed: boot.definition == Some(State::Changed),
        });
    }
    None
}

/// Whether the pair asks about lingering before either half changes.
fn pair_applies(boot: &Boot, before: &Record) -> bool {
    boot.chosen
        || boot.keys.as_deref() == Some("directory")
        || before.holds(Step::Boot)
        || before.holds(Step::Linger)
}

/// The ends of the boot step that need lingering's state as well.
enum Late {
    /// The record says that setup set the pair up before and a half is off now: the step leaves it
    /// off.
    LeftOff(Outcome),
    /// A file that only the person's hand cures gets no install; the words say what to do.
    ByHand(Words),
    /// The boot start stands.
    Stands,
    /// The step runs the boot install, which cures the definition's word.
    Install,
    /// The host keeps its keys in the keyring, which opens only while the person is signed in, so
    /// the host cannot start at boot.
    NoBootStart,
    /// The keys' record gives no place that the step can act on.
    NotRead,
}

/// How the boot step ends once lingering's state is known where the pair asks about it. The record
/// is history, and the reads of the step are the evidence. The left-off checks come first: a boot
/// start that the person turned off, where the keys are in the owner-only directory, is left off
/// whatever the definition's word is, and the by-hand line and every install come after them.
fn late(boot: &Boot, before: &Record, linger: Option<Lingering>) -> Late {
    let directory = boot.keys.as_deref() == Some("directory");
    let by_hand_words = boot
        .definition
        .and_then(|state| by_hand(state, boot.chosen, directory));
    if before.holds(Step::Boot) && boot.absent() && directory {
        if let Some(words) = boot
            .definition
            .and_then(|state| left_off_by_hand(state, boot.chosen))
        {
            return Late::LeftOff(Outcome::LeftOff(words.about_the_definition()));
        }
        // The boot command alone does not turn lingering on: where both halves are off, the line
        // names each half's command, in the order that sets the pair up again.
        return Late::LeftOff(if linger == Some(Lingering::Off) {
            left_off_both(Call::StartupBoot.retry(), Call::LingerEnable.retry())
        } else {
            left_off(Call::StartupBoot.retry())
        });
    }
    if before.holds(Step::Linger) && linger == Some(Lingering::Off) {
        return Late::LeftOff(left_off(Call::LingerEnable.retry()));
    }
    if let Some(words) = by_hand_words {
        return Late::ByHand(words);
    }
    if boot.stands() {
        return Late::Stands;
    }
    // The writer's remedy for a file that is missing, outdated or an earlier release's is the
    // install alone.
    if boot.to_cure() || (boot.definition == Some(State::Missing) && boot.chosen) {
        return Late::Install;
    }
    match boot.keys.as_deref() {
        Some("directory") => Late::Install,
        Some("keyring") => Late::NoBootStart,
        _ => Late::NotRead,
    }
}

/// Whether the boot step of this run cures the definition's word or says what is wrong with it, on
/// the start document `ran` that the start choice read. The start choice leaves a word that is not
/// `matches` to the boot step only where this holds; in every other state the start choice gives
/// its own line. The answer is the boot step's own: the same reads and the same table (`early` and
/// `late`). Lingering is read where the pair applies, as the boot step reads it, and a read that
/// fails means that the boot step does not take the word.
pub(super) fn boot_takes_the_word(at: &Setting<'_>, ran: &Ran) -> bool {
    let Ok(boot) = boot_of(ran) else {
        return false;
    };
    if early(&boot).is_some() {
        return false;
    }
    let linger = if pair_applies(&boot, at.before) {
        match linger_read(at.surface) {
            Ok(state) => Some(state),
            Err(_) => return false,
        }
    } else {
        None
    };
    matches!(
        late(&boot, at.before, linger),
        Late::Install | Late::ByHand(_)
    )
}

/// Turns lingering on after a boot start, where it is off, and says what this run changed where it
/// did not finish: a boot start that this run installed is said once, before lingering's own line.
/// Where both halves succeed, the one sentence of the success stays.
pub(super) fn lingering(at: &Setting<'_>, go: Go) -> Outcome {
    let outcome = turn_lingering_on(at, go);
    let boot_made = at
        .results
        .iter()
        .any(|(step, came)| *step == Step::Boot && matches!(came, Outcome::Done));
    if boot_made && !outcome.holds() {
        at.surface.say(&kr_client::shown::Shown::said(
            "The boot start is installed.",
        ));
    }
    outcome
}

/// Turns lingering on after a boot start, where it is off. It follows what the boot step came to in
/// this run: a pair that was left off stays off, and a boot start that does not stand needs no
/// lingering.
fn turn_lingering_on(at: &Setting<'_>, go: Go) -> Outcome {
    let (host, surface) = (at.host, at.surface);
    let boot = at
        .results
        .iter()
        .find(|(step, _)| *step == Step::Boot)
        .map(|(_, outcome)| outcome);
    match boot {
        Some(outcome) if outcome.holds() => {}
        Some(Outcome::LeftOff(words)) => return Outcome::LeftOff(words.clone()),
        _ => return Outcome::NotNeeded,
    }
    // Each half has its own result and its own line: where the boot start was made in this run, a
    // read that fails here says that nothing FURTHER was changed.
    let boot_was_made = matches!(boot, Some(Outcome::Done));
    match linger_read(surface) {
        Ok(Lingering::On) => return Outcome::AlreadyDone,
        Ok(Lingering::Off) if at.before.holds(Step::Linger) => {
            return left_off(Call::LingerEnable.retry());
        }
        Ok(Lingering::Off) => {}
        Err(why) if boot_was_made => {
            return unread_further(&Call::LingerStatus, &why, surface);
        }
        Err(why) => return unread_because(&Call::LingerStatus, &why, surface),
    }
    let uid = host.machine.uid;
    // The command names the end that it reached, and setup says one sentence for each. A document
    // that cannot be read is an end of its own: it is never taken for success, and never for the
    // system's refusal. The document stands on the command's output alone; a failure shows what the
    // command printed on both of its streams, as every other step does.
    match enable_end(&run_action(surface, &Call::LingerEnable, go)) {
        Some(End::TurnedOnAndRecorded) => Outcome::Done,
        Some(End::AlreadyOn) => Outcome::AlreadyDone,
        // A command that holds the user's number is made for this run, and is as much a command
        // of the list as a fixed one.
        Some(End::RefusedBySystem) => {
            let administrator = shown!("sudo loginctl enable-linger {}", uid);
            Outcome::Pending(Words::naming(
                shown!(
                    "the system refused: ask an administrator to run `{}`, then run `{}` again",
                    administrator,
                    "kr setup"
                ),
                [administrator, Shown::said("kr setup")],
            ))
        }
        Some(End::TakenBackRecord) => Outcome::Failed(Words::naming(
            shown!(
                "lingering was turned on and then off again, because kr host linger could not write \
                 the record that it turned it on; `{}` shows why",
                Call::LingerEnable.retry()
            ),
            [Call::LingerEnable.retry()],
        )),
        Some(End::TakenBackUnreadable) => Outcome::Failed(Words::naming(
            shown!(
                "lingering was turned on and then off again, because the system did not say whether \
                 it is on; `{}` shows the setting",
                Call::LingerStatus.shows()
            ),
            [Call::LingerStatus.shows()],
        )),
        Some(End::TakingBackFailed) => {
            let look = shown!("loginctl show-user {} --property=Linger", uid);
            let turn_off = shown!("loginctl disable-linger {}", uid);
            Outcome::Failed(Words::naming(
                shown!(
                    "lingering may be on with no record that kr host linger turned it on; to see it, \
                     run `{}`, and to turn it off, run `{}`",
                    look,
                    turn_off
                ),
                [look, turn_off],
            ))
        }
        // The first command is what ran: it stays out of the list, which holds the status command.
        None => Outcome::Failed(Words::naming(
            shown!(
                "setup could not read what `{}` did, so it does not know whether lingering changed; \
                 `{}` shows the setting",
                Call::LingerEnable.retry(),
                Call::LingerStatus.shows()
            ),
            [Call::LingerStatus.shows()],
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

/// What the host's configuration says of the power setting. Only the two things that setup acts on
/// are held: no text that arrived stays in the value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Power {
    /// No value is declared: the default stands.
    Unset,
    /// The declared value is `mains_only`, which is what setup sets.
    MainsOnly,
    /// Another value is declared, `off` included: the person's own choice.
    Another,
}

/// What `host power` says, where it says it: nothing where no daemon answers, the answer is not the
/// document, or the configuration could not be read. An unread configuration is not the default,
/// and setup leaves the setting as it is.
fn power_read(ran: &Ran) -> Option<Power> {
    if !ran.ok {
        return None;
    }
    let document = serde_json::from_slice::<PowerDocument>(&ran.output).ok()?;
    if document.setting_declared? {
        Some(if document.power?.setting == "mains_only" {
            Power::MainsOnly
        } else {
            Power::Another
        })
    } else {
        Some(Power::Unset)
    }
}

/// Whether the host's configuration declares a power setting, as `host power` says, a declared
/// `off` included.
#[cfg(test)]
fn power_declared(ran: &Ran) -> Option<bool> {
    power_read(ran).map(|power| power != Power::Unset)
}

/// Keeps a computer awake on mains power, after the host runs, on every computer whose power setting
/// is not declared. A value that the person declared stays, and is neither done nor not done. Where
/// the host has not started nothing is read, since the read would make the identity.
pub(super) fn keep_awake(at: &Setting<'_>, go: Go) -> Outcome {
    let surface = at.surface;
    if let Some(outcome) = without_the_host(at) {
        return outcome;
    }
    let ran = surface.invoke(&Call::PowerShow);
    match power_read(&ran) {
        // The configuration could not be read: it may declare a value, so nothing is chosen over it.
        None => unread_because(&Call::PowerShow, &Unread::of(&ran), surface),
        Some(Power::MainsOnly) => Outcome::AlreadyDone,
        // A value that the person set stays, `off` too: setup keeps the computer awake on mains
        // power only where nothing is chosen, and the battery choice is the person's own.
        Some(Power::Another) => Outcome::Kept,
        Some(Power::Unset) if at.before.holds(Step::Power) => left_off(Call::PowerMains.retry()),
        Some(Power::Unset) => act(surface, &Call::PowerMains, go),
    }
}

#[cfg(test)]
mod tests {
    use kr_client::shown::Shown;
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
}
