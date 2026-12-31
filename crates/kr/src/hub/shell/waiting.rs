// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Lines that a person sends while a command runs. A program that reads gets such a line at once. One
//! that doesn't never gets it: the line waits in the conversation and is typed at the shell's next
//! prompt, unless the person has taken the terminal back first.

use super::Shell;
use super::typing::{Of, Typing};
use crate::hold;
use crate::hub::call::no;
use crate::hub::typing::{self, NAME_THE_FILE, NOT_WRITTEN, unnamed, with_files};
use crate::hub::{Cx, Done, Mail, Queued, now};
use crate::link::file_ref;
use crate::plugins::runs_shell;
use kr_wire::{What, Why};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::pin::pin;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

/// How long after a program has read a line before anything more is done: it may turn to a
/// password question the next moment.
const SETTLES: Duration = Duration::from_millis(300);
/// What the conversation knows a waiting line by, as an agent's own conversation for its messages.
pub const SHELL_LINES: &str = "shell";
/// A program that reads has a line by then. One that doesn't may turn to a password question next,
/// which would read what lies there, so the line is taken back and waits for the prompt.
const READS_AT_ONCE: Duration = Duration::from_millis(300);
/// It read a line only after this long, so it did something else when the line came.
const READS_LATE: Duration = Duration::from_millis(100);
/// Nobody knows of the line by then, as while the person's own typing goes first: it gets its row.
const SHOWS: Duration = Duration::from_millis(700);
const MAY_ASK: &str = "Not sent yet: what runs now may ask for a password next, and would take your \
                       message for it. Tap Send, and it is typed when this command is over.";
const ASKED: &str = "Not sent: a question came up as you sent this. Write it again if it was the answer. Tap \
                     Send, and it is typed when this command is over.";
const UNREAD: &str = "Not sent: what runs now asks something but didn't read your message. Tap Send, \
                      and it is typed when this command is over.";
const PART: &str = "What runs now read only the first part of your message. Tap Send, and all of it \
                    is typed when this command is over.";
const BUSY: &str = "Not sent: what runs now didn't read your message. Write it again if it was for \
                    that program. Tap Send, and it is typed as a command when this one is over.";
const MAY_HAVE: &str = "Your message may have gone in as the answer to a password question. Tap Send \
                        if it is still to run when this command is over.";
const CUT_OFF: &str = "Your message may have gone in already: KalaReach was stopped at that moment. Tap Send \
                       if it is still to run when this command is over.";
const TYPED_FIRST: &str =
    "Not run: something else was typed first. Tap Send, and it is typed at the prompt.";
const HALF_READ: &str = "Not run: your shell didn't take all of it. Look in Terminal, then tap Send, and \
                         it is typed at the prompt.";
const NOT_NOTED: &str =
    "Not run: the computer's disk may be full. Tap Send, and it is typed at the prompt.";
const LOOK_FIRST: &str = "Not sent yet: your shell isn't ready. Look in Terminal, then tap Send, \
                          and it is typed there.";
const MORE: &str = "Not sent yet: what runs now may ask something else next. Tap Send, and it is typed at \
                    your shell's prompt.";
const STARTED_AGAIN: &str = "Your message may have run already: KalaReach was started again at that moment. Look, \
                             then tap Send if it is still to run.";
/// A prompt whose editor never says that it reads, as where a start file writes over the mark, is
/// taken to read by then.
const LATE_EDITOR: Duration = Duration::from_millis(1500);

#[derive(Clone, Serialize, Deserialize)]
pub struct Line {
    id: String,
    text: String,
    files: Vec<String>,
}

/// Why a session's first line isn't typed by itself.
pub enum Unstarted {
    /// Somebody has typed there.
    TypedFirst,
    /// The shell read the start of it.
    HalfRead,
    /// It couldn't be noted that it is typed, so after a crash it would be typed again.
    NotNoted,
    /// Something else may stand there than the shell's prompt.
    NoPrompt,
}

/// The program in front that a line can be offered to.
#[derive(Clone, Copy)]
pub struct Reader {
    pub program: u32,
    /// Its number, which changes with the program in front.
    pub front: u64,
    /// It is the session's own shell.
    pub shell: bool,
    /// It has a question up, which the line answers.
    pub asks: bool,
    /// Its last row reads like a question, though no card is up.
    pub may_ask: bool,
    /// It has read an answer, and the line was sent right behind that one.
    pub answered: bool,
    /// It hands on what it gets to a terminal of its own, where a line lies until something reads
    /// it, and nothing asks for one now.
    pub blind: bool,
    /// It sleeps or waits for something else, so it doesn't read. A line would lie in the terminal,
    /// and a password question that comes meanwhile would read it.
    pub rests: bool,
}

impl Reader {
    /// The shell may be back at its prompt at any moment, where it runs the first of several lines
    /// at once, and before what waits for the prompt already (`behind`). So these wait too, unless
    /// it asks something.
    fn takes(self, text: &str, behind: bool) -> bool {
        self.may_ask || !self.rests && (!self.shell || !behind && !text.contains('\n'))
    }

    /// What it is offered is no command for the shell, and neither is what was sent behind that.
    fn for_it(self) -> bool {
        self.asks || self.may_ask || self.answered
    }
}

/// What came of a line that was offered to the program in front.
pub enum Told {
    /// It has neither read it nor left it yet.
    Slow,
    /// `late`: it did something else when the line came.
    Read {
        late: bool,
    },
    Left,
    /// It was no longer there when the line was to go in.
    Untouched,
    /// It has read some of it and left the rest.
    Part,
    /// The holder didn't say, so it may have read it.
    Unsure,
}

struct Offered {
    line: Line,
    /// The line as the shell would name its command.
    typed: String,
    reader: Reader,
    taken_back: u64,
    shown: bool,
    /// The shell has started it as a command already.
    ran: bool,
    /// The last line that was there when the command ended. What was sent after that is for the shell.
    last: Option<String>,
}

#[derive(Default)]
pub struct Waiting {
    /// The line that the program in front is being offered, one at a time.
    offered: Option<Offered>,
    /// The number of the program that let a line lie, and whether it has printed since: until it
    /// has, it isn't offered another.
    deaf: Option<(u64, bool)>,
    /// The number of the last program that has read a line without a question for one. What is sent
    /// to it after that may be more of the same, and no command for the shell.
    read: Option<u64>,
    /// The number of the last program that has read a line of a phone.
    pub took: Option<u64>,
    /// Goes up when the person takes the terminal back: no line from before that is typed by itself.
    taken_back: u64,
    /// The row and the words of a line that waited and is typed at the prompt now. The command that
    /// it starts takes the row's place.
    pub typed: Option<(String, String)>,
    /// When the prompt was drawn, until a line is typed there or a command runs.
    pub prompted: Option<Instant>,
    count: u32,
    /// Something became of a line, and whoever said it waits to hear that it is saved.
    unsaved: Option<Vec<Done>>,
    /// The last main process was killed while a line was being offered.
    cut_off: bool,
    /// Lines that were not sent to the program in front as they came. None of them gets one.
    for_prompt: Vec<String>,
}

impl Waiting {
    /// The shell has started a command. Its row, if it is the line that the shell itself is being
    /// offered, which it reads at its next prompt: then the command takes that row's place.
    pub fn started(&mut self, title: &str) -> Option<String> {
        let offered = self.offered.as_mut();
        let offered = offered.filter(|offered| !offered.ran && offered.typed == title)?;
        (offered.ran, offered.shown) = (true, true);
        Some(offered.line.id.clone())
    }

    /// Something was printed, so a program that was busy may read by now.
    pub fn printed(&mut self) {
        if let Some((_, printed)) = &mut self.deaf {
            *printed = true;
        }
    }

    fn listens(&mut self, reader: Reader) -> bool {
        if reader.rests {
            self.deaf = Some((reader.front, false));
        }
        reader.may_ask || !matches!(self.deaf, Some((front, false)) if front == reader.front)
    }
}

impl Shell {
    /// A line that came while a command runs, or behind lines that wait. `reader`: the program that
    /// the person saw, if it is still the one in front. `asked`: another one is, with a question
    /// that they may have meant to answer.
    pub fn say_later(
        &mut self,
        cx: &Cx,
        reader: Option<Reader>,
        asked: bool,
        text: &str,
        files: &[String],
        done: Done,
    ) {
        if unnamed(text, files) {
            let _ = done.send(no(Why::Unsupported, NAME_THE_FILE));
            return;
        }
        let line = self.new_line(text, files);
        // Whoever sent it need not wait for the program: Stop must not queue up behind this.
        self.waiting.unsaved.get_or_insert_default().push(done);
        let free = self.waiting.offered.is_none();
        // Before its first mark the shell isn't at its prompt, and its start file may ask anything.
        let behind = self.marked && !cx.queued(SHELL_LINES).is_empty();
        // Just after a Stop a shell is on its way to its prompt, which throws away what stands there.
        let mut listens = |reader: &Reader| {
            self.waiting.listens(*reader)
                && reader.takes(text, behind)
                && (reader.asks || !self.ends() || !(reader.shell || runs_shell(reader.program)))
        };
        match reader.filter(|reader| free && listens(reader)) {
            Some(reader) if reader.blind => {
                show(cx, &line);
                keep_from(cx, &line.id, MAY_ASK);
            }
            Some(reader) => self.offer(cx, line, reader, false),
            None => {
                // One that is still being offered came first, so it shows first.
                self.show_offered(cx);
                show(cx, &line);
                if reader.is_none() {
                    let waits = cx.queued(SHELL_LINES);
                    self.waiting.for_prompt.retain(|id| waits.contains(id));
                    self.waiting.for_prompt.push(line.id.clone());
                }
                // An answer to a program that doesn't read is no command for the shell.
                match reader.filter(|_| free) {
                    _ if asked => keep_from(cx, &line.id, ASKED),
                    Some(reader) if reader.asks => keep(cx, &line.id),
                    Some(reader) if self.waiting.read == Some(reader.front) => {
                        keep_from(cx, &line.id, BUSY);
                    }
                    _ => {}
                }
            }
        }
    }

    fn new_line(&mut self, text: &str, files: &[String]) -> Line {
        self.waiting.count += 1;
        let id = format!("line-{}-{:05}", now(), self.waiting.count % 100_000);
        Line { id, text: text.to_owned(), files: files.to_vec() }
    }

    /// The line that this session was started for, once only the person sends it.
    pub fn hold_first(&mut self, cx: &Cx, text: &str, why: Unstarted) {
        let line = self.new_line(text, &[]);
        show(cx, &line);
        let why = match why {
            Unstarted::TypedFirst => TYPED_FIRST,
            Unstarted::HalfRead => HALF_READ,
            Unstarted::NotNoted => NOT_NOTED,
            Unstarted::NoPrompt => LOOK_FIRST,
        };
        keep_from(cx, &line.id, why);
        self.must_save();
    }

    /// Types a line for `reader` and nobody else, and says what came of it.
    fn offer(&mut self, cx: &Cx, line: Line, reader: Reader, shown: bool) {
        let Some((typed, bytes)) = self.written(&line) else {
            if !shown {
                show(cx, &line);
            }
            return keep_from(cx, &line.id, NOT_WRITTEN);
        };
        let (id, taken_back) = (line.id.clone(), self.waiting.taken_back);
        if let Some(run) = &self.run {
            run.offers(&bytes);
        }
        cx.types_below();
        let (ran, last) = (false, None);
        self.waiting.offered = Some(Offered { line, typed, reader, taken_back, shown, ran, last });
        let cx = cx.clone();
        tokio::spawn(async move {
            let tried = |told| Mail::Tried { id: id.clone(), told };
            let since = Instant::now();
            // Nothing is left of it for what comes after a program that doesn't read it.
            let mut typing = pin!(cx.offer(reader, &bytes, READS_AT_ONCE));
            let read = match timeout(SHOWS, &mut typing).await {
                Ok(read) => read,
                Err(_) => {
                    cx.mail(tried(Told::Slow)).await;
                    typing.await
                }
            };
            let told = match read {
                Ok(hold::Typed::Read) => Told::Read { late: since.elapsed() >= READS_LATE },
                Ok(hold::Typed::Part) => Told::Part,
                Ok(hold::Typed::Gone) => Told::Left,
                Ok(hold::Typed::Untouched | hold::Typed::Unsupported) => Told::Untouched,
                Err(hold::Closed) => Told::Unsure,
            };
            if matches!(told, Told::Read { .. }) {
                // A program that read one line may turn to a password question the next moment.
                sleep(SETTLES).await;
            }
            cx.mail(tried(told)).await;
        });
    }

    /// The program in front has read the line that was offered to it, or has not, or not yet.
    /// `now`: the program that is in front now, where a command still runs. `secret`: a password is
    /// asked for by now.
    pub fn tried(&mut self, cx: &Cx, id: &str, told: Told, now: Option<Reader>, secret: bool) {
        if self.waiting.offered.as_ref().is_none_or(|offered| offered.line.id != id) {
            return;
        }
        if matches!(told, Told::Slow) {
            if let Some(run) = &self.run {
                run.still_offers();
            }
            return self.show_offered(cx);
        }
        let Some(offered) = self.waiting.offered.take() else { return };
        self.must_save();
        let same = now.is_some_and(|now| now.front == offered.reader.front);
        let taken_back = offered.taken_back != self.waiting.taken_back;
        // Windows can't say whether a program had read the line before it ended. One that asked for
        // it and then ended by itself had.
        let answered = cfg!(windows) && !same && !taken_back && offered.reader.may_ask;
        let told = match told {
            Told::Left if answered => Told::Read { late: false },
            _ if offered.ran => Told::Read { late: false },
            Told::Untouched => Told::Left,
            // It asked for one key and has it: only the Enter was left, or the rest of "yes".
            Told::Part if offered.reader.may_ask && is_one_key(&offered.typed) => {
                Told::Read { late: false }
            }
            told => told,
        };
        if let Some(run) = &self.run {
            run.offered(matches!(told, Told::Left));
        }
        // It was offered to the shell itself as the command began, and a program has taken the
        // shell's place since: that one may read it, unless it was the answer to a question that is
        // over.
        let is_for = |now: &Reader| {
            let open = now.may_ask || !offered.reader.for_it();
            open && !now.shell && !now.blind && !now.rests
        };
        if matches!(told, Told::Left)
            && offered.reader.shell
            && !taken_back
            && !secret
            && let Some(now) = now.filter(is_for)
        {
            let Reader { asks, may_ask, answered, .. } = offered.reader;
            let reader = Reader { asks, may_ask, answered, ..now };
            return self.offer(cx, offered.line, reader, offered.shown);
        }
        if let Told::Read { late } = told {
            self.waiting.deaf = None;
            if !offered.reader.shell {
                self.waiting.took = Some(offered.reader.front);
            }
            if !offered.reader.shell && !offered.reader.may_ask {
                self.waiting.read = Some(offered.reader.front);
            }
            if secret && late && !offered.reader.asks {
                // It may be what the password question read.
                if !offered.shown {
                    show(cx, &offered.line);
                }
                self.hold_waiting(cx);
                return keep_from(cx, id, MAY_HAVE);
            }
            if !offered.ran {
                if offered.shown
                    && let Some(message) = cx.waiting(id)
                {
                    cx.put(id.to_owned(), message.row(false, false));
                }
                // The shell's line editor may have taken it: its command takes the row.
                if offered.reader.shell && self.marked {
                    self.waiting.typed = Some((id.to_owned(), offered.typed.clone()));
                }
            }
            // What was sent while this one was offered is for the same reader. What waited before
            // it was left by a program already, and is for the shell.
            let waits = cx.queued(SHELL_LINES);
            let for_prompt = |id: &String| self.marked && self.waiting.for_prompt.contains(id);
            let behind = waits.iter().filter(|next| next.as_str() > id && !for_prompt(next));
            let behind: Vec<String> = behind.cloned().collect();
            let next = behind.first().cloned();
            if secret {
                self.hold_waiting(cx);
            } else if !self.marked
                && let Some(next) = &next
            {
                // The start file read an answer. This one was sent before the next question came, so
                // it may be anything, and a later answer must not overtake it.
                keep_from(cx, next, MORE);
            } else if let Some(now) = now.filter(|_| same && !taken_back)
                && let Some(next) = next
                && let Some(message) = cx.waiting(&next)
            {
                let answered = offered.reader.for_it();
                let reader = Reader { asks: false, answered, ..now };
                if reader.blind {
                    keep_from(cx, &next, MAY_ASK);
                } else if reader.takes(&message.text, self.marked && waits.first() != Some(&next)) {
                    self.offer(cx, line(next, &message), reader, true);
                } else if answered {
                    keep_rest(cx, &next);
                } else if self.waiting.read == Some(now.front) {
                    // As for one that is sent a moment later.
                    keep_from(cx, &next, BUSY);
                }
            } else if offered.reader.for_it() || !offered.reader.shell && !same {
                // The one that asked or read has gone. The shell itself may have read the line at
                // its prompt.
                let meant = |next: &&String| offered.last.as_ref().is_none_or(|last| *next <= last);
                for next in behind.iter().filter(meant) {
                    keep(cx, next);
                }
            }
            return;
        }
        self.waiting.deaf = Some((offered.reader.front, false));
        if !offered.shown {
            show(cx, &offered.line);
        }
        // An answer is no command for the shell, and neither is what was sent after it. And
        // Windows throws away what a program that ends has not read, so there nobody knows whether
        // such a one had read it.
        let gone = cfg!(windows) && !same;
        if offered.reader.asks || offered.reader.answered {
            self.hold_waiting(cx);
        } else if matches!(told, Told::Part) {
            // Typed again as it is, its first line would run twice.
            keep_from(cx, id, PART);
        } else if offered.reader.may_ask {
            keep_from(cx, id, UNREAD);
        } else if matches!(told, Told::Unsure) || gone || taken_back {
            keep(cx, id);
        } else if self.waiting.read == Some(offered.reader.front) {
            keep_from(cx, id, BUSY);
        }
    }

    /// Who hears that a line has arrived once it is saved, if there is anything to save.
    pub fn unsaved(&mut self) -> Option<Vec<Done>> {
        self.waiting.unsaved.take()
    }

    /// The command has ended.
    pub(super) fn command_over(&mut self, cx: &Cx) {
        if let Some(offered) = &mut self.waiting.offered {
            let last = cx.queued(SHELL_LINES).pop();
            offered.last = Some(last.unwrap_or_else(|| offered.line.id.clone()));
        }
    }

    /// What became of a line has to be saved.
    pub(super) fn must_save(&mut self) {
        self.waiting.unsaved.get_or_insert_default();
    }

    /// The line that a program is being offered.
    pub(super) fn offered(&self) -> Option<Line> {
        self.waiting.offered.as_ref().map(|offered| offered.line.clone())
    }

    /// An earlier main process was killed while it offered this line.
    pub(super) fn cut_off(&mut self, cx: &Cx, line: &Line) {
        show(cx, line);
        keep_from(cx, &line.id, CUT_OFF);
        self.waiting.cut_off = true;
    }

    /// The command that ran when an earlier main process stopped, if lines waited then. Empty if
    /// one of them may have been typed.
    pub fn waited(&self, cx: &Cx) -> Option<String> {
        let waited = self.waiting.cut_off || !cx.queued(SHELL_LINES).is_empty();
        let run = self.run.as_ref().filter(|_| !self.waiting.cut_off);
        waited.then(|| run.map(|run| run.command().id.clone()).unwrap_or_default())
    }

    pub fn still_runs(&self, id: &str) -> bool {
        self.run.as_ref().is_some_and(|run| run.command().id == id)
    }

    /// One of the lines that wait may have gone in already. So only the person sends any of them.
    pub fn hold_waited(&mut self, cx: &Cx) {
        // The one that was being offered says so itself.
        if let Some(first) = cx.queued(SHELL_LINES).first().filter(|_| !self.waiting.cut_off) {
            keep_from(cx, first, STARTED_AGAIN);
        }
        self.hold_waiting(cx);
    }

    /// The line that a program is being offered right now.
    pub fn offering(&self) -> Option<&str> {
        self.waiting.offered.as_ref().map(|offered| offered.line.id.as_str())
    }

    /// Whether a program with this number or a later one has read a line of a phone, or may just be
    /// reading one. What comes behind that may be more of the same, and no command.
    pub fn has_read(&self, since: u64) -> bool {
        let offered = self.waiting.offered.as_ref().filter(|offered| !offered.reader.shell);
        let reads = offered.map(|offered| offered.reader.front);
        self.waiting.took.max(reads).is_some_and(|front| front >= since)
    }

    /// Lines wait for the prompt, so one that is sent now comes behind them.
    pub fn waits_for_prompt(&self, cx: &Cx) -> bool {
        self.waiting.offered.is_some() || !cx.queued(SHELL_LINES).is_empty()
    }

    /// Something else has the terminal than the prompt that the lines wait for.
    pub fn look_first(&mut self, cx: &Cx) {
        if let Some(first) = cx.queued(SHELL_LINES).first() {
            keep_from(cx, first, LOOK_FIRST);
        }
    }

    /// The person stops the command or types at the desk, or a program takes the keyboard: what waits
    /// was written for the prompt as it was, and now only the person sends it.
    pub fn hold_waiting(&mut self, cx: &Cx) {
        self.show_offered(cx);
        self.waiting.taken_back += 1;
        for id in cx.queued(SHELL_LINES) {
            keep(cx, &id);
            // A main process that is killed now would let it run.
            self.must_save();
        }
    }

    /// When `type_waiting` may type a line although nothing is printed until then.
    pub fn types_at(&self, cx: &Cx) -> Option<Instant> {
        let since = match &self.unrun {
            Some(line) => line.more.then_some(line.since)?,
            None => self.waiting.prompted?,
        };
        let at = since + LATE_EDITOR;
        (at > Instant::now() && self.waits_for_prompt(cx)).then_some(at)
    }

    /// Types the first line that waits, if the shell is at its prompt and reads. Says whether it did.
    /// Something else with a prompt may have taken the place of the shell.
    pub async fn type_waiting(&mut self, cx: &Cx, other: bool) -> bool {
        // A line that goes on by design brings no prompt: the next one is its rest.
        let goes_on = self
            .unrun
            .as_ref()
            .is_some_and(|line| line.more && line.since.elapsed() >= LATE_EDITOR);
        let held = self.unrun.is_some() && !goes_on || self.asking.is_some() || self.wipe.is_some();
        let busy = self.run.is_some() || held || self.waiting.offered.is_some();
        let late = self.waiting.prompted.is_some_and(|at| at.elapsed() >= LATE_EDITOR);
        // Without our lines it never says that it is at its prompt.
        let silent = !self.marked && (self.overdue || other);
        if !(self.ready || late || goes_on || silent) || busy {
            return false;
        }
        let Some(id) = cx.queued(SHELL_LINES).into_iter().next() else { return false };
        let Some(message) = cx.waiting(&id) else { return false };
        let Line { id, text, files } = line(id, &message);
        // A shell may say that it reads and only then turn on bracketed paste, without which the first
        // of two lines runs at once and its program gets the second. A shell that answers the key
        // reads by then: remove this with `asides`.
        let old = self.asides == Some(false);
        if old && !self.paste && !late && !goes_on && text.contains('\n') {
            return false;
        }
        let line = Typing { text, files, of: Of::Row(id), own: false };
        match silent {
            true => self.type_line(cx, line, b"", None).await,
            // As any line at the prompt: what reads there is the shell that drew it.
            false => self.type_at_prompt(cx, line).await,
        }
        true
    }

    /// Gives the line that is being offered its row, if it has none yet.
    pub fn show_offered(&mut self, cx: &Cx) {
        if let Some(offered) = &mut self.waiting.offered
            && !offered.shown
        {
            show(cx, &offered.line);
            offered.shown = true;
        }
    }

    /// The line as the shell names its command, and as keys with the Enter that submits it.
    fn written(&self, line: &Line) -> Option<(String, Vec<u8>)> {
        let reads = self.reads();
        let text = with_files(&line.text, &line.files, |file| reads.quote(file))?;
        let mut bytes = typing::typed(&text, self.paste);
        bytes.push(b'\r');
        Some((text.trim().to_owned(), bytes))
    }
}

fn line(id: String, message: &Queued) -> Line {
    let files = serde_json::from_value(message.send.clone()).unwrap_or_default();
    Line { id, text: message.text.clone(), files }
}

/// Its row in the conversation, which says that it waits.
fn show(cx: &Cx, line: &Line) {
    let files = line.files.iter().map(|path| file_ref(path)).collect();
    let (text, send) = (line.text.clone(), json!(line.files));
    let message =
        Queued { conversation: SHELL_LINES.to_owned(), text, files, send, ..Queued::default() };
    cx.put(line.id.clone(), message.row(true, false));
    cx.queue(&line.id, message);
}

/// All that a question for one key takes from this answer is its first letter.
fn is_one_key(answer: &str) -> bool {
    answer.chars().count() == 1
        || ["yes", "no"].iter().any(|word| answer.eq_ignore_ascii_case(word))
}

/// Only the person sends this line now, and what came after it, which may count on it: `rm` behind
/// a `cd`.
pub(super) fn keep_rest(cx: &Cx, id: &str) {
    for next in cx.queued(SHELL_LINES).iter().filter(|next| next.as_str() >= id) {
        keep(cx, next);
    }
}

/// The same, and the person is told why.
pub(super) fn keep_from(cx: &Cx, id: &str, why: &str) {
    keep_rest(cx, id);
    cx.put(format!("why-{id}"), What::Note { text: why.to_owned(), bad: false });
}

/// Only the person sends it now.
pub(super) fn keep(cx: &Cx, id: &str) {
    // An app from before held messages would show it as waiting for good.
    if cx.shows_held() {
        cx.hold(id);
    } else if let Some(message) = cx.waiting(id) {
        let text = format!("Not run. Send it again if you still want it: {}", message.text);
        cx.put(id.to_owned(), What::Note { text, bad: true });
    }
}
