// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A plugin's code: a module, or a plugin that is linked in and speaks the same messages.

use crate::api::{
    self, Start, Want,
    call::{Answer, Call},
};
use crate::contained::contained;
use crate::life::{TWICE, asked};
use crate::{Level, Limits, Wrong, wasm};
use std::collections::HashSet;
use std::time::Instant;

/// A plugin that is linked into `kr`, for a build that has no modules. Nothing limits its work or
/// its memory, so what people run is always a module.
pub trait Native {
    /// The first message. Gives the requests that come of it, in order.
    fn start(&mut self, message: &[u8]) -> Vec<Vec<u8>>;
    /// Every later one.
    fn handle(&mut self, message: &[u8]) -> Vec<Vec<u8>>;
    /// What it wrote for the log since the last time.
    fn logged(&mut self) -> Vec<(Level, String)>;
}

type Make = Box<dyn Fn() -> Box<dyn Native> + Send + Sync>;
type Answers = Box<dyn Fn(&[u8]) -> Vec<u8> + Send + Sync>;

/// A checked plugin, from which instances are made.
pub struct Code(Kind);

enum Kind {
    Module(wasm::Module),
    Native { make: Make, call: Answers },
}

impl Code {
    /// Says in words what is wrong with one that can't run. All of it is looked at, which takes
    /// some hundredths of a second for a large one.
    pub fn new(module: &[u8]) -> Result<Code, String> {
        Ok(Code(Kind::Module(wasm::Module::new(module, false)?)))
    }

    /// For a program that asks one question and ends, when the plugin was checked before: only
    /// what the question needs is looked at, and that is much faster.
    pub fn quick(module: &[u8]) -> Result<Code, String> {
        Ok(Code(Kind::Module(wasm::Module::new(module, true)?)))
    }

    /// One that is linked in. `make` is called on the thread on which the instance then lives,
    /// after the last one there is gone. `call` answers a question.
    pub fn native(
        make: impl Fn() -> Box<dyn Native> + Send + Sync + 'static,
        call: impl Fn(&[u8]) -> Vec<u8> + Send + Sync + 'static,
    ) -> Code {
        Code(Kind::Native { make: Box::new(make), call: Box::new(call) })
    }

    /// Asks it something that needs nothing but the question. A fresh copy answers, so nothing of
    /// one question can change the next.
    pub fn ask(&self, call: &Call, tail: &[u8]) -> Result<Answer, Wrong> {
        let broke = |words: String| Wrong::Broke(words);
        let message = api::pack(call, tail).map_err(|why| broke(why.to_string()))?;
        let answer = match &self.0 {
            Kind::Module(module) => module.ask(&message)?,
            Kind::Native { call, .. } => contained(|| call(&message))?,
        };
        let answer = api::unpack(&answer).ok_or_else(|| broke("its answer is none".into()))?;
        Ok(answer.0)
    }

    /// Gives an instance its first message and ends it. Nobody does what it asks for. It shows that the
    /// plugin runs on this computer, and gives what it wants first.
    pub fn starts(&self, start: &Start, limits: &Limits) -> Result<Vec<Want>, Wrong> {
        let message = api::pack(start, &[]).map_err(|why| Wrong::Broke(why.to_string()))?;
        let left = Machine::new(self, limits)?.start(&message, &|| false)?;
        let mut open = HashSet::new();
        let wants = left.sent.iter().map(|sent| {
            let (number, want, _) = asked(sent)?;
            match &want {
                Want::Cancel { id } => drop(open.remove(id)),
                _ if open.insert(number) => {}
                _ => return Err(Wrong::Broke(TWICE.into())),
            }
            Ok(want)
        });
        wants.collect()
    }

    /// It has no instances, and only answers questions.
    pub fn only_answers(&self) -> bool {
        matches!(&self.0, Kind::Module(module) if module.only_answers())
    }

    /// The names and texts of the files that a module brings.
    pub fn files(&self) -> &[(String, String)] {
        match &self.0 {
            Kind::Module(module) => module.files(),
            Kind::Native { .. } => &[],
        }
    }

    /// What is in a custom section of a module.
    pub fn section(&self, name: &str) -> Option<&[u8]> {
        match &self.0 {
            Kind::Module(module) => module.section(name),
            Kind::Native { .. } => None,
        }
    }
}

/// Asked while it works: whether it is to stop.
pub type Stops<'a> = &'a dyn Fn() -> bool;

/// What a call left behind.
pub struct Left {
    /// The messages that it sent, in order.
    pub sent: Vec<Vec<u8>>,
    /// How many instructions it took.
    pub work: u64,
}

/// One instance.
pub enum Machine {
    Module(Box<wasm::Machine>),
    Native(Linked),
}

/// It can panic also while it is dropped.
pub struct Linked(Option<Box<dyn Native>>);

impl Drop for Linked {
    fn drop(&mut self) {
        let _ = contained(|| drop(self.0.take()));
    }
}

impl Linked {
    fn timed(&mut self, work: impl FnOnce(&mut dyn Native) -> Vec<Vec<u8>>) -> Result<Left, Wrong> {
        let began = Instant::now();
        let native = self.0.as_mut();
        let sent = contained(|| native.map(|native| work(&mut **native)))?.unwrap_or_default();
        // A nanosecond is about an instruction.
        Ok(Left { sent, work: began.elapsed().as_nanos() as u64 })
    }
}

impl Machine {
    pub fn new(code: &Code, limits: &Limits) -> Result<Machine, Wrong> {
        match &code.0 {
            Kind::Module(module) => {
                let made = contained(|| wasm::Machine::new(module, limits))??;
                Ok(Machine::Module(Box::new(made)))
            }
            Kind::Native { make, .. } => Ok(Machine::Native(Linked(Some(contained(make)?)))),
        }
    }

    /// Its first message.
    pub fn start(&mut self, message: &[u8], stops: Stops) -> Result<Left, Wrong> {
        match self {
            Machine::Module(module) => module.start(message, stops),
            Machine::Native(native) => native.timed(|native| native.start(message)),
        }
    }

    pub fn handle(&mut self, message: &[u8], stops: Stops) -> Result<Left, Wrong> {
        match self {
            Machine::Module(module) => module.handle(message, stops),
            Machine::Native(native) => native.timed(|native| native.handle(message)),
        }
    }

    /// How many bytes of memory it has. They never get fewer.
    pub fn memory(&self) -> usize {
        match self {
            Machine::Module(module) => module.memory(),
            Machine::Native(_) => 0,
        }
    }

    /// What it wrote for the log since the last time, also if it has failed.
    pub fn lines(&mut self) -> Vec<(Level, String)> {
        match self {
            Machine::Module(module) => module.lines(),
            Machine::Native(native) => {
                let native = native.0.as_mut();
                contained(|| native.map(|native| native.logged()))
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            }
        }
    }
}
