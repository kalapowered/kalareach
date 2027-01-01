// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a session leaves with its holder, so that the next main process goes on where this one
//! was. It is one blob, so that its parts always fit each other.

use super::Cx;
use super::talk::Talk;
use crate::hold::{self, Client, Closed};
use kr_wire::{SessionState, TermSize};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A version from before plugins reads and writes the same. It skips what it doesn't know, so an
/// update that is taken back goes on from here and not from what was before it.
const NAME: &str = "kr";
/// The messages that were on their way to an agent. By itself, because it is kept before each one
/// is sent, and because it is never left out for want of room.
const SENT: &str = "sent";
const MAGIC: &[u8; 4] = b"KRS1";
/// The holder keeps at most 16 MB.
const MOST: usize = 12 * 1024 * 1024;

/// What an instance of a plugin leaves for the next one for its process.
#[derive(Clone, Serialize, Deserialize)]
pub struct Left {
    pub plugin: String,
    pub pid: u32,
    /// Numbers of processes are used again. Zero from a version that didn't keep this.
    pub started: u64,
    /// The card for a dialog on its screen, by its picture and its id.
    pub card: Option<(u64, String)>,
    /// How often somebody had typed when that dialog appeared, and whether a phone has answered it.
    /// Nothing from a version that didn't keep this.
    #[serde(default)]
    pub answers: Option<(u64, bool)>,
    /// The plugin's own number for what it saved.
    pub format: u32,
    /// Where its program keeps its files, as a hook said.
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    #[serde(skip)]
    pub blob: Vec<u8>,
}

/// The card for what a command asks. The next main process puts up the same one: phones have rung for
/// it, and show since when it waits.
#[derive(Clone, Serialize, Deserialize)]
pub struct Carded {
    pub id: String,
    /// Who asks, as [`crate::hub::waits::Front::leader`].
    pub of: hold::Program,
    /// Its picture, and the stamp that is part of that.
    pub seen: u64,
    pub stamp: u64,
    /// How often somebody had typed in the terminal when it appeared, and whether a phone has
    /// answered it.
    pub typed: u64,
    pub answered: bool,
}

/// Has the holder keep which messages are on their way. True once it does.
pub async fn keep_sent(cx: &Cx) -> bool {
    // The last list that is written is the newest.
    let _turn = cx.keeps.lock().await;
    // Nobody knows them while the session is looked for again, and what is kept still holds.
    let Some(sent) = cx.hub.live(&cx.session, |live| live.talk.sent()) else { return false };
    let Ok(json) = serde_json::to_vec(&sent) else { return false };
    cx.hold.stash(SENT, json).await.is_ok_and(|kept| kept)
}

/// Keeps the state of the session. False if the holder has no room for it.
pub async fn keep(hold: &Client, blob: Vec<u8>) -> bool {
    hold.stash(NAME, blob).await.is_ok_and(|kept| kept)
}

/// The state of the session that the last main process left.
pub async fn kept(hold: &Client) -> Result<Option<Unpacked>, Closed> {
    Ok(hold.stashed(NAME).await?.and_then(|blob| unpack(&blob)))
}

/// The messages that were on their way when the last main process that keeps such a list ended. No
/// answer is not the same as none: what was sent could be sent again.
pub async fn sent(hold: &Client) -> Result<Vec<String>, Closed> {
    let kept = hold.stashed(SENT).await?;
    Ok(kept.and_then(|kept| serde_json::from_slice(&kept).ok()).unwrap_or_default())
}

/// What the session's task knows.
pub struct Parts {
    /// The output that the snapshot has in it ends here.
    pub offset: u64,
    pub size: TermSize,
    pub front: u64,
    /// The process id of the program in front, or zero when it is the shell.
    pub program: u32,
    /// When that process started.
    pub started: u64,
    pub marked: bool,
    /// The copies of the shell that belong to its prompt.
    pub copies: Vec<hold::Program>,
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
    /// What was on its way there. Nobody knows whether it arrived.
    pub starting: Option<String>,
    /// When somebody last typed at the desk.
    pub typed: u64,
    /// Where the shell's process was at its last prompt.
    pub prompt_in: Option<String>,
    /// The prompt is on a full screen that a command left on.
    pub left_full: bool,
    /// The process group that asked last whether the terminal is dark, and what it heard.
    pub told: Option<(u32, Option<bool>)>,
    pub carded: Option<Carded>,
    pub plugins: Vec<Left>,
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
    /// What waits for the person, by its id, and since when.
    pub asked: BTreeMap<String, u64>,
    /// The names that these had, each with the one that it has now.
    pub names: BTreeMap<String, String>,
}

/// What the next task goes on with.
pub struct Resumed {
    pub front: u64,
    pub program: u32,
    /// Zero from a version that didn't keep this.
    pub started: u64,
    pub marked: bool,
    /// Empty from a version that didn't keep these, and then they count as work.
    pub copies: Vec<hold::Program>,
    pub prompted_at: u64,
    pub command: Option<(String, u64)>,
    pub shell: Option<Vec<u8>>,
    pub over: Option<(String, Vec<u8>)>,
    pub startup: Option<String>,
    pub fed: bool,
    pub starting: Option<String>,
    /// Nothing from a version that didn't keep this.
    pub typed: Option<u64>,
    pub prompt_in: Option<String>,
    pub left_full: bool,
    pub told: Option<(u32, Option<bool>)>,
    pub carded: Option<Carded>,
    pub plugins: Vec<Left>,
}

#[derive(Serialize, Deserialize)]
struct Head {
    offset: u64,
    cols: u16,
    rows: u16,
    front: u64,
    program: u32,
    #[serde(default)]
    started: u64,
    marked: bool,
    #[serde(default)]
    copies: Vec<hold::Program>,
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
    starting: Option<String>,
    #[serde(default)]
    typed: Option<u64>,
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
    #[serde(default)]
    told: Option<(u32, Option<bool>)>,
    #[serde(default)]
    carded: Option<Carded>,
    #[serde(default)]
    asked: BTreeMap<String, u64>,
    #[serde(default)]
    names: BTreeMap<String, String>,
    talk: Talk,
    /// The lengths of what follows the head.
    snapshot: usize,
    shell: Option<usize>,
    over: Option<(String, usize)>,
    /// With the length of what each of them saved.
    #[serde(default)]
    plugins: Vec<(Left, usize)>,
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
        started: parts.started,
        marked: parts.marked,
        copies: parts.copies.clone(),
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
        starting: parts.starting.clone(),
        typed: Some(parts.typed),
        restored: kept.restored,
        phone_typed: kept.phone_typed,
        hidden: kept.hidden,
        prompt_in: parts.prompt_in.clone(),
        left_full: parts.left_full,
        told: parts.told,
        carded: parts.carded.clone(),
        asked: kept.asked,
        names: kept.names,
        talk: kept.talk,
        snapshot: parts.snapshot.len(),
        shell: parts.shell.as_ref().map(Vec::len),
        over: parts.over.as_ref().map(|(name, blob)| (name.clone(), blob.len())),
        plugins: parts.plugins.iter().map(|left| (left.clone(), left.blob.len())).collect(),
    };
    let mut rest = vec![
        parts.snapshot.as_slice(),
        parts.shell.as_deref().unwrap_or_default(),
        parts.over.as_ref().map(|(_, blob)| blob.as_slice()).unwrap_or_default(),
    ];
    rest.extend(parts.plugins.iter().map(|left| left.blob.as_slice()));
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
fn unpack(blob: &[u8]) -> Option<Unpacked> {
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
    let mut plugins = Vec::new();
    for (left, len) in head.plugins {
        plugins.push(Left { blob: take(len)?, ..left });
    }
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
            asked: head.asked,
            names: head.names,
        },
        resumed: Resumed {
            front: head.front,
            program: head.program,
            started: head.started,
            marked: head.marked,
            copies: head.copies,
            prompted_at: head.prompted_at,
            command: head.command,
            shell,
            over,
            startup: head.startup,
            fed: head.fed,
            starting: head.starting,
            typed: head.typed,
            prompt_in: head.prompt_in,
            left_full: head.left_full,
            told: head.told,
            carded: head.carded,
            plugins,
        },
    })
}
