// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a holder is started with. The window and the main process give the same record on every
//! system, because on Windows a holder can't inherit any of it.

use kr_wire::TermSize;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Start {
    pub session: String,
    /// Where the holder listens.
    #[serde(with = "os::one")]
    pub socket: PathBuf,
    #[serde(with = "os::one")]
    pub shell: PathBuf,
    /// Run it as a login shell.
    pub login: bool,
    /// What the shell is started with.
    #[serde(with = "os::list")]
    pub args: Vec<OsString>,
    /// Names of programs that are shells. `exec` can put another program where the shell was, and
    /// only a shell there still counts as one.
    pub shells: Vec<String>,
    /// Windows: what the title says in place of the shell's file, whose path the pseudoconsole puts
    /// there. The first time it is left out, so that the window keeps the title it had. Without
    /// this, the path stays.
    pub title: Option<String>,
    #[serde(with = "os::one")]
    pub folder: PathBuf,
    /// The whole environment of the shell. The holder only adds `KR_SESSION` and `KR_TTY`.
    #[serde(with = "os::pairs")]
    pub env: Vec<(OsString, OsString)>,
    pub size: TermSize,
    pub pixels: (u16, u16),
    /// Started for somebody at the desk, not from a phone. Such a session ends by itself when it
    /// is left behind.
    pub from_window: bool,
    /// `kr` opened a window for it.
    pub own_window: bool,
    /// The terminal settings of the window that starts it, as this system writes them.
    pub termios: Option<Vec<u8>>,
}

impl Start {
    pub fn new(
        session: &str,
        socket: PathBuf,
        shell: PathBuf,
        folder: PathBuf,
        env: Vec<(OsString, OsString)>,
    ) -> Start {
        let size = TermSize { cols: 80, rows: 24 };
        let session = session.to_owned();
        Start { session, socket, shell, folder, env, login: true, size, ..Start::default() }
    }

    pub fn var(&self, name: &str) -> Option<&OsStr> {
        self.env.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.as_os_str())
    }
}

/// What starting a holder came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    New,
    /// A holder with that id was there already.
    There,
}

/// What the one line of a new holder means.
pub(crate) fn answered(line: &str) -> io::Result<Started> {
    match line.trim_end() {
        "ok" => Ok(Started::New),
        "there" => Ok(Started::There),
        other => {
            let why = other.strip_prefix("error: ").unwrap_or("the session didn't start");
            Err(io::Error::other(why.to_owned()))
        }
    }
}

/// Names and paths that need not be UTF-8: text where it is, bytes where it isn't.
mod os {
    use serde::{Deserialize, Serialize};
    use std::ffi::{OsStr, OsString};

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Text {
        Plain(String),
        Bytes(Vec<u8>),
    }

    impl Text {
        fn of(value: &OsStr) -> Text {
            match value.to_str() {
                Some(text) => Text::Plain(text.to_owned()),
                None => Text::Bytes(value.as_encoded_bytes().to_vec()),
            }
        }

        fn into_os(self) -> OsString {
            match self {
                Text::Plain(text) => text.into(),
                #[cfg(unix)]
                Text::Bytes(bytes) => std::os::unix::ffi::OsStringExt::from_vec(bytes),
                #[cfg(not(unix))]
                Text::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned().into(),
            }
        }
    }

    pub mod one {
        use super::Text;
        use serde::{Deserialize, Deserializer, Serialize, Serializer};
        use std::ffi::{OsStr, OsString};

        pub fn serialize<S: Serializer>(
            value: &impl AsRef<OsStr>,
            to: S,
        ) -> Result<S::Ok, S::Error> {
            Text::of(value.as_ref()).serialize(to)
        }

        pub fn deserialize<'de, T: From<OsString>, D: Deserializer<'de>>(
            from: D,
        ) -> Result<T, D::Error> {
            Ok(Text::deserialize(from)?.into_os().into())
        }
    }

    pub mod list {
        use super::Text;
        use serde::{Deserialize, Deserializer, Serializer};
        use std::ffi::OsString;

        pub fn serialize<S: Serializer>(all: &[OsString], to: S) -> Result<S::Ok, S::Error> {
            to.collect_seq(all.iter().map(|one| Text::of(one)))
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<OsString>, D::Error> {
            Ok(Vec::<Text>::deserialize(from)?.into_iter().map(Text::into_os).collect())
        }
    }

    pub mod pairs {
        use super::Text;
        use serde::{Deserialize, Deserializer, Serializer};
        use std::ffi::OsString;

        pub fn serialize<S: Serializer>(
            pairs: &[(OsString, OsString)],
            to: S,
        ) -> Result<S::Ok, S::Error> {
            to.collect_seq(pairs.iter().map(|(a, b)| (Text::of(a), Text::of(b))))
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            from: D,
        ) -> Result<Vec<(OsString, OsString)>, D::Error> {
            let pairs = Vec::<(Text, Text)>::deserialize(from)?;
            Ok(pairs.into_iter().map(|(a, b)| (a.into_os(), b.into_os())).collect())
        }
    }
}
