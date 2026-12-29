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
    /// The prompt is there and the person can type (OSC 133 B).
    Ready,
    /// A command starts, with its line if the shell gave it (OSC 133 C).
    Started {
        line: Option<String>,
    },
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
}

/// `133;A`, `133;C;cmdline_url=ls%20-l;aid=ab12`, `133;D;0;aid=ab12`.
pub fn shell(osc: &str) -> Option<ShellMark<'_>> {
    let mut parts = osc.strip_prefix("133;")?.split(';');
    let letter = parts.next()?;
    let mut aid = None;
    let mut line = None;
    let mut exit = None;
    for (i, part) in parts.enumerate() {
        match part.split_once('=') {
            Some(("aid", value)) => aid = Some(value),
            Some(("cmdline_url", value)) => line = Some(percent(value)),
            Some(_) => {}
            None if i == 0 => exit = part.parse().ok(),
            None => {}
        }
    }
    let mark = match letter {
        "A" => Mark::Prompt,
        "B" => Mark::Ready,
        "C" => Mark::Started { line },
        "D" => Mark::Ended { exit },
        _ => return None,
    };
    Some(ShellMark { mark, aid })
}

/// `7;file://host/Users/me/My%20Things`
pub fn folder(osc: &str) -> Option<String> {
    let path = local_path(osc.strip_prefix("7;")?)?;
    Some(path)
}

/// `0;title` and `2;title`.
pub fn title(osc: &str) -> Option<&str> {
    osc.strip_prefix("0;").or_else(|| osc.strip_prefix("2;"))
}

/// The path of a `file:` address.
fn local_path(address: &str) -> Option<String> {
    let rest = address.strip_prefix("file://")?;
    let path = percent(&rest[rest.find('/')?..]);
    // Windows: `/C:/Users` is `C:/Users`.
    let drive = path.as_bytes().get(2) == Some(&b':');
    let path = if drive { path[1..].to_owned() } else { path };
    // Any program can print one of these, so none may lead to another computer.
    (!system::elsewhere(Path::new(&path))).then_some(path)
}

/// An OSC 8 hyperlink to a file, or a file that iTerm's way sends (OSC 1337 `File=`).
pub fn gift(osc: &[u8]) -> Option<Gift> {
    let text = std::str::from_utf8(osc).ok()?;
    if let Some(link) = text.strip_prefix("8;") {
        let (_, address) = link.split_once(';')?;
        return local_path(address).map(Gift::Path);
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

/// Pictures in kitty's way (`ESC _ G`). Only whole files are kept: a PNG sent in pieces, or the path
/// of a file.
#[derive(Default)]
pub struct Kitty {
    pieces: Vec<u8>,
    taking: bool,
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
                let path = BASE64.decode(data.as_bytes()).ok()?;
                return String::from_utf8(path).ok().map(Gift::Path);
            }
            if key("f") != Some("100") || key("o").is_some() {
                return None;
            }
            self.taking = true;
            self.pieces.clear();
        }
        if self.pieces.len() + data.len() < 32 * 1024 * 1024 {
            self.pieces.extend_from_slice(data.as_bytes());
        }
        if more {
            return None;
        }
        self.taking = false;
        let bytes = BASE64.decode(&std::mem::take(&mut self.pieces)).ok()?;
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
