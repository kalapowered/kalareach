// SPDX-License-Identifier: Apache-2.0

use crate::Removal;
use crate::push::PushPass;
use crate::{
    Answer, Ask, AskOver, FileRef, InstalledApp, Item, Machine, MachineSettings, Phone, ScreenText,
    Session, Spot, TermSize,
};
use serde::{Deserialize, Serialize};

/// The first frame on every stream that the app opens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "open", rename_all = "snake_case")]
pub enum Open {
    Control {
        hello: Hello,
    },
    Terminal {
        session: String,
        /// The next byte this screen needs. Nothing for a fresh start.
        #[serde(default)]
        from: Option<u64>,
        /// The size that would fit this screen.
        size: TermSize,
        /// Stays the same when this screen reconnects, so its input isn't typed twice.
        screen: String,
    },
    Upload {
        session: String,
        name: String,
        size: u64,
        /// The same on every try, so that a file whose reply got lost isn't saved twice.
        #[serde(default)]
        id: String,
    },
    Download {
        path: String,
    },
    Forward {
        port: u16,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub wire: u32,
    /// Version of the app, for example "0.1.0 (122700)".
    pub app: String,
    /// The phone's name, for example "Riley's iPhone".
    pub name: String,
    /// For example "iOS 27.2".
    pub system: String,
}

/// The machine's first frame on a terminal, download or forward stream, and its last on an upload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "opened", rename_all = "snake_case")]
pub enum Opened {
    /// [`term`](crate::term) frames follow.
    Terminal {
        size: TermSize,
    },
    /// The file's bytes follow.
    Sending {
        file: FileRef,
    },
    /// The file is on the machine at this path.
    Uploaded {
        file: FileRef,
    },
    /// The TCP connection's bytes follow.
    Forwarding,
    No {
        failure: Failure,
    },
    #[serde(other)]
    Unknown,
}

/// Words that go to one program and are kept nowhere. They don't even print in a log.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret")
    }
}

/// From the app on the control stream. The machine answers each with one [`Event::Reply`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    /// The same for a retry. The machine does a key once and gives a retry the first reply.
    #[serde(default)]
    pub key: Option<String>,
    /// For how many milliseconds more the machine may begin this, counted from when it reads it.
    /// After that the person is told that it didn't happen, so the machine does nothing and says so.
    /// A retry of what it has already begun gets its reply all the same. Nothing: whenever.
    #[serde(default)]
    pub within: Option<u32>,
    pub call: Call,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Call {
    /// Send this session's conversation, from a revision that I have, and keep it coming.
    Follow {
        session: String,
        /// The conversation my revision belongs to.
        #[serde(default)]
        epoch: String,
        #[serde(default)]
        after: u64,
    },
    Unfollow {
        session: String,
    },
    /// Items before one that I have.
    Older {
        session: String,
        before: u64,
        limit: u32,
    },
    /// The whole output of a run.
    Output {
        session: String,
        item: String,
    },
    Start {
        /// Nothing for a plain shell.
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        folder: Option<String>,
        /// Open a window on the machine's screen.
        #[serde(default)]
        window: bool,
    },
    Close {
        session: String,
    },
    /// Type this into the program in front and submit it.
    ///
    /// `front` is [`Session::front`](crate::Session) as the phone saw it. If another program is in
    /// front by now, the machine refuses with [`Why::NotNow`], so that a sentence for an agent never
    /// runs as a command in the shell behind it. The same goes for the next four.
    Say {
        session: String,
        front: u64,
        text: String,
        /// Paths that uploads gave back.
        #[serde(default)]
        files: Vec<String>,
        #[serde(default)]
        when: When,
    },
    /// A button of the palette.
    Run {
        session: String,
        front: u64,
        command: String,
        #[serde(default)]
        value: Option<String>,
    },
    /// Keys for a full-screen program: "up", "ctrl+o", "alt+right", "enter", or a character.
    Press {
        session: String,
        front: u64,
        keys: Vec<String>,
    },
    MoveCursor {
        session: String,
        front: u64,
        to: Spot,
    },
    Scroll {
        session: String,
        front: u64,
        rows: i32,
    },
    Answer {
        ask: String,
        answer: Answer,
    },
    /// I have looked at it, so "finished" becomes "idle".
    Seen {
        session: String,
    },
    /// Folders to start in: recent ones, or those that begin with what I typed.
    Folders {
        #[serde(default)]
        like: String,
    },
    Phones,
    RemovePhone {
        phone: String,
    },
    /// Forget me. `pairing` is my id in the list of phones, so that a removal that comes late can't
    /// undo a pairing that came after it.
    Leave {
        pairing: String,
    },
    SetPush {
        #[serde(default)]
        pass: Option<PushPass>,
        /// Also tell me when an agent has finished. An older app doesn't say, and gets it.
        #[serde(default = "yes")]
        finished: bool,
    },
    SetSettings {
        settings: MachineSettings,
    },
    Rename {
        name: String,
    },
    /// I have seen that this program is new.
    AppSeen {
        app: String,
    },
    /// Take off your list what this signed removal names.
    Forget {
        removal: Box<Removal>,
    },
    Ping,
    /// How the phone draws its terminal, so that a program that asks for the colours is told what
    /// the person looks at.
    Appearance {
        dark: bool,
    },
    /// Type this at the password question that [`Session::password`](crate::Session) names, into
    /// the program that asked and no other. If that question is gone, nothing is typed and the
    /// machine refuses with [`Why::NotNow`].
    Password {
        session: String,
        prompt: u64,
        text: Secret,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum When {
    /// Now if it is idle, otherwise after what it does now.
    #[default]
    Queue,
    /// Interrupt what it does now.
    Now,
}

/// From the machine on the control stream. `Welcome` is the first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Welcome {
        wire: u32,
        /// My id in the machine's list of phones.
        pairing: String,
        machine: Machine,
        sessions: Vec<Session>,
        asks: Vec<Ask>,
        apps: Vec<InstalledApp>,
        /// The signed removals that the machine has acted on.
        #[serde(default)]
        removals: Vec<Removal>,
    },
    Reply {
        id: u64,
        got: Got,
    },
    Machine {
        machine: Machine,
    },
    Apps {
        apps: Vec<InstalledApp>,
    },
    /// A new or changed session.
    Session {
        session: Session,
    },
    Ended {
        session: String,
    },
    Ask {
        ask: Ask,
    },
    AskOver {
        ask: String,
        over: AskOver,
    },
    Items {
        session: String,
        epoch: String,
        /// Forget what you have, this starts again.
        #[serde(default)]
        fresh: bool,
        /// There are older ones.
        #[serde(default)]
        older: bool,
        items: Vec<Item>,
    },
    /// What an agent has written since, to go behind the text of an item that is `writing`. The
    /// whole text again with every few words would be megabytes a minute.
    More {
        session: String,
        epoch: String,
        item: String,
        rev: u64,
        /// The length in bytes of the text that this goes behind.
        after: u64,
        text: String,
    },
    Screen {
        session: String,
        screen: ScreenText,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "got", rename_all = "snake_case")]
pub enum Got {
    Done,
    Started {
        session: String,
    },
    Items {
        items: Vec<Item>,
        older: bool,
    },
    Text {
        text: String,
    },
    Folders {
        folders: Vec<String>,
    },
    Phones {
        phones: Vec<Phone>,
    },
    No {
        failure: Failure,
    },
    #[serde(other)]
    Unknown,
}

/// Why something didn't happen. `text` is for people.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Failure {
    pub why: Why,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Why {
    /// The session, file or ask isn't there any more.
    Gone,
    /// Somebody answered before you.
    AlreadyAnswered,
    /// Nothing listens on that port.
    NothingThere,
    TooBig,
    /// The program in front can't do that now.
    NotNow,
    /// This `kr` is too old for that.
    Unsupported,
    /// The machine keeps the message until the person says what to do with what is open.
    Held,
    /// The phone that was to be removed was paired here again, so it stays.
    AddedAgain,
    /// It may have been done or not: the machine was stopped before it could say so.
    Unsure,
    #[serde(other)]
    Other,
}

/// Why the machine closed the connection, as the QUIC application error code.
pub mod closed {
    /// This phone isn't paired, or was removed.
    pub const NOT_PAIRED: u32 = 1;
    /// The app is too old for this `kr`.
    pub const APP_TOO_OLD: u32 = 2;
    /// The machine updates or stops. Try again in a second.
    pub const RESTARTING: u32 = 3;
}
