//! The step that makes each new window of the terminal programs found here a session.
//!
//! The step reads `kr host terminal-profile status --json`, leaves what stands or what the person
//! changed, and runs `kr host terminal-profile install <terminal> --json` for each program that
//! has no profile of ours yet or has one that is not its default. The install command owns the
//! gates for the default, the trial session and the wait for a program that runs; the step reads
//! its document and says what each program came to. Two gates need nothing of a program and are
//! read first, so that a host that cannot meet them is left as it is: the start at sign-in or at
//! boot, and the shell's startup entry.

use kr_client::shown;
use kr_client::shown::Shown;
use kr_shell_integration::host::terminal_profile::ProfileTerminal;
use kr_shell_integration::host::terminal_profile::defaults::NoDefault;
use serde::Deserialize;

use super::course::Go;
use super::plan::{Outcome, Step, Words};
use super::steps::{Call, Setting, Unread, run_action, unread_because};

/// The `terminal-profile status` answer: each program this platform has a profile for, and what a
/// window opened through a profile needs.
#[derive(Deserialize)]
struct StatusDocument {
    terminals: Vec<TerminalOne>,
    readiness: ReadinessOne,
}

#[derive(Deserialize)]
struct TerminalOne {
    terminal: String,
    installed: bool,
    /// The profile's state, in the word `status` gives it.
    profile: String,
    /// The change that waits for the program to quit, where one does.
    #[serde(default)]
    pending: Option<String>,
    /// Whether the record holds a default that this profile was made.
    #[serde(default)]
    default_made: bool,
}

#[derive(Deserialize)]
struct ReadinessOne {
    shell_entry: Option<String>,
    /// What starts the host with no command typed: `login_item` or `boot`, and null where nothing
    /// does. The choice of `kr host startup` is not this: a `service` start waits for a command.
    sign_in_start: Option<String>,
}

/// The `terminal-profile install` answer, where it is a success.
#[derive(Deserialize)]
struct InstallDocument {
    ok: bool,
    /// The profile is the program's default now.
    #[serde(default)]
    default: bool,
    /// The default waits for the program to quit.
    #[serde(default)]
    pending: bool,
    /// Why no default was made, in the word of the gate.
    #[serde(default)]
    no_default: Option<String>,
}

/// What one program's state asks of the step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Found {
    /// The profile is the default, made by this installation or by the person.
    Stands,
    /// A change waits for the program to quit.
    Waits,
    /// This installation made the profile the default and the person moved it away: it is theirs.
    Moved,
    /// The profile is not ours to touch (changed after it was written, or not readable), or a
    /// removal waits.
    Left,
    /// The profile is to be written, or written again so that the default is tried.
    Install,
}

fn judge(one: &TerminalOne) -> Found {
    match (one.pending.as_deref(), one.profile.as_str()) {
        (Some("install"), _) => Found::Waits,
        (Some(_), _) => Found::Left,
        (None, "default") => Found::Stands,
        (None, _) if one.default_made => Found::Moved,
        (None, "none" | "matches" | "missing" | "unlisted") => Found::Install,
        (None, _) => Found::Left,
    }
}

/// The words of a gate that fails before anything is written, where one does.
fn gate(readiness: &ReadinessOne) -> Option<&'static str> {
    if !matches!(
        readiness.sign_in_start.as_deref(),
        Some("login_item" | "boot")
    ) {
        return Some("needs the start at sign-in or at boot");
    }
    if readiness.shell_entry.as_deref() != Some("installed") {
        return Some("needs the startup entry of your shell: run `kr shell install`");
    }
    None
}

/// The names of these programs, as a sentence part.
fn names(terminals: &[ProfileTerminal]) -> Shown {
    Shown::joined(
        terminals
            .iter()
            .map(|terminal| Shown::said(terminal.name()))
            .collect::<Vec<_>>(),
        ", ",
    )
}

/// The commands that install these programs' profiles again.
fn install_again(terminals: &[ProfileTerminal]) -> Vec<Shown> {
    terminals
        .iter()
        .map(|terminal| Shown::said(Call::TerminalProfileInstall(*terminal).retry()))
        .collect()
}

/// What the installs of this run came to, with what the status said of the programs it did not
/// install.
#[derive(Default)]
struct Came {
    /// A profile was written in this run.
    changed: bool,
    /// A default was made in this run.
    made: bool,
    /// A default stands that an earlier run or the person made.
    stands: bool,
    /// The default waits for these programs to quit.
    waits: Vec<ProfileTerminal>,
    /// These programs have the profile and no default, each with the gate that held it back.
    held_back: Vec<(ProfileTerminal, Option<NoDefault>)>,
    /// The first install that did not finish.
    failed: Option<Call>,
}

impl Came {
    fn outcome(self) -> Outcome {
        if let Some(call) = self.failed {
            let words = Words::naming(
                shown!(
                    "`{}` did not finish: run it yourself to see why",
                    call.retry()
                ),
                [call.retry()],
            );
            return Outcome::Failed(if self.changed {
                words.after_a_change()
            } else {
                words
            });
        }
        if !self.waits.is_empty() {
            let words = Words::naming(
                shown!(
                    "{} is running, so the change is made when you quit it; `{}` shows it",
                    names(&self.waits),
                    "kr host terminal-profile status"
                ),
                ["kr host terminal-profile status"],
            );
            return Outcome::ByHand(if self.changed {
                words.after_a_change()
            } else {
                words
            });
        }
        if !self.held_back.is_empty() {
            let listed = Shown::joined(
                self.held_back
                    .iter()
                    .map(|(terminal, why)| {
                        shown!(
                            "{}: {}",
                            Shown::said(terminal.name()),
                            Shown::said(why.map_or("no default was made", NoDefault::said))
                        )
                    })
                    .collect::<Vec<_>>(),
                "; ",
            );
            let terminals: Vec<ProfileTerminal> = self
                .held_back
                .iter()
                .map(|(terminal, _)| *terminal)
                .collect();
            let words = Words::naming(
                shown!(
                    "the profile is written and is not the default ({}); when that is put right, run `{}` again",
                    listed,
                    Shown::joined(install_again(&terminals), "`, `")
                ),
                install_again(&terminals),
            );
            return Outcome::ByHand(if self.changed {
                words.after_a_change()
            } else {
                words
            });
        }
        if self.made {
            Outcome::Done
        } else if self.stands {
            Outcome::AlreadyDone
        } else {
            Outcome::Kept
        }
    }
}

/// Makes each new window of the terminal programs found here a session: the profile is written
/// and made the program's default where the gates hold, and a change that waits for a program to
/// quit is recorded. A default that the person moved away stays where they put it; a step that
/// an earlier setup took and whose profiles are gone is left off.
pub(super) fn open_as_sessions(at: &Setting<'_>, go: Go) -> Outcome {
    let surface = at.surface;
    let ran = surface.invoke(&Call::TerminalProfileStatus);
    let document = if ran.ok {
        serde_json::from_slice::<StatusDocument>(&ran.output).ok()
    } else {
        None
    };
    let Some(document) = document else {
        return unread_because(&Call::TerminalProfileStatus, &Unread::of(&ran), surface);
    };
    let found: Vec<(ProfileTerminal, Found, &TerminalOne)> = document
        .terminals
        .iter()
        .filter(|one| one.installed)
        .filter_map(|one| {
            ProfileTerminal::from_id(&one.terminal).map(|terminal| (terminal, judge(one), one))
        })
        .collect();
    if found.is_empty() {
        return Outcome::NotNeeded;
    }
    let to_install: Vec<ProfileTerminal> = found
        .iter()
        .filter(|(_, state, _)| *state == Found::Install)
        .map(|(terminal, _, _)| *terminal)
        .collect();
    let mut came = Came {
        stands: found.iter().any(|(_, state, _)| *state == Found::Stands),
        waits: found
            .iter()
            .filter(|(_, state, _)| *state == Found::Waits)
            .map(|(terminal, _, _)| *terminal)
            .collect(),
        ..Came::default()
    };
    if !to_install.is_empty() {
        // A program with no profile of ours, where an earlier setup made profiles, had its profile
        // taken out: setup leaves that program off, whatever the profiles of the others are.
        let (left_off, to_install): (Vec<ProfileTerminal>, Vec<ProfileTerminal>) =
            to_install.into_iter().partition(|terminal| {
                at.before.holds(Step::Terminals)
                    && found
                        .iter()
                        .any(|(each, _, one)| each == terminal && one.profile == "none")
            });
        if to_install.is_empty() {
            return Outcome::LeftOff(Words::naming(
                shown!(
                    "an earlier setup made profiles, and it has none now. Run `{}` to set it up again",
                    Shown::joined(install_again(&left_off), "`, `")
                ),
                install_again(&left_off),
            ));
        }
        if !left_off.is_empty() {
            surface.say(&shown!(
                "{}: {} has no profile now, and an earlier setup made profiles. Run `{}` to set it up again",
                Step::Terminals.title(),
                names(&left_off),
                Shown::joined(install_again(&left_off), "`, `")
            ));
        }
        if let Some(words) = gate(&document.readiness) {
            surface.say(&shown!("{}: {}", Step::Terminals.title(), words));
            return Outcome::NotNeeded;
        }
        for terminal in to_install {
            let call = Call::TerminalProfileInstall(terminal);
            let ran = run_action(surface, &call, go);
            if !ran.ok {
                came.failed.get_or_insert(call);
                continue;
            }
            came.changed = true;
            match serde_json::from_slice::<InstallDocument>(&ran.output) {
                Ok(done) if done.ok && done.pending => came.waits.push(terminal),
                Ok(done) if done.ok && done.default => came.made = true,
                Ok(done) => came.held_back.push((
                    terminal,
                    done.no_default.as_deref().and_then(NoDefault::from_id),
                )),
                Err(_) => came.held_back.push((terminal, None)),
            }
        }
    }
    came.outcome()
}
