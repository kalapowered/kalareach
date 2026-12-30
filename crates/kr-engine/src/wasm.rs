// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The WebAssembly engine, wasmi: an interpreter, so a plugin runs the same on every system, and
//! none of them has to let us write machine code at run time. No other file knows which it is.

use crate::api::{
    self,
    call::{Answer, Call},
};
use crate::{Level, Limits, Wrong, pack};
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use wasmi::errors::LimiterError;
use wasmi::{
    Caller, CompilationMode, Config, Engine, Error, ExternType, Linker, Memory, Module,
    ResourceLimiter, Store, TypedFunc, TypedResumableCall, ValType,
};

/// A plugin that is larger is not one.
const LARGEST: usize = 32 * 1024 * 1024;
/// How much work is done before we look whether to go on. Some hundredths of a second.
const SLICE: u64 = 20_000_000;
/// The most random bytes that are asked for at once.
const RANDOM: u32 = 64 * 1024;
/// A line of the log is cut here.
const LINE: usize = 2048;
/// How much work a pure question may be, and more for each byte of it.
const QUESTION: u64 = 200_000_000;
/// What a call of ours costs a plugin, in instructions, and each 16 bytes that it copies.
const OUR_CALL: u64 = 200;

/// A checked plugin, from which instances are made.
pub struct Code {
    engine: Engine,
    module: Module,
    files: Vec<(String, String)>,
}

impl Code {
    /// Says in words what is wrong with one that can't run. All of it is looked at, which takes
    /// some hundredths of a second for a large one.
    pub fn new(bytes: &[u8]) -> Result<Code, String> {
        Code::load(bytes, CompilationMode::Eager)
    }

    /// For a program that asks one question and ends, when the plugin was checked before: only
    /// what the question needs is looked at, and that is much faster.
    pub fn quick(bytes: &[u8]) -> Result<Code, String> {
        Code::load(bytes, CompilationMode::Lazy)
    }

    fn load(bytes: &[u8], mode: CompilationMode) -> Result<Code, String> {
        if bytes.len() > LARGEST {
            return Err(format!("it is larger than {} MB", LARGEST >> 20));
        }
        let mut config = Config::default();
        config.consume_fuel(true).allow_start_fn(false).compilation_mode(mode);
        // What reads JSON goes some functions deeper for each level of it.
        config.set_max_recursion_depth(10_000).set_max_stack_height(8 << 20);
        let engine = Engine::new(&config);
        let module = contained(|| Module::new(&engine, bytes)).map_err(|why| why.to_string())?;
        let module = module.map_err(|why| why.to_string())?;
        check(&module)?;
        let section = |name| module.custom_sections().find(|section| section.name() == name);
        let files = section(pack::SECTION).map_or(Some(Vec::new()), |one| pack::files(one.data()));
        let files = files.ok_or("the list of its files is damaged")?;
        Ok(Code { engine, module, files })
    }

    /// Asks it something that needs nothing but the question. A fresh copy answers, so nothing of
    /// one question can change the next.
    pub fn ask(&self, call: &Call, tail: &[u8]) -> Result<Answer, Wrong> {
        let broke = |words: &str| Wrong::Broke(words.to_owned());
        let limits = Limits { work: QUESTION, ..Limits::default() };
        let message = api::pack(call, tail).map_err(|why| Wrong::Broke(why.to_string()))?;
        let answer = contained(|| Machine::new(self, &limits)?.ask(&message))??;
        let answer = api::unpack(&answer).ok_or_else(|| broke("its answer is none"))?;
        Ok(answer.0)
    }

    /// It has no instances, and only answers questions.
    pub fn only_answers(&self) -> bool {
        only_answers(&self.module)
    }

    /// The names and texts of the files that it brings.
    pub fn files(&self) -> &[(String, String)] {
        &self.files
    }

    /// What is in a custom section with this name.
    pub fn section(&self, name: &str) -> Option<&[u8]> {
        self.module.custom_sections().find(|section| section.name() == name).map(|one| one.data())
    }
}

/// A plugin of a shell has no instances, so its module can leave out what those need.
fn only_answers(module: &Module) -> bool {
    module.get_export("kr_start").is_none() && module.get_export("kr_handle").is_none()
}

/// That it has what we call, and asks for nothing that we don't have.
fn check(module: &Module) -> Result<(), String> {
    use ValType::{I32, I64};
    let wanted: [(&str, &[ValType], &[ValType]); 4] = [
        ("kr_alloc", &[I32], &[I32]),
        ("kr_start", &[I32, I32], &[]),
        ("kr_handle", &[I32, I32], &[]),
        ("kr_call", &[I32, I32], &[I64]),
    ];
    for (name, takes, gives) in wanted {
        if ["kr_start", "kr_handle"].contains(&name) && only_answers(module) {
            continue;
        }
        match module.get_export(name) {
            Some(ExternType::Func(is)) if is.params() == takes && is.results() == gives => {}
            Some(_) => return Err(format!("its {name} isn't the function that kr calls")),
            None => return Err(format!("it has no {name}")),
        }
    }
    if !matches!(module.get_export("memory"), Some(ExternType::Memory(_))) {
        return Err("it doesn't show its memory".into());
    }
    let ours: [(&str, &[ValType], &[ValType]); 5] = [
        ("send", &[I32, I32], &[]),
        ("now", &[], &[I64]),
        ("monotonic", &[], &[I64]),
        ("random", &[I32, I32], &[]),
        ("log", &[I32, I32, I32], &[]),
    ];
    for asked in module.imports() {
        let name = format!("{}.{}", asked.module(), asked.name());
        let same = |one: &&(&str, &[ValType], &[ValType])| {
            let is = asked.ty().func();
            asked.module() == "kr"
                && asked.name() == one.0
                && is.is_some_and(|is| is.params() == one.1 && is.results() == one.2)
        };
        if ours.iter().find(same).is_none() {
            return Err(format!("it wants {name}, which kr doesn't have"));
        }
    }
    Ok(())
}

/// What an instance sees and leaves behind while it runs.
struct Inside {
    memory: Option<Memory>,
    began: Instant,
    /// Only a pure question is asked, so it may send nothing.
    pure: bool,
    sent: Vec<Vec<u8>>,
    /// The bytes in `sent`.
    waiting: usize,
    lines: Vec<(Level, String)>,
    limits: Limits,
    /// It wanted more memory than it may have.
    full: bool,
    /// Why one of our functions ended it.
    wrong: Option<Wrong>,
}

impl ResourceLimiter for Inside {
    fn memory_growing(
        &mut self,
        _: usize,
        to: usize,
        _: Option<usize>,
    ) -> Result<bool, LimiterError> {
        self.full |= to > self.limits.memory;
        Ok(to <= self.limits.memory)
    }

    fn table_growing(
        &mut self,
        _: usize,
        to: usize,
        _: Option<usize>,
    ) -> Result<bool, LimiterError> {
        Ok(to <= 100_000)
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        4
    }

    fn memories(&self) -> usize {
        1
    }
}

/// A plugin that runs. Once a call has failed, it is of no more use.
pub struct Machine {
    store: Store<Inside>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    /// These two are for instances, and a plugin that only answers questions has none.
    start: Option<TypedFunc<(u32, u32), ()>>,
    handle: Option<TypedFunc<(u32, u32), ()>>,
    call: TypedFunc<(u32, u32), u64>,
}

/// What a call left behind.
pub struct Left {
    /// The messages that it sent, in order.
    pub sent: Vec<Vec<u8>>,
    /// How many instructions it took.
    pub work: u64,
}

impl Machine {
    pub fn new(code: &Code, limits: &Limits) -> Result<Machine, Wrong> {
        let inside = Inside {
            memory: None,
            began: Instant::now(),
            pure: false,
            sent: Vec::new(),
            waiting: 0,
            lines: Vec::new(),
            limits: limits.clone(),
            full: false,
            wrong: None,
        };
        let mut store = Store::new(&code.engine, inside);
        store.limiter(|inside| inside);
        let broken = |why: Error| Wrong::Broke(why.to_string());
        store.set_fuel(limits.work).map_err(broken)?;
        let linker = functions(&code.engine).map_err(broken)?;
        let made = linker.instantiate_and_start(&mut store, &code.module);
        let instance = made.map_err(|why| match store.data().full {
            true => Wrong::Memory,
            false => broken(why),
        })?;
        let memory = instance.get_memory(&store, "memory").ok_or(Wrong::Broke(String::new()))?;
        store.data_mut().memory = Some(memory);
        let named = |name| instance.get_typed_func(&store, name);
        Ok(Machine {
            memory,
            alloc: instance.get_typed_func(&store, "kr_alloc").map_err(broken)?,
            start: named("kr_start").ok(),
            handle: named("kr_handle").ok(),
            call: instance.get_typed_func(&store, "kr_call").map_err(broken)?,
            store,
        })
    }

    /// Its first message.
    pub fn start(&mut self, message: &[u8], stop: &AtomicBool) -> Result<Left, Wrong> {
        let start = self.start.ok_or(Wrong::NotAllowed)?;
        contained(|| self.run(start, message, stop))?.map(|((), left)| left)
    }

    pub fn handle(&mut self, message: &[u8], stop: &AtomicBool) -> Result<Left, Wrong> {
        let handle = self.handle.ok_or(Wrong::NotAllowed)?;
        contained(|| self.run(handle, message, stop))?.map(|((), left)| left)
    }

    /// A question that changes nothing and is answered at once.
    pub fn ask(&mut self, message: &[u8]) -> Result<Vec<u8>, Wrong> {
        let call = self.call;
        self.store.data_mut().pure = true;
        let (answer, _) = self.run(call, message, &AtomicBool::new(false))?;
        let (at, length) = ((answer >> 32) as usize, answer as u32 as usize);
        let bytes = self.memory.data(&self.store).get(at..).and_then(|rest| rest.get(..length));
        let bytes = bytes.ok_or_else(|| Wrong::Broke("its answer is outside its memory".into()))?;
        Ok(bytes.to_vec())
    }

    /// How many bytes of memory it has. They never get fewer.
    pub fn memory(&self) -> usize {
        self.memory.data_size(&self.store)
    }

    /// What it wrote for the log since the last time, also if it has failed.
    pub fn lines(&mut self) -> Vec<(Level, String)> {
        std::mem::take(&mut self.store.data_mut().lines)
    }

    fn run<Gives: wasmi::WasmResults>(
        &mut self,
        function: TypedFunc<(u32, u32), Gives>,
        message: &[u8],
        stop: &AtomicBool,
    ) -> Result<(Gives, Left), Wrong> {
        let length = u32::try_from(message.len()).map_err(|_| Wrong::Memory)?;
        // A long message is more work.
        let limits = &self.store.data().limits;
        let mut work =
            Work { left: limits.work + limits.work_per_byte * message.len() as u64, stop };
        let all = work.left;
        let at = work.call(&mut self.store, self.alloc, length)?;
        let place = self.memory.data_mut(&mut self.store).get_mut(at as usize..);
        let place = place.and_then(|rest| rest.get_mut(..message.len()));
        let place = place.ok_or_else(|| Wrong::Broke("it made no room for a message".into()))?;
        place.copy_from_slice(message);
        let gives = work.call(&mut self.store, function, (at, length))?;
        let inside = self.store.data_mut();
        inside.waiting = 0;
        let sent = std::mem::take(&mut inside.sent);
        Ok((gives, Left { sent, work: all - work.left }))
    }
}

thread_local! {
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
}

/// Runs the engine. If it panics, that is the end of one plugin and of nothing else.
fn contained<T>(work: impl FnOnce() -> T) -> Result<T, Wrong> {
    let before = CONTAINED.replace(true);
    let done = catch_unwind(AssertUnwindSafe(work));
    CONTAINED.set(before);
    done.map_err(|_| Wrong::Broke("the engine failed".into()))
}

/// For a panic hook: this panic is one of the engine's, and it ends only a plugin.
pub fn is_contained() -> bool {
    CONTAINED.get()
}

/// How much a call may still do.
struct Work<'a> {
    left: u64,
    stop: &'a AtomicBool,
}

impl Work<'_> {
    /// Calls a function a slice at a time, until it ends, has done too much or is stopped.
    fn call<Takes: wasmi::WasmParams, Gives: wasmi::WasmResults>(
        &mut self,
        store: &mut Store<Inside>,
        function: TypedFunc<Takes, Gives>,
        takes: Takes,
    ) -> Result<Gives, Wrong> {
        let mut given = SLICE.min(self.left);
        fuel(store, given)?;
        let mut ran = function.call_resumable(&mut *store, takes);
        loop {
            let rest = store.get_fuel().unwrap_or(0);
            self.left = self.left.saturating_sub(given.saturating_sub(rest));
            let paused = match ran.map_err(|why| wrong(store, &why))? {
                TypedResumableCall::Finished(gives) => return Ok(gives),
                TypedResumableCall::HostTrap(ended) => {
                    return Err(wrong(store, ended.host_error()));
                }
                TypedResumableCall::OutOfFuel(paused) => paused,
            };
            if self.stop.load(Ordering::Relaxed) {
                return Err(Wrong::Stopped);
            }
            let needs = paused.required_fuel();
            if needs > self.left {
                return Err(Wrong::Work);
            }
            given = SLICE.max(needs).min(self.left);
            fuel(store, given)?;
            ran = paused.resume(&mut *store);
        }
    }
}

fn fuel(store: &mut Store<Inside>, amount: u64) -> Result<(), Wrong> {
    store.set_fuel(amount).map_err(|why| Wrong::Broke(why.to_string()))
}

/// Why a call failed.
fn wrong(store: &mut Store<Inside>, why: &Error) -> Wrong {
    let inside = store.data_mut();
    if let Some(ours) = inside.wrong.take() {
        return ours;
    }
    if inside.full {
        return Wrong::Memory;
    }
    // A panic logs its words before it traps.
    let said = inside.lines.last().map(|(_, line)| format!(": {line}")).unwrap_or_default();
    Wrong::Broke(format!("{why}{said}"))
}

/// What a plugin can call.
fn functions(engine: &Engine) -> Result<Linker<Inside>, Error> {
    let mut linker = Linker::new(engine);
    linker.func_wrap("kr", "send", |mut caller: Caller<'_, Inside>, at: u32, length: u32| {
        pay(&mut caller, length)?;
        impure(&mut caller)?;
        let bytes = part(&caller, at, length)?.to_vec();
        let inside = caller.data_mut();
        inside.waiting += bytes.len();
        let many = inside.sent.len() >= inside.limits.open;
        if many || inside.waiting > inside.limits.waiting {
            return Err(end(inside, Wrong::Flood));
        }
        inside.sent.push(bytes);
        Ok(())
    })?;
    linker.func_wrap("kr", "now", |mut caller: Caller<'_, Inside>| {
        pay(&mut caller, 0)?;
        impure(&mut caller)?;
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Ok::<i64, Error>(since.as_millis() as i64)
    })?;
    linker.func_wrap("kr", "monotonic", |mut caller: Caller<'_, Inside>| {
        pay(&mut caller, 0)?;
        impure(&mut caller)?;
        Ok::<i64, Error>(caller.data().began.elapsed().as_millis() as i64)
    })?;
    linker.func_wrap("kr", "random", |mut caller: Caller<'_, Inside>, at: u32, length: u32| {
        pay(&mut caller, length)?;
        impure(&mut caller)?;
        let memory = caller.data().memory;
        let place = memory.filter(|_| length <= RANDOM).and_then(|memory| {
            memory.data_mut(&mut caller).get_mut(at as usize..)?.get_mut(..length as usize)
        });
        let place = place.ok_or_else(|| Error::new("no room for random bytes"))?;
        let random = ring::rand::SystemRandom::new();
        ring::rand::SecureRandom::fill(&random, place).map_err(|_| Error::new("no random bytes"))
    })?;
    linker.func_wrap(
        "kr",
        "log",
        |mut caller: Caller<'_, Inside>, level: u32, at: u32, length: u32| {
            pay(&mut caller, length)?;
            let line = part(&caller, at, length)?;
            let line = String::from_utf8_lossy(&line[..line.len().min(LINE)]).into_owned();
            let inside = caller.data_mut();
            // The last ones say most when it goes wrong.
            if inside.lines.len() >= inside.limits.lines {
                inside.lines.remove(0);
            }
            inside.lines.push((Level::of(level), line));
            Ok::<(), Error>(())
        },
    )?;
    Ok(linker)
}

/// Our own work counts as the plugin's.
fn pay(caller: &mut Caller<'_, Inside>, bytes: u32) -> Result<(), Error> {
    let price = OUR_CALL + u64::from(bytes) / 16;
    let rest = caller.get_fuel()?;
    caller.set_fuel(rest.saturating_sub(price))
}

/// A pure question has the same answer every time, so it gets no clock and nothing random.
fn impure(caller: &mut Caller<'_, Inside>) -> Result<(), Error> {
    let inside = caller.data_mut();
    if inside.pure { Err(end(inside, Wrong::NotAllowed)) } else { Ok(()) }
}

fn end(inside: &mut Inside, why: Wrong) -> Error {
    let words = why.to_string();
    inside.wrong = Some(why);
    Error::new(words)
}

/// A part of the plugin's memory.
fn part<'a>(caller: &'a Caller<'_, Inside>, at: u32, length: u32) -> Result<&'a [u8], Error> {
    let memory = caller.data().memory.ok_or_else(|| Error::new("no memory"))?;
    let part = memory.data(caller).get(at as usize..).and_then(|rest| rest.get(..length as usize));
    part.ok_or_else(|| Error::new("outside its memory"))
}
