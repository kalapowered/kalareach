// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr status`: is it on and in reach, which phones can get in, what runs here, and what waits for
//! an answer.

use super::out::{self, Tone, clean, paint};
use super::switch;
use crate::hub::client::{self, Main};
use crate::hub::{FromMain, Listed, Status, Staying, ToMain, now};
use crate::link::Reach;
use crate::{paths, system, update, window};
use kr_wire::{Phone, Session, SessionKind, SessionState};
use std::fmt::Write;
use std::process::ExitCode;
use std::time::Duration;

pub fn run(args: &[String]) -> ExitCode {
    let details = args.iter().any(|arg| arg == "--details");
    if system::switched_off() && !system::answers() {
        print!("{}", switch::off(window::running()));
        if details {
            println!("\nLog: {}", paths::log().display());
        }
        return ExitCode::SUCCESS;
    }
    match fetch() {
        Ok(status) => {
            print!(
                "{}",
                draw(
                    &status,
                    login_screen_sleeps(&status),
                    &new_groups(),
                    details,
                    now(),
                    out::colours()
                )
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

pub fn fetch() -> anyhow::Result<Status> {
    let mut main = Main::start()?;
    match main.ask(&ToMain::Status).map_err(|_| client::silent())? {
        FromMain::Status { status } => Ok(*status),
        _ => Err(client::too_old()),
    }
}

/// Said only where it applies: a phone can get in, and the computer goes to sleep on it.
fn login_screen_sleeps(status: &Status) -> Option<Duration> {
    #[cfg(target_os = "linux")]
    if !status.phones.is_empty() {
        return crate::system::login_screen_sleeps();
    }
    let _ = status;
    None
}

fn new_groups() -> Vec<String> {
    #[cfg(target_os = "linux")]
    return crate::system::new_groups();
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

fn draw(
    status: &Status,
    sleeps: Option<Duration>,
    groups: &[String],
    details: bool,
    now: u64,
    colours: bool,
) -> String {
    let mut text = String::new();
    let machine = &status.machine;
    // That it is on is no use to somebody whose phone can't get here, so that is said instead.
    let lost = match status.reach {
        Reach::Ok => None,
        Reach::NoNetwork { since } => Some((
            "Your phones can't reach this computer right now. It has had no network for",
            since,
        )),
        Reach::NoRelay { since } => Some((
            "Your phones may not reach this computer right now. It hasn't reached KalaReach's \
             server for",
            since,
        )),
    };
    let _ = match lost {
        None => writeln!(text, "KalaReach is {}.", paint("on", Tone::Good, colours)),
        Some((why, since)) => {
            let line = format!("{why} {}.", out::length(now.saturating_sub(since)));
            writeln!(text, "{}", paint(&line, Tone::Look, colours))
        }
    };
    if let Some(email) = &status.account {
        let _ = writeln!(text, "Signed in as {}.", clean(email));
    }

    if status.phones.is_empty() {
        let _ = writeln!(text, "\nNo phone can get in yet. Type kr pair to add one.");
    } else {
        let _ = writeln!(text, "\nPhones that can get in");
        let all: Vec<usize> = (0..status.phones.len()).collect();
        text.push_str(&phone_rows(&status.phones, &all, now, colours));
    }
    for (name, at) in &status.left {
        let then = match status.account {
            Some(_) => "type kr sign-out",
            None => "add it again with kr pair",
        };
        let line = format!(
            "{} was removed from your account {}. If that wasn't you, {then}.",
            clean(name),
            ago(*at, now)
        );
        let _ = writeln!(text, "{}", paint(&line, Tone::Look, colours));
    }
    if status.unsaved {
        let line = "kr couldn't save the list of phones. Check that the disk isn't full.";
        let _ = writeln!(text, "{}", paint(line, Tone::Look, colours));
    }
    if let Some(at) = status.tried {
        let check = if status.phones.is_empty() { "" } else { " Check the phones above." };
        let line = format!(
            "Somebody tried a pairing code that was used already, {}.{check}",
            ago(at, now)
        );
        let _ = writeln!(text, "{}", paint(&line, Tone::Look, colours));
    }
    if let Some(after) = sleeps {
        let after = out::length(u64::try_from(after.as_millis()).unwrap_or(u64::MAX));
        let _ = writeln!(
            text,
            "At the login screen this computer goes to sleep after {after}, and your phone can't \
             reach it then: reach.kala.to/support",
        );
    }
    if !groups.is_empty() {
        let (which, them) = if groups.len() == 1 { ("group", "it") } else { ("groups", "them") };
        let names = clean(&groups.join(", "));
        let _ = writeln!(
            text,
            "You were added to the {which} {names}. Restart this computer so that new sessions get \
             {them}."
        );
    }

    if status.sessions.is_empty() {
        let _ = writeln!(text, "\nNothing runs here. Type kr to start a session.");
    } else {
        let _ = writeln!(text, "\nSessions");
        let rows: Vec<[String; 4]> =
            status.sessions.iter().map(|listed| row(listed, &machine.home, now)).collect();
        let width =
            |column: usize| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0);
        let (number, title, folder) = (width(0), width(1), width(2));
        for (listed, row) in status.sessions.iter().zip(&rows) {
            let [n, t, f, state] = row;
            let state = paint(state, tone(listed.session.state), colours);
            let _ = writeln!(text, "  {n:>number$}  {t:title$}  {f:folder$}  {state}");
            if details {
                let session = &listed.session;
                let window = if session.window { "in a window" } else { "no window" };
                let more = format!(
                    "started {}, {window}, {}x{}, id {}",
                    ago(session.started, now),
                    session.size.cols,
                    session.size.rows,
                    session.id,
                );
                let _ = writeln!(text, "  {:number$}  {}", "", paint(&more, Tone::Faint, colours));
            }
        }
    }

    let waits = status.sessions.iter().find(|listed| {
        let session = &listed.session;
        matches!(session.state, SessionState::NeedsYou { .. }) || session.password.is_some()
    });
    if let Some(waits) = waits {
        let n = waits.number;
        // With no phone added there is none to answer on.
        let how = if status.phones.is_empty() {
            format!("Type kr open {n} to answer.")
        } else {
            format!("Answer on your phone, or type kr open {n}.")
        };
        let _ = writeln!(text, "\n{how}");
    }
    if details {
        let awake = match status.awake {
            Staying::NoPhone => "This computer may sleep as usual, as no phone can get in yet.",
            Staying::PluggedIn => "Stays awake while plugged in, so your phone can reach it.",
            Staying::Always => "Stays awake, on battery too, so your phone can reach it.",
            Staying::OnBattery => {
                "May sleep, as it runs on battery. The app on your phone can change that."
            }
            Staying::Cannot => "May sleep: KalaReach couldn't keep it awake.",
        };
        let _ = writeln!(text, "\n{awake}");
        let _ = writeln!(text, "Your phone calls this computer {}.", clean(&machine.name));
        let source = update::FROM_SOURCE;
        let system = clean(&machine.system);
        let _ = writeln!(text, "kr {}{source} on {system}", machine.version);
        if !machine.id.is_empty() {
            let _ = writeln!(text, "This computer's id: {}", machine.id);
        }
        let _ = writeln!(text, "Log: {}", paths::log().display());
    }
    text
}

/// A line for each of these phones, with the number that `kr remove` takes.
pub fn phone_rows(phones: &[Phone], which: &[usize], now: u64, colours: bool) -> String {
    let names: Vec<String> = which.iter().map(|&at| clean(&phones[at].name)).collect();
    let width = names.iter().map(|name| name.chars().count()).max().unwrap_or(0).min(40);
    let digits = phones.len().to_string().len();
    let mut text = String::new();
    for (&at, name) in which.iter().zip(&names) {
        let number = at + 1;
        let seen = paint(&seen(&phones[at], now), Tone::Faint, colours);
        let _ = writeln!(text, "  {number:>digits$}  {name:width$}   {seen}");
    }
    text
}

/// What a session is called, by the list and by the commands that name one.
pub fn name(session: &Session) -> String {
    if at_the_prompt(session) { "Terminal".to_owned() } else { clean(&session.title) }
}

fn row(listed: &Listed, home: &str, now: u64) -> [String; 4] {
    let session = &listed.session;
    [
        listed.number.to_string(),
        out::fit(&name(session), 24),
        out::fit(&out::folder(&clean(&session.folder), home), 32),
        out::fit(&doing(session, now), DOING),
    ]
}

/// A shell that waits for a command.
fn at_the_prompt(session: &Session) -> bool {
    session.app.as_deref() == Some("shell")
        && !matches!(session.state, SessionState::Working { .. })
}

/// How much room there is for what a session does.
const DOING: usize = 64;

/// What a session does, in words.
fn doing(session: &Session, now: u64) -> String {
    let line = clean(&session.line);
    let agent = session.kind == SessionKind::Agent;
    // How long, once it says something: "for 0 s" says nothing.
    let for_long = |since: u64, from: u64| match now.saturating_sub(since) {
        length if length < from => String::new(),
        length => format!(" for {}", out::length(length)),
    };
    if let Some(since) = session.password {
        return format!("waits for a password{}", for_long(since, 10_000));
    }
    // What an agent was asked last tells two in one folder apart.
    let asked = match clean(&session.detail) {
        detail if !agent || detail.is_empty() => String::new(),
        detail => format!(": {detail}"),
    };
    match session.state {
        SessionState::Idle if agent && (line.is_empty() || session.line == session.detail) => {
            format!("ready{asked}")
        }
        SessionState::Idle if !line.is_empty() => {
            // The line can be long, and somebody's own words. When it was stays to be seen.
            let ago = format!(" ({})", ago(session.active, now));
            out::fit(&line, DOING - ago.chars().count()) + &ago
        }
        SessionState::Idle if at_the_prompt(session) => {
            let last = match clean(&session.detail) {
                detail if detail.is_empty() => String::new(),
                detail => format!(", last {detail}"),
            };
            format!("nothing running{}{last}", for_long(session.active, 60_000))
        }
        SessionState::Idle => "open".to_owned(),
        SessionState::Working { since } if agent => format!("working{}", for_long(since, 10_000)),
        SessionState::Working { since } => format!("running{}", for_long(since, 10_000)),
        SessionState::NeedsYou { since } => {
            // "Needs you" says it already.
            let what = ["Waits for you: ", "Asks you: "]
                .iter()
                .find_map(|said| line.strip_prefix(said))
                .unwrap_or(&line);
            let colon = if what.is_empty() { "" } else { ": " };
            format!("needs you{}{colon}{what}", for_long(since, 10_000))
        }
        // A command's line says which one it was.
        SessionState::Finished { at, .. } if !agent && !line.is_empty() => {
            format!("{line} {}", ago(at, now))
        }
        SessionState::Finished { at, failed } => {
            let how = if failed { "failed" } else { "finished" };
            format!("{how} {}{asked}", ago(at, now))
        }
        SessionState::Unknown => format!("started {}", ago(session.started, now)),
    }
}

fn ago(then: u64, now: u64) -> String {
    match now.saturating_sub(then) {
        ..60_000 => "just now".to_owned(),
        length => format!("{} ago", out::length(length)),
    }
}

fn tone(state: SessionState) -> Tone {
    match state {
        SessionState::NeedsYou { .. } => Tone::Look,
        SessionState::Finished { failed: true, .. } => Tone::Bad,
        SessionState::Finished { .. } => Tone::Good,
        SessionState::Idle => Tone::Faint,
        _ => Tone::Plain,
    }
}

fn seen(phone: &Phone, now: u64) -> String {
    match phone.seen {
        _ if phone.here => "connected now".to_owned(),
        Some(seen) => format!("last used {}", ago(seen, now)),
        None => format!("added {}", ago(phone.paired, now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::{Machine, MachineSettings, Os, TermSize};

    const NOW: u64 = 100_000_000_000;

    fn session(app: &str, title: &str, folder: &str, state: SessionState, line: &str) -> Session {
        Session {
            id: "a1b2c3d4e5f6".to_owned(),
            title: title.to_owned(),
            app: (!app.is_empty()).then(|| app.to_owned()),
            front: 1,
            folder: folder.to_owned(),
            state,
            line: line.to_owned(),
            kind: if app == "claude" { SessionKind::Agent } else { SessionKind::Shell },
            window: true,
            size: TermSize { cols: 120, rows: 40 },
            started: NOW - 7_200_000,
            active: NOW - 5_000,
            commands: Vec::new(),
            can_queue: false,
            detail: String::new(),
            password: None,
            takes_files: false,
            dark: None,
        }
    }

    #[test]
    fn agents_at_rest_say_what_they_were_asked_last() {
        let says = |state, line: &str, detail: &str| {
            let agent = session("claude", "Claude Code", "/Users/riley/tides", state, line);
            doing(&Session { detail: detail.to_owned(), ..agent }, NOW)
        };
        let idle = SessionState::Idle;
        assert_eq!(says(idle, "", ""), "ready");
        assert_eq!(says(idle, "Write tests", "Write tests"), "ready: Write tests");
        assert_eq!(says(idle, "Tests pass", "Write tests"), "Tests pass (just now)");
        let finished = SessionState::Finished { at: NOW - 120_000, failed: false };
        assert_eq!(says(finished, "Tests pass", "Write tests"), "finished 2 min ago: Write tests");
    }

    #[test]
    fn one_phone_and_three_sessions() {
        let needs = SessionState::NeedsYou { since: NOW - 40_000 };
        let working = SessionState::Working { since: NOW - 180_000 };
        let mut status = Status {
            awake: Staying::default(),
            machine: Machine {
                id: String::new(),
                name: "Studio Mac".to_owned(),
                os: Os::Mac,
                system: "macOS 27.2".to_owned(),
                version: "0.1.0".to_owned(),
                home: "/Users/riley".to_owned(),
                can_show_windows: true,
                updating: false,
                settings: MachineSettings::default(),
            },
            sessions: vec![
                Listed {
                    number: 1,
                    session: session(
                        "claude",
                        "Claude Code",
                        "/Users/riley/code/shop",
                        needs,
                        "Waits for you: npm install",
                    ),
                },
                Listed {
                    number: 2,
                    session: session(
                        "",
                        "cargo build",
                        "/Users/riley/code/kr",
                        working,
                        "cargo build",
                    ),
                },
                Listed {
                    number: 3,
                    session: Session {
                        detail: "git status".to_owned(),
                        ..session("shell", "zsh", "/Users/riley", SessionState::Idle, "")
                    },
                },
            ],
            asks: Vec::new(),
            phones: vec![Phone {
                id: "p".to_owned(),
                name: "Riley's iPhone".to_owned(),
                paired: NOW - 259_200_000,
                seen: Some(NOW),
                here: true,
                this: false,
            }],
            reach: Reach::default(),
            tried: Some(NOW - 300_000),
            account: Some("riley@example.org".to_owned()),
            apps: Vec::new(),
            left: Vec::new(),
            unsaved: false,
        };
        let expected = "\
KalaReach is on.
Signed in as riley@example.org.

Phones that can get in
  1  Riley's iPhone   connected now
Somebody tried a pairing code that was used already, 5 min ago. Check the phones above.

Sessions
  1  Claude Code  ~/code/shop  needs you for 40 s: npm install
  2  cargo build  ~/code/kr    running for 3 min
  3  Terminal     ~            nothing running, last git status

Answer on your phone, or type kr open 1.
";
        assert_eq!(draw(&status, None, &[], false, NOW, false), expected);

        let phones = std::mem::take(&mut status.phones);
        let text = draw(&status, None, &[], false, NOW, false);
        assert!(
            text.contains(
                "\nSomebody tried a pairing code that was used already, 5 min \
            ago.\n"
            ),
            "{text}"
        );
        status.phones = phones;

        status.reach = Reach::NoNetwork { since: NOW - 180_000 };
        let text = draw(&status, None, &[], false, NOW, false);
        assert_eq!(
            text.lines().next().unwrap(),
            "Your phones can't reach this computer right now. It has had no network for 3 min."
        );
    }
}
