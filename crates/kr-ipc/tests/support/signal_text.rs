//! The text check of the door's recorder program.
//!
//! The recorder program (`tests/signal_door.rs`) hands the door closures that record a call and
//! send nothing. That claim holds only while the program's own text can not send: it names no send
//! of the platform, no read of the caller's numbers, and no way to make a test that this check
//! does not see. This file reads the text of the program and of the files it includes, and the
//! program calls [`text_guard`] first in every test body, so a text that holds a refused thing
//! fails every case at once.
//!
//! The check is lexical. It splits a source into words, punctuation and literals, drops comments
//! and whitespace, and keeps the contents of a literal only for the checks that read inside a
//! string. A raw identifier (`r#name`) is read as the word `name`. It refuses the forms named in
//! this file, and a form that it cannot read where it looks for one.
//!
//! The limits, in one list. A text that holds one of these passes the check, so the proof that the
//! program sends nothing is this check, the recorder closures and a person's read of the three
//! files, and not the check alone:
//!
//! - a name built from parts at run time (a program's own `.concat()` of two literals);
//! - a computed `include!`, a call through a function pointer, a macro that a dependency defines
//!   or a derive that a dependency defines (the check allows `derive` at every depth, and finds a
//!   macro outside a function by the depth of braces, not by the function it stands in);
//! - a command word that the shell itself assembles inside a string: a quote, a backslash or a
//!   glob inside the word (`k''ill`, `k\ill`, `/bin/ki?l`), or a variable;
//! - an escape inside a character literal;
//! - a module or item of the text that is itself named `libc` or `signal`, which then stands for
//!   the library's;
//! - a kernel path that no listed word names: a trace request that sends a stop (`ptrace`), and an
//!   owner of a descriptor that is later sent an input signal (`fcntl` with `F_SETOWN`);
//! - a send function that no list holds. The send words come from a read of the declarations of
//!   the locked libraries (libc 0.2.189 for every platform it declares, rustix 1.1.6 and tokio
//!   1.53.3), by the names that hold the plain send word, `sigqueue`, `raise`, `send_signal` or
//!   `sigsend`. A later version of a library, or another library, can declare one that the
//!   lists do not hold;
//! - a function that the check allows on purpose because it signals only the caller or sends no
//!   signal itself: `abort`, `alarm`, `setitimer` and `pthread_cancel`;
//! - a bare call of the plain send word, which names an item of the text itself: the check refuses
//!   to import the word, a glob and a foreign declaration (`extern`), so no bare name stands for
//!   the library's.

use std::sync::OnceLock;

/// The files of the recorder program, by their path from the crate's root: the program, and the
/// two files it includes. A file the program names that is not here, and a file here that the
/// program does not hand to the guard, are refused.
pub const RECORDER_FILES: [&str; 3] = [
    "tests/signal_door.rs",
    "tests/support/signal_text.rs",
    "tests/support/container_facts_door.rs",
];

/// Whole identifiers that send a signal by a number, by a handle or to the caller, or name a send
/// of the platform or the end function of a child, and the held send of the identity module. The
/// names come from the declarations of the locked libraries; the header lists what that read
/// does not reach.
pub const SEND_WORDS: [&str; 25] = [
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
pub const ALLOWED_ATTRIBUTES: [&str; 7] =
    ["test", "ignore", "cfg", "allow", "expect", "derive", "path"];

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

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Word(String),
    Punct(char),
    /// A literal, with its contents, and what a string that is not raw hides in them, if it hides
    /// a word that the text does not show: a `\x` or `\u` escape, or a backslash at the end of a line.
    Literal(String, Option<&'static str>),
}

/// What the contents of a string literal, as written, can hide: a `\x` or `\u` escape makes a
/// character that the text does not show, and a backslash at the end of a line joins the line with
/// the next, so that a word can be split across the two.
fn hidden_in(contents: &str) -> Option<&'static str> {
    let mut chars = contents.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            continue;
        }
        match chars.next() {
            Some('x' | 'u') => return Some("a numeric escape in a string"),
            Some('\n' | '\r') => return Some("a line join in a string"),
            _ => {}
        }
    }
    None
}

struct Token {
    kind: Kind,
    line: usize,
}

/// One refused thing: the file, the line and what was found.
#[derive(Debug)]
struct Found {
    file: String,
    line: usize,
    word: String,
}

/// Splits a source into tokens, dropping comments and whitespace.
fn lex(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut at = 0;
    let mut line = 1;
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        if c == '\n' {
            line += 1;
            at += 1;
        } else if c.is_whitespace() {
            at += 1;
        } else if c == '/' && next == Some('/') {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 0;
            while at < chars.len() {
                if chars[at] == '/' && chars.get(at + 1) == Some(&'*') {
                    depth += 1;
                    at += 2;
                } else if chars[at] == '*' && chars.get(at + 1) == Some(&'/') {
                    depth -= 1;
                    at += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if chars[at] == '\n' {
                        line += 1;
                    }
                    at += 1;
                }
            }
        } else if c == '"' {
            let (begun, started) = (at + 1, line);
            at = past_string(&chars, begun, &mut line);
            let contents: String = chars[begun..at.saturating_sub(1).max(begun)]
                .iter()
                .collect();
            let hidden = hidden_in(&contents);
            tokens.push(Token {
                kind: Kind::Literal(contents, hidden),
                line: started,
            });
        } else if c == '\'' {
            if next == Some('\\') {
                at += 2;
                while at < chars.len() && chars[at] != '\'' {
                    at += 1;
                }
                at += 1;
                tokens.push(Token {
                    kind: Kind::Literal(String::new(), None),
                    line,
                });
            } else if chars.get(at + 2) == Some(&'\'') {
                at += 3;
                tokens.push(Token {
                    kind: Kind::Literal(String::new(), None),
                    line,
                });
            } else {
                tokens.push(Token {
                    kind: Kind::Punct('\''),
                    line,
                });
                at += 1;
            }
        } else if c.is_alphabetic() || c == '_' {
            let begun = at;
            while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                at += 1;
            }
            let word: String = chars[begun..at].iter().collect();
            let hashes = chars[at..].iter().take_while(|&&c| c == '#').count();
            if (word == "r" || word == "br") && chars.get(at + hashes) == Some(&'"') {
                let (begun, started) = (at + hashes + 1, line);
                at = past_raw_string(&chars, begun, hashes, &mut line);
                let contents = chars[begun..at.saturating_sub(1 + hashes).max(begun)]
                    .iter()
                    .collect();
                tokens.push(Token {
                    kind: Kind::Literal(contents, None),
                    line: started,
                });
            } else if word == "r"
                && hashes == 1
                && chars
                    .get(at + 1)
                    .is_some_and(|next| next.is_alphabetic() || *next == '_')
            {
                // A raw identifier is the word that follows its `r#`.
                at += 1;
                let named = at;
                while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                    at += 1;
                }
                tokens.push(Token {
                    kind: Kind::Word(chars[named..at].iter().collect()),
                    line,
                });
            } else {
                tokens.push(Token {
                    kind: Kind::Word(word),
                    line,
                });
            }
        } else {
            tokens.push(Token {
                kind: Kind::Punct(c),
                line,
            });
            at += 1;
        }
    }
    tokens
}

/// Where a string literal whose contents begin at `at` ends.
fn past_string(chars: &[char], mut at: usize, line: &mut usize) -> usize {
    while at < chars.len() {
        match chars[at] {
            '\\' => {
                if chars.get(at + 1) == Some(&'\n') {
                    *line += 1;
                }
                at += 2;
            }
            '"' => return at + 1,
            c => {
                if c == '\n' {
                    *line += 1;
                }
                at += 1;
            }
        }
    }
    at
}

/// Where a raw string literal with `hashes` marks whose contents begin at `at` ends.
fn past_raw_string(chars: &[char], mut at: usize, hashes: usize, line: &mut usize) -> usize {
    while at < chars.len() {
        if chars[at] == '"' && chars[at + 1..].iter().take_while(|&&c| c == '#').count() >= hashes {
            return at + 1 + hashes;
        }
        if chars[at] == '\n' {
            *line += 1;
        }
        at += 1;
    }
    at
}

fn word(tokens: &[Token], at: usize) -> Option<&str> {
    match tokens.get(at) {
        Some(Token {
            kind: Kind::Word(word),
            ..
        }) => Some(word),
        _ => None,
    }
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
    match tokens.get(at) {
        Some(Token {
            kind: Kind::Literal(text, _),
            ..
        }) => Some(text),
        _ => None,
    }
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
        // the runtime module of rustix has). The plain send word has its own rules below, since
        // other crates define items of that name.
        if name != plain && commands.iter().any(|command| command == name) {
            refuse(
                found,
                file,
                tokens,
                at,
                format!("a command word as a name: {name}"),
            );
        }
        if (name == "libc" || name == "signal") && run(tokens, at, &[name, &plain]) {
            refuse(found, file, tokens, at, format!("{name}::{plain}"));
        }
        if name == "use" {
            // Every `use` is read to its `;`: the plain send word may not be brought in by name
            // from any path, no name may be brought in under another name (`as _` brings a trait
            // in and names nothing), and no module may be brought in whole by a glob.
            let mut next = at + 1;
            while next < tokens.len() && punct(tokens, next) != Some(';') {
                if word(tokens, next) == Some(plain.as_str()) {
                    refuse(found, file, tokens, next, format!("use with {plain}"));
                }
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
        if name == plain
            && punct(tokens, at + 1) == Some('(')
            && at > 0
            && punct(tokens, at - 1) == Some('.')
        {
            refuse(found, file, tokens, at, format!("a method named {plain}"));
        }
        if name == plain
            && at >= 2
            && punct(tokens, at - 1) == Some(':')
            && punct(tokens, at - 2) == Some(':')
        {
            // A path that ends in the plain send word, called or not: the end function of a child
            // (`Child::<word>(child)`), a function item passed on, or any other path.
            refuse(found, file, tokens, at, format!("a path ending in {plain}"));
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
    let mut path_named = false;
    for at in 0..tokens.len() {
        match &tokens[at].kind {
            Kind::Punct('{') => depth += 1,
            Kind::Punct('}') => depth = depth.saturating_sub(1),
            Kind::Literal(text, hidden) => {
                if let Some(what) = hidden {
                    refuse(found, file, tokens, at, (*what).to_owned());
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
                if name == "path"
                    && let Some(relative) = (open + 1..end).find_map(|inner| literal(tokens, inner))
                {
                    path_named = true;
                    reference(file, relative, tokens[open].line, found);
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
                    && punct(tokens, at + 2) == Some(';')
                {
                    if !path_named {
                        reference(file, &format!("{module}.rs"), tokens[at].line, found);
                    }
                    path_named = false;
                }
            }
            Kind::Punct(_) => {}
        }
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
        let tokens = lex(text);
        rule_words(file, &tokens, &mut found);
        recorder_words(file, &tokens, &mut found);
        unreadable_forms(file, &tokens, &mut found);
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
