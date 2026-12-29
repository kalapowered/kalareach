// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! How a command, a window and an agent's hook talk to the main process. Blocking and without a
//! runtime, because each of them says one thing and waits.

use super::proto::{FromMain, ToMain};
use kr_wire::{Call, Got, TermSize};
use std::io;
use std::time::Duration;

/// How long the main process has to say hello. A hook may not hold up its agent longer.
const GREETING: Duration = Duration::from_millis(300);

/// A connection to the main process.
pub struct Main {
    #[cfg(unix)]
    stream: std::io::BufReader<std::os::unix::net::UnixStream>,
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::io::{BufReader, Read, Write};
    use std::os::unix::net::UnixStream;

    impl Main {
        /// Fails if the main process isn't there or doesn't greet at once.
        pub fn connect() -> io::Result<Main> {
            let stream = UnixStream::connect(crate::paths::main_socket())?;
            stream.set_read_timeout(Some(GREETING))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            let mut main = Main { stream: BufReader::new(stream) };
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
            self.stream.get_ref().set_read_timeout(time)
        }

        pub fn send(&mut self, to: &ToMain) -> io::Result<()> {
            self.stream.get_mut().write_all(&kr_wire::frame(to))
        }

        pub fn recv(&mut self) -> io::Result<FromMain> {
            let mut len = [0; 4];
            self.stream.read_exact(&mut len)?;
            let len = u32::from_be_bytes(len) as usize;
            if len > kr_wire::MAX_FRAME {
                return Err(io::Error::other("a frame that is too big"));
            }
            let json = self.bytes(len)?;
            kr_wire::unframe(&json).map_err(io::Error::other)
        }

        pub fn bytes(&mut self, len: usize) -> io::Result<Vec<u8>> {
            let mut bytes = vec![0; len];
            self.stream.read_exact(&mut bytes)?;
            Ok(bytes)
        }
    }
}

#[cfg(not(unix))]
impl Main {
    pub fn connect() -> io::Result<Main> {
        Err(io::Error::other("not built yet"))
    }

    pub fn wait_for(&mut self, _time: Option<Duration>) -> io::Result<()> {
        Err(io::Error::other("not built yet"))
    }

    pub fn send(&mut self, _to: &ToMain) -> io::Result<()> {
        Err(io::Error::other("not built yet"))
    }

    pub fn recv(&mut self) -> io::Result<FromMain> {
        Err(io::Error::other("not built yet"))
    }

    pub fn bytes(&mut self, _len: usize) -> io::Result<Vec<u8>> {
        Err(io::Error::other("not built yet"))
    }
}

impl Main {
    /// Starts the main process if it isn't running, and connects.
    pub fn start() -> anyhow::Result<Main> {
        crate::system::ensure_main()?;
        // It listens a moment before it greets.
        let mut tried = Main::connect();
        for _ in 0..10 {
            if tried.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            tried = Main::connect();
        }
        Ok(tried?)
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

/// Tells the main process about a holder that was just started. If it isn't running it finds the
/// holder when it starts.
pub fn announce(session: &str) {
    if let Ok(mut main) = Main::connect() {
        let _ = main.ask(&ToMain::Announce { session: session.to_owned() });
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
