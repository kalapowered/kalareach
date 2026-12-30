// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a session leaves with its holder, so that the next main process goes on where this one
//! was. It is one blob, so that its parts always fit each other.

use super::talk::Talk;
use kr_wire::{SessionState, TermSize};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "kr";
const MAGIC: &[u8; 4] = b"KRS1";
/// The holder keeps at most 16 MB.
const MOST: usize = 12 * 1024 * 1024;

/// What the session's task knows.
pub struct Parts {
    /// The output that the snapshot has in it ends here.
    pub offset: u64,
    pub size: TermSize,
    pub front: u64,
    /// The process id of the program in front, or zero when it is the shell.
    pub program: u32,
    pub marked: bool,
    pub prompted_at: u64,
    /// Where the view had the end of the prompt.
    pub prompt_end: Option<(usize, usize, String)>,
    /// The command that runs, and since when.
    pub command: Option<(String, u64)>,
    pub snapshot: Vec<u8>,
    pub shell: Option<Vec<u8>>,
    /// The module of the program in front, with the program's name.
    pub over: Option<(String, Vec<u8>)>,
    /// What is still to be typed at the first prompt.
    pub startup: Option<String>,
    /// Something was typed since the session began.
    pub fed: bool,
    /// Where the shell's process was at its last prompt.
    pub prompt_in: Option<String>,
    /// The prompt is on a full screen that a command left on.
    pub left_full: bool,
}

/// What the hub knows about it.
pub struct Kept {
    pub talk: Talk,
    pub state: SessionState,
    pub line: String,
    pub title: String,
    /// As the phones saw it, which need not be where the shell's process is.
    pub folder: String,
    pub ran: String,
    pub active: u64,
    pub number: u32,
    /// Started again after a reboot and not used since. Nothing from an earlier version.
    pub restored: Option<bool>,
    /// When a phone last typed into it, in milliseconds since 1970.
    pub phone_typed: u64,
    /// In no list, because its window shows another session.
    pub hidden: bool,
}

/// What the next task goes on with.
pub struct Resumed {
    pub front: u64,
    pub program: u32,
    pub marked: bool,
    pub prompted_at: u64,
    pub command: Option<(String, u64)>,
    pub shell: Option<Vec<u8>>,
    pub over: Option<(String, Vec<u8>)>,
    pub startup: Option<String>,
    pub fed: bool,
    pub prompt_in: Option<String>,
    pub left_full: bool,
}

#[derive(Serialize, Deserialize)]
struct Head {
    offset: u64,
    cols: u16,
    rows: u16,
    front: u64,
    program: u32,
    marked: bool,
    #[serde(default)]
    prompted_at: u64,
    #[serde(default)]
    prompt_end: Option<(usize, usize, String)>,
    command: Option<(String, u64)>,
    state: SessionState,
    line: String,
    title: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    ran: String,
    active: u64,
    number: u32,
    #[serde(default)]
    startup: Option<String>,
    // An earlier version doesn't say, and then a line is typed as that one did.
    #[serde(default = "yes")]
    fed: bool,
    #[serde(default)]
    restored: Option<bool>,
    #[serde(default)]
    phone_typed: u64,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    prompt_in: Option<String>,
    #[serde(default)]
    left_full: bool,
    talk: Talk,
    /// The lengths of what follows the head.
    snapshot: usize,
    shell: Option<usize>,
    over: Option<(String, usize)>,
}

fn yes() -> bool {
    true
}

pub fn pack(parts: &Parts, kept: Kept) -> Option<Vec<u8>> {
    let mut head = Head {
        offset: parts.offset,
        cols: parts.size.cols,
        rows: parts.size.rows,
        front: parts.front,
        program: parts.program,
        marked: parts.marked,
        prompted_at: parts.prompted_at,
        prompt_end: parts.prompt_end.clone(),
        command: parts.command.clone(),
        state: kept.state,
        line: kept.line,
        title: kept.title,
        folder: kept.folder,
        ran: kept.ran,
        active: kept.active,
        number: kept.number,
        startup: parts.startup.clone(),
        fed: parts.fed,
        restored: kept.restored,
        phone_typed: kept.phone_typed,
        hidden: kept.hidden,
        prompt_in: parts.prompt_in.clone(),
        left_full: parts.left_full,
        talk: kept.talk,
        snapshot: parts.snapshot.len(),
        shell: parts.shell.as_ref().map(Vec::len),
        over: parts.over.as_ref().map(|(name, blob)| (name.clone(), blob.len())),
    };
    let rest = [
        parts.snapshot.as_slice(),
        parts.shell.as_deref().unwrap_or_default(),
        parts.over.as_ref().map(|(_, blob)| blob.as_slice()).unwrap_or_default(),
    ];
    let rest_len: usize = rest.iter().map(|part| part.len()).sum();
    loop {
        let json = serde_json::to_vec(&head).ok()?;
        let over = (json.len() + rest_len).saturating_sub(MOST);
        if over == 0 {
            let mut blob = Vec::with_capacity(8 + json.len() + rest_len);
            blob.extend_from_slice(MAGIC);
            blob.extend((json.len() as u32).to_be_bytes());
            blob.extend(json);
            rest.iter().for_each(|part| blob.extend_from_slice(part));
            return Some(blob);
        }
        head.talk = head.talk.smaller(over)?;
    }
}

pub struct Unpacked {
    pub offset: u64,
    pub size: TermSize,
    pub snapshot: Vec<u8>,
    pub prompt_end: Option<(usize, usize, String)>,
    pub kept: Kept,
    pub resumed: Resumed,
}

/// Nothing for a blob that this version can't read. The session then starts afresh.
pub fn unpack(blob: &[u8]) -> Option<Unpacked> {
    let rest = blob.strip_prefix(MAGIC)?;
    let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let head: Head = serde_json::from_slice(rest.get(4..4 + len)?).ok()?;
    let mut rest = rest.get(4 + len..)?;
    let mut take = |len: usize| {
        let (part, after) = rest.split_at_checked(len)?;
        rest = after;
        Some(part.to_vec())
    };
    let snapshot = take(head.snapshot)?;
    let shell = match head.shell {
        Some(len) => Some(take(len)?),
        None => None,
    };
    let over = match head.over {
        Some((name, len)) => Some((name, take(len)?)),
        None => None,
    };
    Some(Unpacked {
        offset: head.offset,
        size: TermSize { cols: head.cols, rows: head.rows },
        snapshot,
        prompt_end: head.prompt_end,
        kept: Kept {
            talk: head.talk,
            state: head.state,
            line: head.line,
            title: head.title,
            folder: head.folder,
            ran: head.ran,
            active: head.active,
            number: head.number,
            restored: head.restored,
            phone_typed: head.phone_typed,
            hidden: head.hidden,
        },
        resumed: Resumed {
            front: head.front,
            program: head.program,
            marked: head.marked,
            prompted_at: head.prompted_at,
            command: head.command,
            shell,
            over,
            startup: head.startup,
            fed: head.fed,
            prompt_in: head.prompt_in,
            left_full: head.left_full,
        },
    })
}
