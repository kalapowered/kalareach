// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The plugins with code that this `kr` was built with. A release has their modules. In any other
//! build they are linked in, and the engine speaks with them in the same way.

use flate2::read::ZlibDecoder;
use kr_engine::{Code, Level, Native};
use kr_plugins::{CODED, MANIFESTS, WAITING};
use std::io::Read;

pub struct Embedded {
    /// The name of its file: "claude".
    pub id: &'static str,
    pub manifest: &'static str,
    pub code: Result<Code, String>,
}

pub fn all() -> impl Iterator<Item = Embedded> {
    let runs = |(id, _): &&(&str, &str)| CODED.contains(id) && !WAITING.contains(id);
    MANIFESTS.iter().filter(runs).map(|&(id, manifest)| Embedded { id, manifest, code: code(id) })
}

fn code(id: &'static str) -> Result<Code, String> {
    if let Some(plugin) = kr_plugins::native(id) {
        let make = move || -> Box<dyn Native> { Box::new(Linked(kr_plugins::Native::new(plugin))) };
        return Ok(Code::native(make, move |message| plugin.call(message)));
    }
    let packed = kr_plugins::modules().iter().find(|(of, _)| *of == id).ok_or("it isn't there")?;
    let mut module = Vec::new();
    ZlibDecoder::new(packed.1).read_to_end(&mut module).map_err(|error| error.to_string())?;
    // It was checked when it was built, and a start has no time for that.
    Code::quick(&module)
}

struct Linked(kr_plugins::Native);

impl Native for Linked {
    fn start(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        self.0.start(message)
    }

    fn handle(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        self.0.handle(message)
    }

    fn logged(&mut self) -> Vec<(Level, String)> {
        let level = |level| match level {
            kr_plugins::Level::Error => Level::Error,
            kr_plugins::Level::Warn => Level::Warn,
            kr_plugins::Level::Info => Level::Info,
        };
        self.0.logged().into_iter().map(|(of, line)| (level(of), line)).collect()
    }
}
