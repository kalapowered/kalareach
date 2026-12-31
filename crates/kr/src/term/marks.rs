// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the escape sequences that aren't drawing mean: our shells' marks, the folder, the title,
//! and the known ways for a program to hand somebody a file.

use crate::system;
use data_encoding::BASE64;
use std::path::Path;

/// Something in the output that isn't text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The shell is about to draw its prompt (OSC 133 A).
    Prompt,
    /// The prompt is there and the person can type (OSC 133 B). `asides`: this shell says when it
    /// has put aside what stands there. `wipes`: and when it has thrown it away.
    Ready {
        asides: bool,
        wipes: bool,
    },
    /// The shell waits for the rest of a line, and can't put aside what it has of it (OSC 133 P with
    /// `k=s`, or B with `more=1`).
    GoesOn,
    /// The shell has put aside what stood at its prompt, for a line from a phone (OSC 133 S).
    Aside,
    /// The shell has thrown away what was typed at its prompt, after a Stop from a phone (OSC 133 W).
    Wiped,
    /// A command starts, with its line if the shell gave it (OSC 133 C).
    Started {
        line: Option<String>,
    },
    /// The command's output ends here and its status follows (OSC 133 E). A shell may draw a mark of
    /// its own in between, at the end of output without a last new line.
    OutputOver,
    /// The command ended (OSC 133 D).
    Ended {
        exit: Option<i32>,
    },
    /// The shell is in this folder now (OSC 7).
    Folder(String),
    Title(String),
    Bell,
    /// A full-screen program came (`true`) or went.
    FullScreen(bool),
    /// The program named or sent a file: an OSC 8 link to it, or a picture for the terminal.
    Gave(Gift),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gift {
    /// A file on this machine.
    Path(String),
    /// A file that was sent through the terminal.
    Data { name: String, bytes: Vec<u8> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marked {
    /// Offset of the first byte of the sequence.
    pub from: u64,
    /// Offset of the first byte after it.
    pub at: u64,
    pub mark: Mark,
}

/// A mark of a shell, with the session that the shell said it is in.
pub struct ShellMark<'a> {
    pub mark: Mark,
    pub aid: Option<&'a str>,
    /// The line of a command that starts is the last one in the shell's history, and the shell can't
    /// tell whether it ran again or another line did that the person keeps out of the history.
    pub again: bool,
    /// This shell marks its prompts and nothing of its commands.
    pub silent: bool,
    /// This is a part of the prompt itself, which shows only once the command before has ended.
    pub ps1: bool,
    /// Something stands at the prompt already.
    pub typed: bool,
}

/// `133;A`, `133;C;cmdline_url=ls%20-l;aid=ab12`, `133;D;0;aid=ab12`.
pub fn shell(osc: &str) -> Option<ShellMark<'_>> {
    let mut parts = osc.strip_prefix("133;")?.split(';');
    let letter = parts.next()?;
    let mut aid = None;
    let mut again = false;
    let mut silent = false;
    let mut asides = false;
    let mut wipes = false;
    let mut typed = false;
    let mut ps1 = false;
    let mut more = false;
    let mut line = None;
    let mut exit = None;
    for (i, part) in parts.enumerate() {
        match part.split_once('=') {
            Some(("aid", value)) => aid = Some(value),
            Some(("again", _)) => again = true,
            Some(("said", _)) => silent = true,
            Some(("aside", _)) => asides = true,
            Some(("wipe", _)) => wipes = true,
            Some(("typed", _)) => typed = true,
            Some(("ps1", value)) => ps1 = value == "1",
            Some(("more", _)) => more = true,
            Some(("k", kind)) => more = kind.starts_with('s'),
            // What a shell ran may be typed again from a phone, so no key may hide in it.
            Some(("cmdline_url", value)) => {
                line = Some(percent(value)).filter(|line| !hides_keys(line, &['\n', '\t']));
            }
            Some(_) => {}
            None if i == 0 => exit = part.parse().ok(),
            None => {}
        }
    }
    let mark = match letter {
        "A" => Mark::Prompt,
        "B" if !more => Mark::Ready { asides, wipes },
        "B" | "P" if more => Mark::GoesOn,
        "S" => Mark::Aside,
        "W" => Mark::Wiped,
        "C" => Mark::Started { line },
        "D" => Mark::Ended { exit },
        "E" => Mark::OutputOver,
        _ => return None,
    };
    Some(ShellMark { mark, aid, again, silent, ps1, typed })
}

/// `7;file://host/Users/me/My%20Things`
pub fn folder(osc: &str) -> Option<String> {
    let path = local_path(osc.strip_prefix("7;")?)?;
    // No system has a longer one, and it goes to the phones with every change.
    (path.len() <= 32 * 1024).then_some(path)
}

/// `0;title` and `2;title`.
pub fn title(osc: &str) -> Option<&str> {
    osc.strip_prefix("0;").or_else(|| osc.strip_prefix("2;"))
}

/// The path of a `file:` address.
fn local_path(address: &str) -> Option<String> {
    let rest = address.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    // A shell that only fills in its folder can't encode it, and no address has Windows's own `\`.
    let encoded = path.as_bytes().get(2..4) != Some(br":\");
    let path = if encoded { percent(path) } else { path.to_owned() };
    // A folder's name can be made to end the line it is typed in.
    if hides_keys(&path, &[]) {
        return None;
    }
    // Windows: `/C:/Users` is `C:\Users`, as that system writes it.
    let drive = path.as_bytes().get(2) == Some(&b':');
    let path = if drive { path[1..].replace('/', "\\") } else { path };
    // Any program can print one of these, so none may lead to another computer.
    (!system::elsewhere(Path::new(&path))).then_some(path)
}

/// An OSC 8 hyperlink to a file, or a file that iTerm's way sends (OSC 1337 `File=`).
pub fn gift(osc: &[u8]) -> Option<Gift> {
    let text = std::str::from_utf8(osc).ok()?;
    if let Some(link) = text.strip_prefix("8;") {
        let (_, address) = link.split_once(';')?;
        // A file on another computer, such as over ssh, isn't one here.
        let host = address.strip_prefix("file://")?.split('/').next()?;
        return local_path(address).filter(|_| here(host)).map(Gift::Path);
    }
    let (args, data) = text.strip_prefix("1337;File=")?.split_once(':')?;
    let name = args
        .split(';')
        .find_map(|arg| arg.strip_prefix("name="))
        .and_then(|name| BASE64.decode(name.as_bytes()).ok())
        .map(|name| String::from_utf8_lossy(&name).into_owned());
    let bytes = BASE64.decode(data.as_bytes()).ok()?;
    let name = name.unwrap_or_else(|| format!("image{}", extension(&bytes)));
    Some(Gift::Data { name, bytes })
}

/// A control character, which a terminal reads as a key.
fn hides_keys(text: &str, allowed: &[char]) -> bool {
    text.chars().any(|c| c.is_control() && !allowed.contains(&c))
}

/// The host of a `file:` address means this computer.
fn here(host: &str) -> bool {
    let first = |name: &str| name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    host.is_empty() || host.eq_ignore_ascii_case("localhost") || first(host) == first(&host_name())
}

#[cfg(unix)]
fn host_name() -> String {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is as long as it says.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return String::new();
    }
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).into_owned()
}

#[cfg(windows)]
fn host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// A picture that is longer than this, as text, is left out.
const PICTURE: usize = 16 << 20;

/// Pictures in kitty's way (`ESC _ G`). Only whole files are kept: a PNG sent in pieces, or the path
/// of a file.
#[derive(Default)]
pub struct Kitty {
    pieces: Vec<u8>,
    taking: bool,
    /// The one being taken is too long.
    dropped: bool,
}

impl Kitty {
    pub fn take(&mut self, apc: &[u8]) -> Option<Gift> {
        let command = std::str::from_utf8(apc.strip_prefix(b"G")?).ok()?;
        let (keys, data) = command.split_once(';').unwrap_or((command, ""));
        let key =
            |name: &str| keys.split(',').find_map(|key| key.strip_prefix(name)?.strip_prefix('='));
        let more = key("m") == Some("1");
        if !self.taking {
            // Only transmissions that say they are PNGs or files. Queries and deletions aren't.
            if matches!(key("a"), Some("q" | "d" | "p")) {
                return None;
            }
            if matches!(key("t"), Some("f" | "t")) {
                let path = String::from_utf8(BASE64.decode(data.as_bytes()).ok()?).ok()?;
                return (!hides_keys(&path, &[])).then_some(Gift::Path(path));
            }
            if key("f") != Some("100") || key("o").is_some() {
                return None;
            }
            self.taking = true;
            self.dropped = false;
            self.pieces.clear();
        }
        self.dropped |= self.pieces.len() + data.len() > PICTURE;
        if self.dropped {
            self.pieces = Vec::new();
        } else {
            self.pieces.extend_from_slice(data.as_bytes());
        }
        if more {
            return None;
        }
        self.taking = false;
        let pieces = std::mem::take(&mut self.pieces);
        if self.dropped {
            return None;
        }
        let bytes = BASE64.decode(&pieces).ok()?;
        Some(Gift::Data { name: "image.png".into(), bytes })
    }
}

fn extension(bytes: &[u8]) -> &'static str {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => ".png",
        [0xff, 0xd8, ..] => ".jpg",
        [b'G', b'I', b'F', ..] => ".gif",
        [b'%', b'P', b'D', b'F', ..] => ".pdf",
        _ => "",
    }
}

fn percent(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let rest = bytes.clone();
            let hex = |b: Option<u8>| b.and_then(|b| (b as char).to_digit(16));
            if let (Some(high), Some(low)) = (hex(bytes.next()), hex(bytes.next())) {
                out.push((high * 16 + low) as u8);
                continue;
            }
            bytes = rest;
        }
        out.push(byte);
    }
    String::from_utf8_lossy(&out).into_owned()
}
