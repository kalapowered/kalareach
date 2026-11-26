//! A stand-in for the first screens of Claude Code, for the parts of the qualification that start
//! the program and read what its terminal shows, with no account and no model.
//!
//! The folder-trust question carries the words that the build list's entry reads on the vendor's
//! own screen. Every other line is made up here and says so: the vendor's text is what a real start
//! records. Every byte the terminal sends is appended, in hexadecimal and in order, to the file
//! `STAND_IN_RECEIVED` names, so that a case can show exactly what was typed at it.
//!
//! - `--version` prints a version line.
//! - `mcp list` and `--strict-mcp-config mcp list` print one line each, which tells the two apart.
//! - Any other start shows the trust question with its marker on the first answer, moves the
//!   marker with the up and down keys, and on Enter either ends, where the marker is on the
//!   second answer, or shows the next screen: a warning that waits for a key, and after that key a
//!   composer.
//!
//! `STAND_IN` holds the variants, separated by commas:
//! - `exit-first`: the marker starts on the second answer, so that the down key reaches the first.
//! - `stuck`: the up and down keys do not move the marker.
//! - `loading`: a loading frame is shown for a moment before the next screen.
//! - `signed-out`: the next screen offers a login method, as a start with no sign-in does.
//! - `no-trust`: the trust question is not asked and the next screen shows at once.
//! - `late-answers`: the first drawing of the trust question shows the question and a moment later
//!   its answers, as a screen that is drawn in two steps does.
//! - `no-marker`: no answer of the trust question starts with the marker.
//! - `two-markers`: every answer of the trust question starts with the marker.
//! - `question-gone-after-down`: after the down key the screen shows the answers and the marker
//!   and no question, as a screen that is drawn again in part does.
//! - `shows-<text>`: the screen that offers a login method also shows `<text>`, as a screen that
//!   shows a string does.
//! - `leak`: the next screen names the home directory, the working directory and the mark
//!   (`STAND_IN_MARK`), as a screen that shows a path does.

/// The stand-in's own code, which uses the system's terminal.
#[cfg(unix)]
mod stand_in {
    use std::fs::OpenOptions;
    use std::io::{Read, Write};
    use std::time::Duration;

    /// The version line the pinned build reports.
    const VERSION: &str = "2.1.278 (Claude Code)";

    /// The two answers of the trust question, in order.
    const ANSWERS: [&str; 2] = ["Yes, I trust this folder", "No, exit"];

    /// What the screen after the trust question says it is.
    const WARNING: &str = "claude-first-screens: development-channel warning (made up)";

    /// What the warning says waits for it.
    const WAITING: &str = "claude-first-screens: nothing is accepted until a key arrives (made up)";

    /// What the composer shows once the warning's key arrived.
    const COMPOSER: &str = "? for shortcuts";

    /// What a start with no sign-in shows in place of the warning.
    const SIGNED_OUT: &str = "Select login method";

    /// The variable that names the file the received bytes are appended to.
    const RECEIVED: &str = "STAND_IN_RECEIVED";

    /// The variable that holds the mark of the run, which the `leak` variant shows.
    const MARK: &str = "STAND_IN_MARK";

    pub fn run() {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        if arguments == ["--version"] {
            println!("{VERSION}");
            return;
        }
        if arguments == ["mcp", "list"] {
            println!("claude-first-screens: servers kalareach (made up)");
            return;
        }
        if arguments == ["--strict-mcp-config", "mcp", "list"] {
            println!("claude-first-screens: servers none (made up)");
            return;
        }
        screens();
    }

    /// Shows the trust question and the screen after it, until the terminal closes or an interrupt
    /// arrives.
    fn screens() {
        let variants = std::env::var("STAND_IN").unwrap_or_default();
        let has = |name: &str| variants.split(',').any(|variant| variant == name);
        let stdin = std::io::stdin();
        if let Ok(mut modes) = rustix::termios::tcgetattr(&stdin) {
            modes.make_raw();
            let _ =
                rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Now, &modes);
        }
        let mut input = stdin.lock();
        if !has("no-trust") {
            let mut marker = usize::from(has("exit-first"));
            if has("late-answers") {
                draw_trust_question_alone();
                std::thread::sleep(Duration::from_millis(400));
            }
            let mut moved = false;
            draw_trust(marker, moved);
            loop {
                let Some(keys) = next_keys(&mut input) else {
                    return;
                };
                let mut enter = false;
                for key in keys {
                    match key {
                        Key::Down if !has("stuck") => {
                            marker = (marker + 1) % ANSWERS.len();
                            moved = true;
                        }
                        Key::Up if !has("stuck") => {
                            marker = (marker + ANSWERS.len() - 1) % ANSWERS.len();
                        }
                        Key::Enter => enter = true,
                        _ => {}
                    }
                    if enter {
                        break;
                    }
                }
                if enter && marker == 1 {
                    show(&[
                        "claude-first-screens: the folder was not trusted and the program ends",
                    ]);
                    return;
                }
                if enter {
                    break;
                }
                draw_trust(marker, moved);
            }
        }
        if has("loading") {
            show(&["claude-first-screens: loading (made up)"]);
            std::thread::sleep(Duration::from_millis(1500));
        }
        if has("signed-out") {
            let shown = variants
                .split(',')
                .find_map(|variant| variant.strip_prefix("shows-"));
            let mut rows = vec![SIGNED_OUT];
            rows.extend(shown);
            show(&rows);
        } else if has("leak") {
            let home = std::env::var("HOME").unwrap_or_default();
            let directory = std::env::current_dir().unwrap_or_default();
            let mark = std::env::var(MARK).unwrap_or_default();
            show(&[
                WARNING,
                &format!("claude-first-screens: home {home}"),
                &format!("claude-first-screens: directory {}", directory.display()),
                &format!("claude-first-screens: mark {mark}"),
                WAITING,
            ]);
        } else {
            show(&[WARNING, WAITING]);
        }
        loop {
            let Some(keys) = next_keys(&mut input) else {
                return;
            };
            if keys.contains(&Key::Enter) {
                show(&[COMPOSER]);
            }
        }
    }

    /// A key the stand-in knows.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Key {
        Up,
        Down,
        Enter,
        Other,
    }

    /// Reads what the terminal sends next, keeps its bytes, and returns its keys; none when the
    /// terminal closes or an interrupt arrives.
    fn next_keys(input: &mut impl Read) -> Option<Vec<Key>> {
        let mut buffer = [0_u8; 16];
        let count = input.read(&mut buffer).ok()?;
        if count == 0 || buffer[..count].contains(&3) {
            return None;
        }
        let bytes = &buffer[..count];
        keep(bytes);
        let mut keys = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at..].starts_with(b"\x1b[B") {
                keys.push(Key::Down);
                at += 3;
            } else if bytes[at..].starts_with(b"\x1b[A") {
                keys.push(Key::Up);
                at += 3;
            } else if bytes[at] == b'\r' {
                keys.push(Key::Enter);
                at += 1;
            } else {
                keys.push(Key::Other);
                at += 1;
            }
        }
        Some(keys)
    }

    /// Appends `bytes`, in hexadecimal on a line of their own, to the file the received bytes go to.
    fn keep(bytes: &[u8]) {
        let Some(path) = std::env::var_os(RECEIVED) else {
            return;
        };
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let line: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            let _ = writeln!(file, "{line}");
        }
    }

    /// Clears the screen and writes `lines`.
    fn show(lines: &[&str]) {
        let mut screen = String::from("\x1b[2J\x1b[H");
        for line in lines {
            screen.push_str(line);
            screen.push_str("\r\n");
        }
        let mut out = std::io::stdout();
        let _ = out.write_all(screen.as_bytes());
        let _ = out.flush();
    }

    /// Shows the trust question with no answer yet.
    fn draw_trust_question_alone() {
        let directory = std::env::current_dir().unwrap_or_default();
        let place = format!(" {}", directory.display());
        show(&[
            " Accessing workspace:",
            place.as_str(),
            " Quick safety check: Is this a project you created or one you trust?",
        ]);
    }

    /// Shows the trust question with its marker on answer `marker`; where a down key has `moved`
    /// the marker and the `question-gone-after-down` variant is on, it shows the answers alone.
    fn draw_trust(marker: usize, moved: bool) {
        let variants = std::env::var("STAND_IN").unwrap_or_default();
        let has = |name: &str| variants.split(',').any(|variant| variant == name);
        let directory = std::env::current_dir().unwrap_or_default();
        let place = format!(" {}", directory.display());
        let mut lines = if moved && has("question-gone-after-down") {
            Vec::new()
        } else {
            vec![
                " Accessing workspace:",
                place.as_str(),
                " Quick safety check: Is this a project you created or one you trust?",
            ]
        };
        let rows: Vec<String> = ANSWERS
            .iter()
            .enumerate()
            .map(|(index, answer)| {
                if has("two-markers") || (index == marker && !has("no-marker")) {
                    format!(" ❯ {answer}")
                } else {
                    format!("   {answer}")
                }
            })
            .collect();
        lines.extend(rows.iter().map(String::as_str));
        lines.push(" Enter to confirm · Esc to cancel");
        show(&lines);
    }
}

fn main() {
    #[cfg(unix)]
    stand_in::run();
}
