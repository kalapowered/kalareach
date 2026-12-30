// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr pair` in the terminal: the code, its QR code and how long it has left, in 80 by 24.

use super::PairNews;
use qrcodegen::{QrCode, QrCodeEcc};
use std::fmt::Write as _;
use std::io::{IsTerminal, Write, stdin, stdout};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, sleep};

/// White modules around the code, so a phone finds its edges on a dark background too.
const QUIET: i32 = 3;
/// How long there may be nothing to see before the person hears why.
const SLOW: Duration = Duration::from_secs(10);

/// A code is only for somebody who looks at it: a program that runs `kr pair` could read it.
pub fn can_show() -> bool {
    stdin().is_terminal() && stdout().is_terminal()
}

/// Draws the code and waits. `say` takes the person's yes or no when a phone of their account
/// compares digits.
pub async fn show_pairing(
    mut news: mpsc::Receiver<PairNews>,
    say: mpsc::Sender<String>,
) -> ExitCode {
    if !can_show() {
        eprintln!("Type kr pair in a terminal window.");
        return ExitCode::FAILURE;
    }
    // Lines that the current code takes, to draw the next one over it.
    let mut lines = 0;
    let mut shown = false;
    let mut until: Option<Instant> = None;
    // Digits were shown, so the code on screen is not drawn over any more.
    let mut compared = false;
    let mut tick = interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let slow = sleep(SLOW);
    tokio::pin!(slow);
    let mut told = false;
    // The one comparison with a phone of the account has been had.
    let mut tried = false;
    // Wrong tries used the code up, so another one is due.
    let mut due = false;
    loop {
        tokio::select! {
            // No code yet, or none after the last one ran out.
            () = &mut slow, if !told => {
                told = true;
                until = None;
                println!("\r\x1b[2K\n  No connection yet. Check that this computer is online.");
                println!("  Still trying. Press Ctrl+C to stop.");
                lines += if shown { 3 } else { 0 };
            }
            item = news.recv() => match item {
                Some(PairNews::Code { .. }) if compared => {}
                Some(PairNews::Code { code, link, seconds, first, account }) => {
                    let account = account.as_deref().filter(|_| !tried);
                    let block = block(&code, &link, account, shown, first);
                    if shown {
                        // Over the old one: up to its first line, and clear from there.
                        print!("\r\x1b[{lines}A\x1b[J");
                    }
                    print!("{block}");
                    lines = block.matches('\n').count();
                    shown = true;
                    until = Some(Instant::now() + Duration::from_secs(seconds));
                    left(until);
                    let next = Duration::from_secs(seconds) + SLOW;
                    slow.as_mut().reset(tokio::time::Instant::now() + next);
                    told = false;
                }
                Some(PairNews::Wrong { left: tries }) => {
                    let more = if tries == 1 { "try" } else { "tries" };
                    let text = match tries {
                        0 => "Somebody typed a wrong code three times.".to_owned(),
                        _ => format!("Somebody typed a wrong code. {tries} {more} left."),
                    };
                    println!("\r\x1b[2K  {text}");
                    lines += 1;
                    left(until);
                    due = tries == 0;
                }
                Some(PairNews::Compare { digits }) => {
                    (compared, until) = (true, None);
                    let (first, last) = digits.split_at(digits.len() / 2);
                    // No name here: whoever asks picks it, and could write digits into it.
                    println!("\r\x1b[2K\n  A phone wants to connect to this computer.\n");
                    println!("      {first} {last}\n");
                    println!("  Tap this number on your phone. If your phone asks nothing, somebody");
                    println!("  else is asking: press Ctrl+C.\n");
                }
                Some(PairNews::Type) => {
                    let digits = typed("  Your phone shows two digits now. Type them here: ").await;
                    let _ = say.send(digits).await;
                }
                Some(PairNews::Failed { text }) => {
                    println!("\r\x1b[2K  {text}");
                    println!("  Type kr pair to try again.");
                    return ExitCode::FAILURE;
                }
                Some(PairNews::Paired { name, id, asks, removed, back }) => {
                    println!("\r\x1b[2K  {name} is paired.");
                    for gone in &removed {
                        println!("  {gone} was removed from your account, so it can't get in any more.");
                    }
                    if back {
                        println!("  Your account had removed {name} from this computer before.");
                    }
                    if back || !removed.is_empty() {
                        println!("  If that wasn't you, type kr sign-out.");
                    }
                    println!("  Not your phone? Type {}", how_to_remove(&name, &id));
                    if asks {
                        println!("\n  macOS asks now if kr may open your folders and use your network.");
                        println!("  Click Allow, so that sessions from your phone can open your files");
                        println!("  and your phone can connect straight to this Mac.");
                    }
                    return ExitCode::SUCCESS;
                }
                Some(PairNews::Note { text }) => {
                    tried = true;
                    println!("\r\x1b[2K  {text}");
                    lines += text.lines().count();
                    left(until);
                }
                Some(PairNews::Trouble { text }) => {
                    // No code works now, so there is nothing to count down.
                    until = None;
                    // The words say what is wrong, unless a next code is due and may never come.
                    told = !due;
                    if due {
                        slow.as_mut().reset(tokio::time::Instant::now() + 2 * SLOW);
                        due = false;
                    }
                    println!("\r\x1b[2K  {text}");
                    lines += text.lines().count();
                }
                None => {
                    println!("\r\x1b[2K  No phone was paired.");
                    return ExitCode::FAILURE;
                }
            },
            _ = tick.tick(), if until.is_some() => {
                // The window is gone, and with it whoever looked at the code.
                if !can_show() {
                    return ExitCode::FAILURE;
                }
                left(until);
            }
        }
    }
}

/// The command that removes a phone. Its name is whatever the phone said, so one that a shell
/// would read as more than a name is not put into a command, nor one that `kr remove` would read
/// as the number of another phone.
fn how_to_remove(name: &str, id: &str) -> String {
    let plain =
        !name.contains(['"', '$', '`', '\\', '!', '%']) && name.trim().parse::<u64>().is_err();
    format!("kr remove \"{}\"", if plain { name } else { id })
}

/// Asks and reads one line. Only what is typed after the question counts.
async fn typed(question: &str) -> String {
    crate::system::forget_typed();
    print!("{question}");
    let _ = stdout().flush();
    let line = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        stdin().read_line(&mut line).map(|_| line)
    });
    match line.await {
        Ok(Ok(line)) => line.trim().to_owned(),
        _ => String::new(),
    }
}

/// The countdown, on the line that the cursor stays on.
fn left(until: Option<Instant>) {
    let Some(until) = until else { return };
    let seconds = until.saturating_duration_since(Instant::now()).as_secs();
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    print!(
        "\r\x1b[2K  This code works once and expires in {minutes}:{seconds:02}. Press Ctrl+C to stop."
    );
    let _ = stdout().flush();
}

/// For a person who starts at the computer, without the app.
pub fn get_the_app() -> String {
    format!("No app yet? Get it at {}/app", kr_brand::SITE.trim_start_matches("https://"))
}

fn block(code: &str, link: &str, account: Option<&str>, again: bool, first: bool) -> String {
    let mut block = String::new();
    let intro = if again {
        "Here is a new code."
    } else {
        "Open KalaReach on your phone, then scan this or type the code."
    };
    let _ = writeln!(block, "\n  {intro}");
    // One line either way: with "Signed in as" above it, all of this just fits into 24 lines.
    let app = if first { format!("  {}", get_the_app()) } else { String::new() };
    let _ = writeln!(block, "{app}");
    block.push_str(&qr(link).unwrap_or_default());
    let _ = write!(block, "\n  Code: {code}\n");
    if let Some(email) = account {
        let _ = writeln!(block, "  Or sign in on your phone with {email} and tap Add.");
    }
    block
}

/// Two modules a character, one above the other, in black on white whatever the terminal's
/// colours are.
fn qr(text: &str) -> Option<String> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let dark = |x: i32, y: i32| code.get_module(x, y);
    let colour = |dark: bool| if dark { 16 } else { 231 };
    let mut out = String::new();
    let edge = code.size() + QUIET;
    for y in (-QUIET..edge).step_by(2) {
        out.push_str("  ");
        for x in -QUIET..edge {
            let (top, bottom) = (colour(dark(x, y)), colour(dark(x, y + 1)));
            let _ = write!(out, "\x1b[38;5;{top};48;5;{bottom}m\u{2580}");
        }
        out.push_str("\x1b[0m\n");
    }
    Some(out)
}
