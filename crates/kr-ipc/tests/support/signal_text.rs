//! The text check of the door's recorder program.
//!
//! The recorder program (`tests/signal_door.rs`) hands the door closures that record a call and
//! send nothing. That claim holds only while the program's own text can not send: it names no send
//! of the platform, no read of the caller's numbers, and no way to make a test that this check
//! does not see. This file reads the text of the program and of the files it includes, and the
//! program calls [`text_guard`] first in every test body, so a text that holds a refused thing
//! fails every case at once.
//!
//! The check reads real tokens: `tests/support/source_scan.rs` gives them from the lexer crate that
//! procedural macros use, and this file lexes nothing by hand. Comments and whitespace are gone; a
//! raw identifier (`r#name`) is the word `name`; the value of a string, byte string or C string is
//! decoded, so an escape or a line join makes the word it makes; a doc comment is the attribute
//! `#[doc = ".."]`, whose text is not read as a command. A text that does not lex, a leading shebang
//! line or dash line, and a literal of a kind that the reading does not know are refused: nothing
//! is skipped. A text that lexes and does not parse as a Rust file is refused too, and the rules
//! still read its tokens. The files that the module declarations name (a `path` attribute, or a
//! plain `mod x;`) come from the parsed file, and so does the refusal of a `path` attribute that
//! stands on no module. Every file that this check reads is a file of the recorder program, so a listed name
//! is refused as a word anywhere in it, whether a call follows or not.
//!
//! The limits, in one list. A text that holds one of these passes the check, so the proof that the
//! program sends nothing is this check, the recorder closures and a person's read of the four
//! files, and not the check alone:
//!
//! - a name built from parts at run time (a program's own `.concat()` of two literals);
//! - an `include!`, `include_str!` or `include_bytes!` whose argument is not a literal (only a
//!   literal argument is compared with the list of files), a call through a function pointer that
//!   the text receives from outside, a name that a macro builds, and a macro that a dependency
//!   defines or a derive that a dependency defines (the check allows `derive` at every depth, and
//!   finds a macro outside a function by the depth of braces, not by the function it stands in);
//! - a command word that the shell itself assembles inside a string: a quote, a backslash or a
//!   glob inside the word (`k''ill`, `k\ill`, `/bin/ki?l`), or a variable;
//! - a kernel path that no listed word names: a trace request that sends a stop (`ptrace`), and an
//!   owner of a descriptor that is later sent an input signal (`fcntl` with `F_SETOWN`);
//! - a send function that no list holds. The send words come from a read of the declarations of
//!   the locked libraries (libc 0.2.189 for every platform it declares, rustix 1.1.6 and tokio
//!   1.53.3), by the names that hold the plain send word, `sigqueue`, `raise`, `send_signal` or
//!   `sigsend`. The names `kill_on_drop` (a child that is ended when its handle drops), the two
//!   sends of the WebAssembly system interface (`__syscall_SYS_kill` and `__syscall_SYS_tkill`)
//!   and the terminal request `TIOCSIG` are listed beside them. A program of this crate can name
//!   only the standard library and what the crate's manifest lists, and the crate does not
//!   depend on `nix`, so that library is not in the audit. A later version of a library, or
//!   another library, can declare a send that the lists do not hold;
//! - a function that the check allows on purpose because it signals only the caller or sends no
//!   signal itself: `abort`, `alarm`, `setitimer` and `pthread_cancel`;
//! - a form that a newer version of the language or of the lexer reads in another way than the
//!   pinned lexer does, without making it fail: the shebang line was one, and is refused by its
//!   first characters.

use std::sync::OnceLock;

use crate::source_scan::{self, Kind, Token};

/// The start of what the check says of a form that the parse of a file can not place.
pub const NOT_PLACED: &str = "a form that the reading can not place";

/// The files of the recorder program, by their path from the crate's root: the program, and the
/// three files it includes (this check, the reader of tokens that it uses, and the containment
/// facts). A file the program names that is not here, and a file here that the
/// program does not hand to the guard, are refused.
pub const RECORDER_FILES: [&str; 4] = [
    "tests/signal_door.rs",
    "tests/support/signal_text.rs",
    "tests/support/source_scan.rs",
    "tests/support/container_facts_door.rs",
];

/// Whole identifiers that send a signal by a number, by a handle or to the caller, or name a send
/// of the platform or the end function of a child, and the held send of the identity module. The
/// names come from the declarations of the locked libraries; the header lists what that read
/// does not reach.
pub const SEND_WORDS: [&str; 29] = [
    "kill_process_group",
    "kill_current_process_group",
    "kill_process",
    "killpg",
    "sigqueue",
    "tgkill",
    "pidfd_send_signal",
    "raise",
    "pthread_kill",
    "stop_process",
    "pthread_sigqueue",
    "thr_kill",
    "thr_kill2",
    "pdkill",
    "reaper_kill",
    "kill_team",
    "kill_thread",
    "send_signal",
    "taskKill",
    "_sigqueue",
    "SignalKill",
    "SignalKill_r",
    "SignalKillSigval",
    "SignalKillSigval_r",
    "start_kill",
    "kill_on_drop",
    "__syscall_SYS_kill",
    "__syscall_SYS_tkill",
    "TIOCSIG",
];

/// The system call numbers of a signal send.
pub const SYS_WORDS: [&str; 6] = [
    "SYS_kill",
    "SYS_tkill",
    "SYS_tgkill",
    "SYS_rt_sigqueueinfo",
    "SYS_rt_tgsigqueueinfo",
    "SYS_pidfd_send_signal",
];

/// The reads of a group or session that only the readers of the caller's numbers may make.
pub const READ_WORDS: [&str; 4] = ["getpgid", "getsid", "getpgrp", "tcgetsid"];

/// Words of a form that can make a call this check does not read: a foreign declaration, and
/// inline assembly.
pub const FORM_WORDS: [&str; 3] = ["extern", "asm", "global_asm"];

/// The characters that end a word inside a string literal: whitespace, the shell's separators and
/// the quotes, so that a quoted command word is read as the word it is.
pub const LITERAL_SEPARATORS: &str = ";&|()'\"`";

/// The attribute names that run code before a test is entered.
pub const START_UP_ATTRIBUTES: [&str; 4] = ["link_section", "ctor", "dtor", "used"];

/// The attributes a file of the recorder program may use.
pub const ALLOWED_ATTRIBUTES: [&str; 8] = [
    "test", "ignore", "cfg", "allow", "expect", "derive", "path", "doc",
];

/// The send word that the C library and the signal modules of other crates share. It is made from
/// two parts, as the command words are, so that this file holds none of them whole.
fn plain_send_word() -> String {
    ["k", "ill"].concat()
}

/// The names of the programs that send a signal by a name: each is made from parts, so that this
/// file holds none of them whole and its own text passes the check it makes.
fn command_words() -> Vec<String> {
    [
        ["k", "ill"],
        ["pk", "ill"],
        ["k", "illall"],
        ["sk", "ill"],
        ["tk", "ill"],
        ["taskk", "ill"],
    ]
    .iter()
    .map(|parts| parts.concat())
    .collect()
}

/// One refused thing: the file, the line and what was found.
#[derive(Debug)]
struct Found {
    file: String,
    line: usize,
    word: String,
}

fn word(tokens: &[Token], at: usize) -> Option<&str> {
    tokens.get(at).and_then(Token::word)
}

fn punct(tokens: &[Token], at: usize) -> Option<char> {
    match tokens.get(at) {
        Some(Token {
            kind: Kind::Punct(c),
            ..
        }) => Some(*c),
        _ => None,
    }
}

fn literal(tokens: &[Token], at: usize) -> Option<&str> {
    tokens.get(at).and_then(Token::literal)
}

/// Whether the words `parts`, joined by `::`, begin at `at`.
fn run(tokens: &[Token], at: usize, parts: &[&str]) -> bool {
    let mut next = at;
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            if punct(tokens, next) != Some(':') || punct(tokens, next + 1) != Some(':') {
                return false;
            }
            next += 2;
        }
        if word(tokens, next) != Some(part) {
            return false;
        }
        next += 1;
    }
    true
}

/// The directory of a file given by its path from the crate's root.
fn directory_of(file: &str) -> &str {
    file.rfind('/').map_or("", |at| &file[..at])
}

/// The path from the crate's root of `relative`, as the file `file` names it.
fn resolved(file: &str, relative: &str) -> String {
    let mut parts: Vec<&str> = directory_of(file)
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// Records `what` as found at the token `at` of `file`.
fn refuse(found: &mut Vec<Found>, file: &str, tokens: &[Token], at: usize, what: String) {
    found.push(Found {
        file: file.to_owned(),
        line: tokens[at].line,
        word: what,
    });
}

/// The words of the rule: a send by a number, a read of a group or session, and a call of the raw
/// system call that is not the plain form.
fn rule_words(file: &str, tokens: &[Token], found: &mut Vec<Found>) {
    let plain = plain_send_word();
    let commands = command_words();
    for at in 0..tokens.len() {
        let Some(name) = word(tokens, at) else {
            continue;
        };
        if SEND_WORDS.contains(&name)
            || SYS_WORDS.contains(&name)
            || READ_WORDS.contains(&name)
            || FORM_WORDS.contains(&name)
        {
            refuse(found, file, tokens, at, name.to_owned());
        }
        // The name of a signalling tool as a name in the text (a library function of that name, as
        // the runtime module of rustix has).
        if !name.is_ascii() {
            // The compiler reads an identifier in its normal form, so a name with a letter that
            // has other spellings (`Signal` and the Kelvin sign in `SignalKill`) is the listed
            // name to the compiler and not to this check: no such name is read.
            refuse(
                found,
                file,
                tokens,
                at,
                "a name that is not ASCII".to_owned(),
            );
        }
        if name == plain {
            // The plain send word names a send of the C library, of a signal module and of a
            // child, and no file of the recorder program holds it as a name.
            refuse(found, file, tokens, at, plain.clone());
        }
        if name != plain && commands.iter().any(|command| command == name) {
            refuse(
                found,
                file,
                tokens,
                at,
                format!("a command word as a name: {name}"),
            );
        }
        if name == "use" {
            // Every `use` is read to its `;`: no name may be brought in under another name (`as _`
            // brings a trait in and names nothing), and no module may be brought in whole by a
            // glob.
            let mut next = at + 1;
            while next < tokens.len() && punct(tokens, next) != Some(';') {
                if word(tokens, next) == Some("as") && word(tokens, next + 1) != Some("_") {
                    refuse(found, file, tokens, next, "use with as".to_owned());
                }
                if punct(tokens, next) == Some('*') {
                    refuse(found, file, tokens, next, "use with *".to_owned());
                }
                next += 1;
            }
        }
        if name == "syscall" {
            // Every `syscall` word is refused but the call whose first argument is the path
            // `libc::SYS_<name>` of a system call that is not a send, and a comma. A bare name or
            // an expression could be a constant of the text's own, and a word that no `(`
            // follows (a function item in parentheses, an import, a pointer) is no call to read.
            let plain_form = punct(tokens, at + 1) == Some('(')
                && word(tokens, at + 2) == Some("libc")
                && punct(tokens, at + 3) == Some(':')
                && punct(tokens, at + 4) == Some(':')
                && word(tokens, at + 5).is_some_and(|argument| {
                    argument.starts_with("SYS_") && !SYS_WORDS.contains(&argument)
                })
                && punct(tokens, at + 6) == Some(',');
            if !plain_form {
                refuse(found, file, tokens, at, "syscall".to_owned());
            }
        }
        if name == "concat" && punct(tokens, at + 1) == Some('!') {
            refuse(found, file, tokens, at, "concat!".to_owned());
        }
    }
}

/// What a text of the recorder program may not name: the door's own names, and the send module.
fn recorder_words(file: &str, tokens: &[Token], found: &mut Vec<Found>) {
    for at in 0..tokens.len() {
        let Some(name) = word(tokens, at) else {
            continue;
        };
        let refused = name == "to_group"
            || name == "to_process"
            || run(tokens, at, &["signal", "send"])
            || run(tokens, at, &["super", "send"]);
        if refused {
            found.push(Found {
                file: file.to_owned(),
                line: tokens[at].line,
                word: name.to_owned(),
            });
        }
    }
}

/// The forms that this check cannot read, and so refuses: a start-up initialiser, a test made by
/// an attribute or a macro it does not know, a program started by the name of a signalling tool,
/// and a file that is not in the list.
fn unreadable_forms(file: &str, tokens: &[Token], found: &mut Vec<Found>) {
    let commands = command_words();
    let mut depth = 0_usize;
    for at in 0..tokens.len() {
        match &tokens[at].kind {
            Kind::Punct('{') => depth += 1,
            Kind::Punct('}') => depth = depth.saturating_sub(1),
            Kind::Literal(text) => {
                // The text of a doc comment (the value of a `doc` attribute) is documentation and
                // is not read as a command.
                let documentation = at >= 3
                    && punct(tokens, at - 1) == Some('=')
                    && word(tokens, at - 2) == Some("doc")
                    && punct(tokens, at - 3) == Some('[')
                    && punct(tokens, at + 1) == Some(']');
                if documentation {
                    continue;
                }
                let named = text
                    .split(|c: char| c.is_whitespace() || LITERAL_SEPARATORS.contains(c))
                    .filter(|part| !part.is_empty())
                    .filter_map(|part| part.rsplit('/').next())
                    .find(|part| commands.iter().any(|command| command == part));
                if let Some(command) = named {
                    refuse(
                        found,
                        file,
                        tokens,
                        at,
                        format!("a command word in a string: {command}"),
                    );
                }
            }
            Kind::Punct('#') => {
                let open = if punct(tokens, at + 1) == Some('!') {
                    at + 2
                } else {
                    at + 1
                };
                if punct(tokens, open) != Some('[') {
                    continue;
                }
                let mut end = open + 1;
                let mut nested = 1_usize;
                while end < tokens.len() {
                    match punct(tokens, end) {
                        Some('[') => nested += 1,
                        Some(']') => {
                            nested -= 1;
                            if nested == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    end += 1;
                }
                let mut path = Vec::new();
                let mut next = open + 1;
                while let Some(segment) = word(tokens, next) {
                    path.push(segment);
                    if punct(tokens, next + 1) == Some(':') && punct(tokens, next + 2) == Some(':')
                    {
                        next += 3;
                    } else {
                        break;
                    }
                }
                let name = path.last().copied().unwrap_or("");
                for inner in open + 1..end {
                    if let Some(used) = word(tokens, inner)
                        && START_UP_ATTRIBUTES.contains(&used)
                    {
                        refuse(
                            found,
                            file,
                            tokens,
                            inner,
                            format!("a start-up attribute: {used}"),
                        );
                    }
                }
                if path.first() == Some(&"cfg_attr")
                    || (name == "test" && path.len() > 1)
                    || !ALLOWED_ATTRIBUTES.contains(&name)
                {
                    refuse(
                        found,
                        file,
                        tokens,
                        open,
                        format!("an attribute the check does not know: {}", path.join("::")),
                    );
                }
                if name == "link_name"
                    && let Some(linked) = (open + 1..end).find_map(|inner| literal(tokens, inner))
                    && (SEND_WORDS.contains(&linked)
                        || SYS_WORDS.contains(&linked)
                        || READ_WORDS.contains(&linked)
                        || linked == plain_send_word()
                        || commands.iter().any(|command| command == linked))
                {
                    // The name that a foreign declaration links to, written as a string.
                    refuse(found, file, tokens, at, format!("a link name: {linked}"));
                }
            }
            Kind::Word(name) => {
                let bang = punct(tokens, at + 1) == Some('!');
                if name == "macro_rules" && bang {
                    refuse(found, file, tokens, at, "macro_rules!".to_owned());
                }
                let opens = matches!(punct(tokens, at + 2), Some('(' | '[' | '{'));
                if bang && opens && depth == 0 {
                    refuse(
                        found,
                        file,
                        tokens,
                        at,
                        format!("a macro outside every function: {name}!"),
                    );
                }
                if bang
                    && ["include", "include_str", "include_bytes"].contains(&name.as_str())
                    && let Some(relative) = literal(tokens, at + 3)
                {
                    reference(file, relative, tokens[at].line, found);
                }
                if name == "mod"
                    && let Some(module) = word(tokens, at + 1)
                    && punct(tokens, at + 2) == Some('{')
                {
                    // The file a module declaration inside a module names depends on the
                    // enclosing module's path, which this check does not follow.
                    refuse(
                        found,
                        file,
                        tokens,
                        at,
                        format!("an inline module: {module}"),
                    );
                }
                if name == "mod"
                    && let Some(module) = word(tokens, at + 1)
                    && punct(tokens, at + 2) == Some(';')
                    && depth > 0
                {
                    refuse(
                        found,
                        file,
                        tokens,
                        at,
                        format!("a module inside a block: {module}"),
                    );
                }
            }
            Kind::Punct(_) => {}
        }
    }
}

/// The files that the module declarations of `file` name, from its parse: the literal of a `path`
/// attribute, or `name.rs` beside `file` for a plain module. A form that the parse can not place (a
/// module in tokens that are not parsed, a `path` attribute that stands on no module) is refused as
/// it is, since the file it names can not be told.
fn declared_files(file: &str, reading: &source_scan::Reading, found: &mut Vec<Found>) {
    for refusal in &reading.refusals {
        found.push(Found {
            file: file.to_owned(),
            line: 0,
            word: format!("{NOT_PLACED}: {refusal}"),
        });
    }
    for declaration in &reading.modules {
        let relative = declaration
            .path
            .clone()
            .unwrap_or_else(|| format!("{}.rs", declaration.name));
        reference(file, &relative, declaration.line, found);
    }
}

/// Refuses a file that `file` names and that is not in the list.
fn reference(file: &str, relative: &str, line: usize, found: &mut Vec<Found>) {
    let named = resolved(file, relative);
    if !RECORDER_FILES.contains(&named.as_str()) {
        found.push(Found {
            file: file.to_owned(),
            line,
            word: format!("a file that is not in the list: {named}"),
        });
    }
}

/// What the check refuses in the given texts, as the words it names for each: the same scan that
/// [`text_guard`] makes, so that a case can show each refusal on a sample.
pub fn refused_words(texts: &[(&str, &str)]) -> Vec<String> {
    scan_recorder(texts)
        .into_iter()
        .map(|found| found.word)
        .collect()
}

/// Everything the check refuses in the recorder program's texts, given as pairs of a file's path
/// from the crate's root and its text.
fn scan_recorder(texts: &[(&str, &str)]) -> Vec<Found> {
    let mut found = Vec::new();
    for (file, text) in texts {
        let tokens = match source_scan::read_tokens(text) {
            Ok(tokens) => tokens,
            Err(reason) => {
                // A text that cannot be read is refused, never skipped.
                found.push(Found {
                    file: (*file).to_owned(),
                    line: 0,
                    word: reason.to_owned(),
                });
                continue;
            }
        };
        rule_words(file, &tokens, &mut found);
        recorder_words(file, &tokens, &mut found);
        unreadable_forms(file, &tokens, &mut found);
        // The tokens keep every rule above whether the text parses or not; a text that lexes and
        // does not parse is one more refusal, and its declarations are not read.
        match source_scan::read_file(text) {
            Ok(reading) => declared_files(file, &reading, &mut found),
            Err(reason) => found.push(Found {
                file: (*file).to_owned(),
                line: 0,
                word: reason,
            }),
        }
    }
    for (index, (file, _)) in texts.iter().enumerate() {
        if !RECORDER_FILES.contains(file) {
            found.push(Found {
                file: (*file).to_owned(),
                line: 0,
                word: "a text that is not in the list".to_owned(),
            });
        }
        if texts[..index].iter().any(|(earlier, _)| earlier == file) {
            found.push(Found {
                file: (*file).to_owned(),
                line: 0,
                word: "a text given twice".to_owned(),
            });
        }
    }
    for listed in RECORDER_FILES {
        if !texts.iter().any(|(file, _)| *file == listed) {
            found.push(Found {
                file: listed.to_owned(),
                line: 0,
                word: "a file of the list that the program did not give".to_owned(),
            });
        }
    }
    found
}

/// Checks the texts of the program `program` once for the whole run, and fails every call, the
/// first and every later one, when they hold a refused thing.
pub fn text_guard(program: &str, texts: &[(&str, &str)]) {
    static RESULT: OnceLock<Result<(), String>> = OnceLock::new();
    let result = RESULT.get_or_init(|| {
        let found = scan_recorder(texts);
        match found.first() {
            None => Ok(()),
            Some(first) => Err(format!(
                "the text of {program} holds {} refused things: {}:{}: {}",
                found.len(),
                first.file,
                first.line,
                first.word
            )),
        }
    });
    if let Err(message) = result {
        panic!("{message}");
    }
}
