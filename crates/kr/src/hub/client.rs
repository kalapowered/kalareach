// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! How a command, a window and an agent's hook talk to the main process. Blocking and without a
//! runtime, because each of them says one thing and waits.

use super::proto::{FromMain, ToMain};
use kr_wire::{Call, Got, TermSize};
use std::io::{self, BufReader, Read, Write};
use std::time::Duration;

/// How long the main process has to say hello. A hook may not hold up its agent longer.
const GREETING: Duration = Duration::from_millis(300);

#[cfg(windows)]
use kr_hold::windows::pipe::Stream;
#[cfg(unix)]
use std::os::unix::net::UnixStream as Stream;

/// A connection to the main process.
pub struct Main {
    stream: BufReader<Stream>,
}

#[cfg(unix)]
fn open() -> io::Result<Stream> {
    let stream = Stream::connect(crate::paths::main_socket())?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    Ok(stream)
}

#[cfg(windows)]
fn open() -> io::Result<Stream> {
    Stream::connect(&crate::paths::main_socket())
}

impl Main {
    /// Fails if the main process isn't there or doesn't greet at once.
    pub fn connect() -> io::Result<Main> {
        Main::greeted(GREETING)
    }

    /// The same, with its own time for the hello.
    pub fn greeted(within: Duration) -> io::Result<Main> {
        let mut main = Main { stream: BufReader::new(open()?) };
        main.wait_for(Some(within))?;
        match main.recv()? {
            FromMain::Hello { .. } => {
                main.wait_for(Some(Duration::from_secs(20)))?;
                Ok(main)
            }
            _ => Err(io::Error::other("something else answers on the socket")),
        }
    }

    /// How long `recv` waits from now on. Nothing means for as long as it takes.
    pub fn wait_for(&mut self, time: Option<Duration>) -> io::Result<()> {
        self.stream.get_mut().set_read_timeout(time)
    }

    pub fn send(&mut self, to: &ToMain) -> io::Result<()> {
        self.stream.get_mut().write_all(&kr_wire::frame(to)).map_err(went_away)
    }

    pub fn recv(&mut self) -> io::Result<FromMain> {
        let mut len = [0; 4];
        self.stream.read_exact(&mut len).map_err(went_away)?;
        let len = u32::from_be_bytes(len) as usize;
        if len > kr_wire::MAX_FRAME {
            return Err(io::Error::other("a frame that is too big"));
        }
        let json = self.bytes(len)?;
        kr_wire::unframe(&json).map_err(io::Error::other)
    }

    pub fn bytes(&mut self, len: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; len];
        self.stream.read_exact(&mut bytes).map_err(went_away)?;
        Ok(bytes)
    }
}

impl Main {
    /// Starts the main process if it isn't running, and connects.
    pub fn start() -> anyhow::Result<Main> {
        if crate::system::switched_off() && !crate::system::answers() {
            anyhow::bail!(crate::system::OFF);
        }
        crate::system::ensure_main()?;
        Main::running().map_err(|_| silent())
    }

    /// Connects to a main process that runs. It listens a moment before it greets.
    fn running() -> io::Result<Main> {
        let mut tried = Main::connect();
        for _ in 0..10 {
            if tried.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            tried = Main::connect();
        }
        tried
    }

    pub fn ask(&mut self, to: &ToMain) -> io::Result<FromMain> {
        self.send(to)?;
        self.recv()
    }

    pub fn call(&mut self, call: Call) -> io::Result<Got> {
        match self.ask(&ToMain::Call { call, key: None })? {
            FromMain::Got { got } => Ok(got),
            _ => Err(io::Error::other("an answer that makes no sense")),
        }
    }
}

/// In words, where the main process went away in the middle: it may be restarted or updated at any
/// moment, and "failed to fill whole buffer" says nothing to a person.
fn went_away(error: io::Error) -> io::Error {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, UnexpectedEof};
    match error.kind() {
        kind @ (BrokenPipe | ConnectionReset | UnexpectedEof) => {
            io::Error::new(kind, "KalaReach restarted in the middle of this. Type it again.")
        }
        _ => error,
    }
}

/// What a person reads when the main process is there and says nothing.
pub fn silent() -> anyhow::Error {
    let log = crate::paths::log();
    anyhow::anyhow!("KalaReach is stuck. Try again in a minute. Log: {}", log.display())
}

/// What they read when it says something that only a newer `kr` knows.
pub fn too_old() -> anyhow::Error {
    anyhow::anyhow!("This version of kr is too old for that. Type kr update.")
}

/// Asks the main process to start the session that this window was opened for. True if it did.
pub fn start_for_window(start: kr_hold::Start) -> bool {
    let to = ToMain::Window { start: Box::new(start) };
    // The main process opened this window, so it runs.
    let said = Main::running().and_then(|mut main| main.ask(&to));
    matches!(said, Ok(FromMain::Done))
}

/// Tells the main process about a holder that was just started. If it isn't running it finds the
/// holder when it starts.
pub fn announce(session: &str) {
    if let Ok(mut main) = Main::connect() {
        let _ = main.ask(&ToMain::Announce { session: session.to_owned() });
    }
}

/// The sessions from before a restart that a window just opened in `folder` is to say are waiting.
/// None if the main process doesn't answer in this time.
pub fn waiting(folder: &str, within: Duration) -> Vec<u32> {
    let ask = || {
        let mut main = Main::connect()?;
        main.wait_for(Some(within))?;
        main.ask(&ToMain::Waiting { folder: folder.to_owned() })
    };
    match ask() {
        Ok(FromMain::Waiting { numbers }) => numbers,
        _ => Vec::new(),
    }
}

/// The sessions, other than `own`, that run something or wait for an answer. None if the main
/// process doesn't answer in this time.
pub fn running(own: &str, within: Duration) -> Vec<u32> {
    let ask = || {
        let mut main = Main::connect()?;
        main.wait_for(Some(within))?;
        main.ask(&ToMain::Running { own: own.to_owned() })
    };
    match ask() {
        Ok(FromMain::Running { numbers }) => numbers,
        _ => Vec::new(),
    }
}

/// What draws a session in an empty terminal, and the offset where the output goes on. Nothing if
/// the main process doesn't answer in this time.
pub fn snapshot(session: &str, within: Duration) -> Option<(u64, TermSize, Vec<u8>)> {
    let mut main = Main::connect().ok()?;
    main.wait_for(Some(within)).ok()?;
    match main.ask(&ToMain::Snapshot { session: session.to_owned() }).ok()? {
        FromMain::Snapshot { offset, size, len } => Some((offset, size, main.bytes(len).ok()?)),
        _ => None,
    }
}
