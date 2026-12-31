// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The words of a notification and what its buttons do.

use crate::change::{self, Line};
use crate::hub::{Word, question};
use data_encoding::BASE64;
use flate2::{Compression, write::DeflateEncoder};
use kr_net::{hidden, hides};
use kr_wire::push::{MAX_NOTE, Note, NoteChoice, NoteWhat, Whole};
use kr_wire::{Ask, AskWhat, DetailIs, Machine, Question, Session};
use std::io::Write as _;

/// How many buttons a question gets, the one for typing included: an agent's four choices and
/// something of one's own.
const MOST_BUTTONS: usize = 5;
const TITLE: usize = 100;
/// Of what has finished, so that the word for it still fits: a phone shows 40 characters of what
/// stands before the computer's name.
const SUBJECT: usize = 31;
const BODY: usize = 600;
/// Of what an agent says by itself. All of it stands in the conversation.
const WORDS: usize = 300;
/// Of an agent's answer. An Android phone shows all of it when the notification is opened, an iPhone
/// the first [`KEPT`].
const SAID: usize = 400;
const CHOICE: usize = 40;
/// Of what a choice means.
const DETAIL: usize = 200;
/// A phone cuts a longer one without a word.
const FOLDER: usize = 40;
const CUT: &str = "Only the start is shown";
/// Where all of it is in the notification, and a phone with little room may still cut it.
const MAY_BE_CUT: &str = "The end may be cut off here";
/// More than this never fits in a push, however well it packs.
const MOST_WHOLE: usize = 32 * 1024;
/// What an opened notification shows on a phone that is not wide, with text of the usual size:
/// about this many rows of this many narrow letters (see `width`). The rest is cut off without a
/// word.
const ROWS: usize = 8;
const ACROSS: usize = 32;
/// An iPhone shows and keeps no more of a notification's words than this, as UTF-16 counts them.
const KEPT: usize = 256;
/// The card doesn't draw the title: the notification's own words above it have it, and only their start
/// shows. A longer title than this may be cut there.
const MOST_TITLE: usize = 110;
/// The least of the words that the notification keeps when the card has all of them: with room for the
/// longest title above.
const LEAST: usize = KEPT / 2;

/// The words of a screen that waits for a key, where no card around them says that it does.
pub fn in_words(text: &str) -> &str {
    if text.is_empty() { "Asks in Terminal" } else { text }
}

/// Something waits for a person.
pub fn ask(machine: &Machine, ask: &Ask) -> Note {
    let needs_you = || NoteWhat::NeedsYou { ask: ask.id.clone() };
    let note = |body: String, what, cut_ok| Note {
        machine: machine.id.clone(),
        session: ask.session.clone(),
        at: ask.since,
        title: clip(&format!("{} on {}", ask.app_name, machine.name), TITLE),
        folder: folder_name(&ask.folder, &machine.home),
        body,
        what,
        sent: 0,
        open: None,
        cut_ok,
        whole: None,
    };
    // All of it, for the card, where the notification cuts the words.
    let mut long = None;
    // Where what is shown may not be all of it.
    let mut partly = false;
    // A change inside the session's folder is there to be allowed from the lock screen, also when
    // only its start shows.
    let mut cut_ok = false;
    let (body, mut what) = match &ask.what {
        AskWhat::Permission { title, detail, detail_is, diff, .. } => {
            // Empty lines and characters that don't show are left out of the words below.
            let unread = ask.partly_shown || hidden(title) || hidden(detail);
            partly = unread || detail.chars().count() > BODY;
            // The card draws everything but the title.
            let held = unread || title.chars().count() > MOST_TITLE;
            let allow = NoteWhat::Permission { ask: ask.id.clone() };
            // A change to files says what changes, as far as it fits.
            let body = match diff.as_deref().filter(|_| !ask.changed.is_empty()) {
                Some(diff) => {
                    let room = |body: &str| fits(&note(body.to_owned(), allow.clone(), true));
                    let (body, shows) =
                        changes(machine, ask, title, detail, *detail_is, diff, room);
                    // Whichever folder it is in, a change is allowed only where the files and
                    // how much changes are on the screen. One that has to be seen needs all of it.
                    let unseen = ask.changed.ends_with(change::UNSHOWN) || loses(diff);
                    partly |=
                        shows == Shows::Nothing || ask.see_first && (shows != Shows::All || unseen);
                    // One that is shown whole here may not be whole on a phone with larger text,
                    // and nothing there would say so: the phone then wants all of it.
                    cut_ok = !ask.see_first && !partly && shows == Shows::Start;
                    if shows != Shows::All {
                        let held = held || ask.see_first && unseen;
                        long = Some(whole_change(
                            machine, ask, title, detail, *detail_is, diff, !held,
                        ));
                    }
                    body
                }
                // Anything else is allowed only where all of it is on the screen, and one that has
                // to be seen and has nothing to show is not seen here.
                None => {
                    let body = permission(title, detail);
                    partly |= ask.see_first || !on_screen(&body);
                    if !on_screen(&body) {
                        let held = held || ask.see_first;
                        long = Some(Whole {
                            folder: at_home(&ask.folder, &machine.home),
                            title: wants(title),
                            text: each_line(detail),
                            allow: !held,
                            ..Whole::default()
                        });
                    }
                    body
                }
            };
            (body, allow)
        }
        AskWhat::Question { questions } => match questions.as_slice() {
            [one] => match choices(one) {
                Some(mut choices) => {
                    let body = one_line(&one.text);
                    if !on_screen(&body) {
                        long = Some(Whole {
                            folder: at_home(&ask.folder, &machine.home),
                            title: format!("{} asks", ask.app_name),
                            text: each_line(&one.text),
                            question: one.id.clone(),
                            choices: choices.clone(),
                            free: one.free,
                            ..Whole::default()
                        });
                        unexplained(&mut choices);
                    }
                    let what = NoteWhat::Question {
                        ask: ask.id.clone(),
                        question: one.id.clone(),
                        choices,
                        free: one.free,
                    };
                    (body, what)
                }
                None => (one_line(&one.text), needs_you()),
            },
            [first, rest @ ..] => {
                (format!("{} (and {} more)", one_line(&first.text), rest.len()), needs_you())
            }
            [] => ("Asks you something".to_owned(), needs_you()),
        },
        AskWhat::InTerminal { text, .. } => (one_line(in_words(text)), needs_you()),
        AskWhat::Unknown => ("Waits for you".to_owned(), needs_you()),
    };
    // Nobody allows or answers what they can't read in full. `bytes` sees to what doesn't fit.
    if partly || body.chars().count() > BODY {
        what = needs_you();
    }
    let mut note = note(body, what, cut_ok);
    note.whole = long.as_ref().and_then(packed);
    if let Some(long) = &mut long
        && !long.question.is_empty()
        && shortened(&Note { sent: u64::MAX, ..note.clone() }).is_none()
    {
        // All of the question matters more than what each choice means.
        unexplained(&mut long.choices);
        note.whole = packed(long);
    }
    note
}

fn unexplained(choices: &mut [NoteChoice]) {
    choices.iter_mut().for_each(|choice| choice.detail.clear());
}

/// All of a change to files, with its lines.
fn whole_change(
    machine: &Machine,
    ask: &Ask,
    title: &str,
    detail: &str,
    is: DetailIs,
    diff: &str,
    allow: bool,
) -> Whole {
    let named = |path: &str| change::named(path, &ask.folder, &machine.home);
    let moved = |line: &str| line.split(" -> ").map(named).collect::<Vec<_>>().join(" → ");
    let lines = change::lines(diff);
    let unsaid = unsaid(&lines, detail);
    Whole {
        folder: at_home(&ask.folder, &machine.home),
        title: wants(title),
        text: if is == DetailIs::Text {
            each_line(detail)
        } else {
            detail.lines().map(moved).map(|names| one_line(&names)).collect::<Vec<_>>().join("\n")
        },
        changed: ask.changed.clone(),
        lines: lines
            .iter()
            .filter_map(|line| match line {
                Line::File(path) => unsaid.then(|| format!("{}:", named(path))),
                Line::Added(text) => Some(format!("+{}", plain(text))),
                Line::Removed(text) => Some(format!("-{}", plain(text))),
            })
            .collect(),
        allow,
        ..Whole::default()
    }
}

/// Whether the lines have to say which file they are in. They don't where the names above them are
/// of one file, and of that one.
fn unsaid(lines: &[Line], detail: &str) -> bool {
    let mut files = lines.iter().filter_map(|line| match line {
        Line::File(path) => Some(*path),
        _ => None,
    });
    let (first, more) = (files.next(), files.next().is_some());
    more || first.is_some_and(|file| !detail.lines().any(|line| line.contains(file)))
}

/// The folder's own name, and nothing for the home folder.
fn folder_name(folder: &str, home: &str) -> String {
    let parts = |path: &str| path.trim_end_matches(['/', '\\']).to_owned();
    if parts(folder) == parts(home) {
        return String::new();
    }
    clip(&plain(parts(folder).rsplit(['/', '\\']).next().unwrap_or_default()), FOLDER)
}

/// The folder as its owner writes it.
fn at_home(folder: &str, home: &str) -> String {
    match folder.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with(['/', '\\'])) => {
            format!("~{rest}")
        }
        _ => folder.to_owned(),
    }
}

/// The lines as they are, each with nothing in it that hides.
fn each_line(text: &str) -> String {
    let lines: Vec<String> = text.split('\n').map(plain).collect();
    lines.join("\n").trim_end().to_owned()
}

/// [`Note::whole`] of this, or nothing where it is too much to try.
fn packed(whole: &Whole) -> Option<String> {
    let json = serde_json::to_vec(whole).expect("wire types always serialise");
    if json.len() > MOST_WHOLE {
        return None;
    }
    let mut out = DeflateEncoder::new(Vec::new(), Compression::best());
    out.write_all(&json).ok()?;
    Some(BASE64.encode(&out.finish().ok()?))
}

/// Whether all of these words are on the screen where a notification is opened.
fn on_screen(body: &str) -> bool {
    body.split('\n').map(rows).sum::<usize>() <= ROWS && body.encode_utf16().count() <= KEPT
}

/// How many narrow letters this one is as wide as, at most. A guess on the wide side only takes
/// Allow from a lock screen; one on the narrow side would offer it for words that are cut off.
fn width(c: char) -> usize {
    match c {
        'A'..='Z' | 'm' | 'w' | '@' | '%' | '&' => 2,
        c if c.is_ascii() => 1,
        // Accented, Greek and Cyrillic letters, common punctuation and signs, Chinese, Japanese,
        // Korean and emoji.
        '\u{a1}'..='\u{58f}'
        | '\u{2010}'..='\u{2027}'
        | '\u{2030}'..='\u{27bf}'
        | '\u{2e80}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ff60}'
        | '\u{1f000}'..='\u{1faff}' => 2,
        // There are letters as wide as six of the narrow ones.
        _ => 6,
    }
}

fn wide(words: &str) -> usize {
    words.chars().map(width).sum()
}

/// The rows that a line takes, wrapped word by word as a phone wraps it.
fn rows(line: &str) -> usize {
    let (mut rows, mut filled) = (1, 0);
    for (number, word) in line.split(' ').enumerate() {
        let wide = wide(word);
        let gap = usize::from(number > 0);
        if filled > 0 && filled + gap + wide > ACROSS {
            rows += 1;
            filled = wide;
        } else {
            filled += gap + wide;
        }
        while filled > ACROSS {
            rows += 1;
            filled -= ACROSS;
        }
    }
    rows
}

/// Whether a note goes out as it is, buttons and all: the words can all be read, and it fits in a
/// push also with the time on it.
fn fits(note: &Note) -> bool {
    let stamped = Note { sent: u64::MAX, ..note.clone() };
    let json = serde_json::to_vec(&stamped).expect("wire types always serialise");
    note.body.chars().count() <= BODY && json.len() <= MAX_NOTE
}

/// Whether the lines of a change can't be read for all of it: none comes or goes, or one holds
/// what a notification doesn't show, such as spaces at its end.
fn loses(diff: &str) -> bool {
    let lines = change::lines(diff);
    let mut changed = lines.iter().filter_map(|line| match line {
        Line::Added(text) | Line::Removed(text) => Some(*text),
        Line::File(_) => None,
    });
    let unseen = |c: char| c != '\t' && c.is_control();
    changed.clone().next().is_none()
        || changed.any(|text| text.trim_end() != text || hidden(text) || text.chars().any(unseen))
}

/// How much of a change is on the screen where its notification is opened.
#[derive(PartialEq, Debug)]
enum Shows {
    All,
    /// The files and how much changes, and that the end is missing or may be.
    Start,
    /// Not even that much.
    Nothing,
}

/// What a change to files says: which files, how much, and as much of the change as fits. Also
/// how much of that is on the screen. Where not all is, the third line says so, above what gets
/// cut.
fn changes(
    machine: &Machine,
    ask: &Ask,
    title: &str,
    detail: &str,
    is: DetailIs,
    diff: &str,
    fits: impl Fn(&str) -> bool,
) -> (String, Shows) {
    let named = |path: &str| change::named(path, &ask.folder, &machine.home);
    let head = if is == DetailIs::Text {
        permission(title, detail)
    } else {
        let moved = |line: &str| line.split(" -> ").map(named).collect::<Vec<_>>().join(" → ");
        // Why it is asked comes after an empty line.
        let (files, why) = detail.split_once("\n\n").unwrap_or((detail, ""));
        let names = files.lines().map(moved).collect::<Vec<_>>().join(", ");
        let why = if why.is_empty() { String::new() } else { format!(". {}", one_line(why)) };
        format!("{}: {}{why}", wants(title), one_line(&names))
    };
    let head = format!("{head}\n{}", ask.changed);
    let lines = change::lines(diff);
    let unsaid = unsaid(&lines, detail);
    let mut shown = lines.iter().filter_map(|line| match line {
        Line::File(path) => unsaid.then(|| format!("{}:", named(path))),
        Line::Added(text) => Some(format!("+{}", plain(text))),
        Line::Removed(text) => Some(format!("-{}", plain(text))),
    });
    let mut whole = head.clone();
    for line in shown.clone() {
        whole.push('\n');
        whole.push_str(&line);
        // No need to go through all of a long change to see that it is too long.
        if whole.len() > 4 * BODY {
            break;
        }
    }
    if fits(&whole) && on_screen(&whole) {
        return (whole, Shows::All);
    }
    let shows = |body: &str| if on_screen(body) { Shows::Start } else { Shows::Nothing };
    let start = format!("{head}\n{MAY_BE_CUT}");
    let all = format!("{start}{}", &whole[head.len()..]);
    if fits(&all) {
        return (all, shows(&start));
    }
    let mut body = format!("{head}\n{CUT}");
    let shows = shows(&body);
    for line in shown.by_ref() {
        let next = format!("{body}\n{line}");
        if fits(&next) {
            body = next;
            continue;
        }
        // As much of this line as there is room for, if that says anything.
        let part = (10..line.chars().count().min(BODY))
            .rev()
            .map(|most| format!("{body}\n{}", clip(&line, most)))
            .find(|part| fits(part));
        body = part.unwrap_or(body);
        break;
    }
    (body, shows)
}

/// A line of a change with nothing in it that hides, or that turns the text around.
fn plain(line: &str) -> String {
    let shown = line.replace('\t', "  ");
    let shown = shown.chars().filter(|c| !hides(*c));
    let shown: String = shown.map(|c| if c.is_control() { ' ' } else { c }).collect();
    shown.trim_end().to_owned()
}

/// "Wants to run a command: npm install" from "Run a command" and "npm install".
fn permission(title: &str, detail: &str) -> String {
    match one_line(detail).as_str() {
        "" => wants(title),
        detail => format!("{}: {detail}", wants(title)),
    }
}

/// What the agent would do, said as its asking: the title alone reads as an order to whoever looks
/// at the phone. One that is a question already stays as it is.
fn wants(title: &str) -> String {
    let mut letters = title.chars();
    match letters.next() {
        Some(first) if !title.ends_with('?') => {
            format!("Wants to {}{}", first.to_lowercase(), letters.as_str())
        }
        _ => title.to_owned(),
    }
}

/// Everything on one line, with the line breaks marked, so that nothing hides below empty lines or
/// behind characters that don't show or that turn the text around.
fn one_line(text: &str) -> String {
    let lines = text.split(['\n', '\r']).map(|line| {
        let shown = line.chars().filter(|c| !hides(*c));
        // Spaces inside stay as they are: `cat 'a  b'` reads another file than `cat 'a b'`.
        let spaced: String = shown.map(|c| if c.is_control() { ' ' } else { c }).collect();
        spaced.trim().to_owned()
    });
    lines.filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ⏎ ")
}

/// The buttons of one question, if buttons and a line of text can answer it.
fn choices(question: &Question) -> Option<Vec<NoteChoice>> {
    let buttons = question.choices.len() + usize::from(question.free);
    if question.many || question.secret || buttons == 0 || buttons > MOST_BUTTONS {
        return None;
    }
    let mut names: Vec<NoteChoice> = Vec::new();
    for choice in &question.choices {
        let name = one_line(&choice.name);
        // A name that a button would cut, or show as something else, is read in the app. So are two
        // that read the same, which a button can't tell apart.
        if wide(&name) > CHOICE
            || hidden(&choice.name)
            || names.iter().any(|other| other.name == name)
        {
            return None;
        }
        let detail = clip(&one_line(&choice.detail), DETAIL);
        names.push(NoteChoice { id: choice.id.clone(), name, detail });
    }
    Some(names)
}

/// An agent's long turn is over. `reply` is its last answer, in Markdown.
pub fn finished(machine: &Machine, session: &Session, reply: &str, at: u64, failed: bool) -> Note {
    let (body, asks) = match session.line.trim() {
        "" if failed => ("Stopped with an error".to_owned(), false),
        "" => (at_home(&session.folder, &machine.home), false),
        line => said(line, reply),
    };
    let how = if failed {
        "stopped"
    } else if asks {
        "asks"
    } else {
        "finished"
    };
    Note {
        machine: machine.id.clone(),
        session: session.id.clone(),
        at,
        title: format!("{} {how} on {}", clip(&session.title, SUBJECT), machine.name),
        folder: folder_name(&session.folder, &machine.home),
        body,
        what: NoteWhat::Finished,
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
    }
}

/// Words that an agent has for the person.
pub fn word(machine: &Machine, word: &Word, folder: &str) -> Note {
    Note {
        machine: machine.id.clone(),
        session: word.session.clone(),
        at: word.at,
        title: clip(&format!("{} on {}", word.app_name, machine.name), TITLE),
        folder: folder_name(folder, &machine.home),
        body: clip(&each_line(&word.text), WORDS),
        // Every app shows it, with no button and nothing to answer.
        what: NoteWhat::Finished,
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
    }
}

/// The start of an answer, and whether it asks something at its end. Then that comes first: a locked
/// phone shows only a few lines. `line` is what the list of sessions says, the question or the first
/// words.
fn said(line: &str, reply: &str) -> (String, bool) {
    const MARKS: [char; 5] = ['-', '*', '+', ' ', '\n'];
    let words = reply.lines().map(unmarked).filter(|line| !line.is_empty());
    let words = words.collect::<Vec<_>>().join("\n");
    // As the list has it. What stands somewhere in it stands at the same place in the words.
    let flat = words.replace('\n', " ");
    let short = spaced(line.trim_matches('…'));
    let first = flat.trim_start_matches(MARKS).starts_with(&short);
    let Some(listed) = (if first { Some(0) } else { flat.rfind(&short) }) else {
        // The answer is on its way here still, and this is something that was said before it.
        return (line.to_owned(), question::at_the_end(line).is_some());
    };
    // Whole, as the list cuts a long one. Behind one that only the list knows, more was said.
    let whole = question::at_the_end(reply).and_then(|asked| flat.rfind(&unmarked(&asked)));
    let cut = line.starts_with('…').then(|| words[..listed].rfind('\n').map_or(0, |end| end + 1));
    let (before, asked) = words.split_at(whole.or(cut).unwrap_or(listed));
    let before = before.trim_end_matches(MARKS);
    if before.is_empty() {
        // A title like "What is new?" asks nobody.
        let asks = !reply.trim_start().starts_with('#') && question::at_the_end(line).is_some();
        return (clip(&words, SAID), whole.is_some() || !first || asks);
    }
    (clip(&format!("{asked}\n{before}"), SAID), true)
}

fn spaced(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A line of Markdown as it reads: a link or a picture is its text. Nothing is left of one that only
/// draws a line or begins some code.
fn unmarked(line: &str) -> String {
    let mut rest = line.trim().trim_start_matches(['#', '>', ' ']);
    if rest.starts_with("```") || rest.chars().all(|c| "-*_=|: ".contains(c)) {
        return String::new();
    }
    let mut out = String::new();
    while let Some(open) = rest.find('[') {
        let inside = &rest[open + 1..];
        let end = inside.find(['[', ']']).unwrap_or(inside.len());
        let Some(address) = inside[end..].strip_prefix("](") else {
            out.push_str(&rest[..=open]);
            rest = inside;
            continue;
        };
        let Some((_, behind)) = address.split_once(')') else { break };
        out.push_str(rest[..open].trim_end_matches('!'));
        out.push_str(&inside[..end]);
        rest = behind;
    }
    out.push_str(rest);
    spaced(&plain(&out.replace("**", "").replace('`', "")))
}

/// Another phone was paired with this machine.
pub fn paired(machine: &Machine, phone: &str, name: &str, at: u64) -> Note {
    Note {
        machine: machine.id.clone(),
        session: String::new(),
        at,
        title: machine.name.clone(),
        folder: String::new(),
        body: format!("{name} was just paired. Not your phone? Remove it."),
        what: NoteWhat::Paired { phone: phone.to_owned(), name: name.to_owned() },
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
    }
}

/// Somebody brought a pairing code that another phone had used.
pub fn code_used(machine: &Machine, at: u64) -> Note {
    Note {
        machine: machine.id.clone(),
        session: String::new(),
        at,
        title: machine.name.clone(),
        folder: String::new(),
        body: "Somebody tried a pairing code that was used already. Check who can get \
            in."
        .to_owned(),
        what: NoteWhat::CodeUsed,
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
    }
}

/// The account removed a phone, and this machine with it.
pub fn removed(machine: &Machine, name: &str, at: u64) -> Note {
    Note {
        machine: machine.id.clone(),
        session: String::new(),
        at,
        title: machine.name.clone(),
        folder: String::new(),
        body: format!("{name} was removed from your account, so it can't get in any more."),
        what: NoteWhat::Removed { name: name.to_owned() },
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
    }
}

/// The ask of `shown` is over, so its notification goes.
pub fn over(shown: &Note, ask: &str) -> Note {
    let what = NoteWhat::Over { ask: ask.to_owned() };
    Note { body: String::new(), what, whole: None, ..shown.clone() }
}

/// The same for an ask of which nothing but its id is left.
pub fn gone(machine: &Machine, ask: &str, at: u64) -> Note {
    Note {
        machine: machine.id.clone(),
        session: String::new(),
        at,
        title: machine.name.clone(),
        folder: String::new(),
        body: String::new(),
        what: NoteWhat::Over { ask: ask.to_owned() },
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
    }
}

/// The note as it is sealed, cut to what a push can carry. The list of what waits goes first: the
/// words matter more. Then what each choice means, and then the buttons, so that no words are cut
/// under them.
pub fn bytes(note: &Note) -> Vec<u8> {
    let mut note = note.clone();
    note.title = clip(&note.title, TITLE);
    note.body = clip(&note.body, BODY);
    let mut room = BODY;
    let mut list = None;
    loop {
        let json = serde_json::to_vec(&note).expect("wire types always serialise");
        if json.len() <= MAX_NOTE || room == 0 {
            return json;
        }
        if let Some(open) = note.open.take() {
            list = Some(open);
            continue;
        }
        // The card has all the words, so the notification needs only as much of their start as fits.
        if note.whole.is_some() {
            if let Some(json) = shortened(&note) {
                return json;
            }
            // Without them there is room for the list again.
            note.whole = None;
            note.open = list.take();
            continue;
        }
        if let NoteWhat::Question { choices, .. } = &mut note.what
            && choices.iter().any(|choice| !choice.detail.is_empty())
        {
            unexplained(choices);
            note.open = list.take();
            continue;
        }
        if let NoteWhat::Permission { ask } | NoteWhat::Question { ask, .. } = &note.what {
            note.what = NoteWhat::NeedsYou { ask: ask.clone() };
            continue;
        }
        room /= 2;
        note.body = clip(&note.body, room);
    }
}

/// A note with a card, its words cut to what still fits beside that. A change that may be allowed when
/// only its start shows keeps the lines that a phone asks to see for that.
fn shortened(note: &Note) -> Option<Vec<u8>> {
    let head =
        note.body.split_inclusive('\n').take(3).map(|line| line.chars().count()).sum::<usize>();
    let least = if note.cut_ok { head + 1 } else { LEAST };
    let mut short = note.clone();
    // Nobody answers a question that is cut. The card has its answers.
    if let NoteWhat::Question { ask, .. } = &note.what {
        short.what = NoteWhat::NeedsYou { ask: ask.clone() };
    }
    (least..=note.body.chars().count().max(least)).rev().find_map(|most| {
        short.body = clip(&note.body, most);
        let json = serde_json::to_vec(&short).expect("wire types always serialise");
        (json.len() <= MAX_NOTE).then_some(json)
    })
}

fn clip(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(most.saturating_sub(1)).collect();
    if most > 0 {
        cut.push('…');
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::{Choice, Os, SessionKind, SessionState, TermSize};

    fn machine() -> Machine {
        Machine {
            id: "a".repeat(64),
            name: "Studio Mac".into(),
            os: Os::Mac,
            system: "macOS 27.2".into(),
            version: "0.1.0".into(),
            home: "/Users/riley".into(),
            can_show_windows: true,
            updating: false,
            settings: Default::default(),
        }
    }

    fn waiting(what: AskWhat) -> Ask {
        Ask {
            id: "ask-1".into(),
            session: "s1".into(),
            app: "claude".into(),
            app_name: "Claude Code".into(),
            folder: "/tmp".into(),
            since: 5,
            what,
            partly_shown: false,
            see_first: false,
            changed: String::new(),
        }
    }

    fn question(choices: usize, many: bool, free: bool) -> Question {
        let choice = |n: usize| Choice {
            id: n.to_string(),
            name: format!("Choice {n}"),
            detail: String::new(),
        };
        Question {
            id: "q".into(),
            text: "Which database?".into(),
            choices: (0..choices).map(choice).collect(),
            many,
            free,
            secret: false,
        }
    }

    fn run(detail: &str) -> AskWhat {
        AskWhat::Permission {
            title: "Run a command".into(),
            detail: detail.into(),
            detail_is: DetailIs::Command,
            why: None,
            diff: None,
            always: Vec::new(),
        }
    }

    #[test]
    fn a_permission_says_what_it_wants_to_do() {
        let note = ask(&machine(), &waiting(run("npm install")));
        assert_eq!(note.title, "Claude Code on Studio Mac");
        assert_eq!(note.body, "Wants to run a command: npm install");
        assert_eq!(note.what, NoteWhat::Permission { ask: "ask-1".into() });
    }

    #[test]
    fn nothing_hides_in_a_command() {
        let command = "echo ok\n\n\n\n  cat\t'a  b' \u{202e}| sh\r\n";
        let note = ask(&machine(), &waiting(run(command)));
        assert_eq!(note.body, "Wants to run a command: echo ok ⏎ cat 'a  b' | sh");
        // Something was left out, so it is not all there to allow.
        assert_eq!(note.what, NoteWhat::NeedsYou { ask: "ask-1".into() });
    }

    #[test]
    fn empty_lines_do_not_hide_that_a_command_is_long() {
        let command = format!("ls{}rm -r x", "\n".repeat(700));
        let note = ask(&machine(), &waiting(run(&command)));
        assert_eq!(note.what, NoteWhat::NeedsYou { ask: "ask-1".into() });
    }

    #[test]
    fn a_call_to_another_program_says_which() {
        let what = AskWhat::Permission {
            title: "Use production".into(),
            detail: "deploy {}".into(),
            detail_is: DetailIs::Other,
            why: None,
            diff: None,
            always: Vec::new(),
        };
        assert_eq!(ask(&machine(), &waiting(what)).body, "Wants to use production: deploy {}");
    }

    #[test]
    fn a_command_that_is_cut_off_has_no_allow_button() {
        let note = ask(&machine(), &waiting(run(&"x".repeat(700))));
        assert_eq!(note.what, NoteWhat::NeedsYou { ask: "ask-1".into() });
    }

    #[test]
    fn only_a_question_that_buttons_can_answer_gets_them() {
        let asks = |questions| ask(&machine(), &waiting(AskWhat::Question { questions })).what;
        assert!(matches!(asks(vec![question(4, false, true)]), NoteWhat::Question { .. }));
        assert!(matches!(asks(vec![question(5, false, false)]), NoteWhat::Question { .. }));
        assert!(matches!(asks(vec![question(0, false, true)]), NoteWhat::Question { .. }));
        let mut alike = question(2, false, false);
        alike.choices[1].name = alike.choices[0].name.clone();
        for questions in [
            vec![question(5, false, true)],
            vec![alike],
            vec![question(6, false, false)],
            vec![question(2, true, false)],
            vec![question(0, false, false)],
            vec![question(2, false, false), question(2, false, false)],
        ] {
            assert_eq!(asks(questions), NoteWhat::NeedsYou { ask: "ask-1".into() });
        }
    }

    #[test]
    fn a_notification_names_the_folder_unless_it_is_home() {
        let named = |folder: &str, home: &str| folder_name(folder, home);
        for (folder, name) in [
            ("/Users/riley/website", "website"),
            ("/Users/riley/work/the shop/", "the shop"),
            ("/Users/riley", ""),
            ("/Users/riley/", ""),
            ("/", ""),
            ("/Users/riley/a\u{202e}b", "ab"),
        ] {
            assert_eq!(named(folder, "/Users/riley"), name, "{folder}");
        }
        assert_eq!(named(r"C:\Users\riley\website", r"C:\Users\riley"), "website");
        assert_eq!(named(&format!("/{}", "a".repeat(80)), "/root").chars().count(), FOLDER);
        let asked = Ask { folder: "/Users/riley/website".into(), ..waiting(run("make")) };
        assert_eq!(ask(&machine(), &asked).folder, "website");
    }

    #[test]
    fn each_choice_says_what_it_means_where_there_is_room() {
        let explained = |text: String, detail: &mut dyn FnMut() -> String| {
            let mut one = question(4, false, true);
            one.text = text;
            for choice in &mut one.choices {
                choice.detail = detail();
            }
            ask(&machine(), &waiting(AskWhat::Question { questions: vec![one] }))
        };
        let sent = |mut note: Note| -> Note {
            note.sent = u64::MAX;
            note.open = Some(vec!["0123456789abcdef0123456789abcdef".into(); 2]);
            serde_json::from_slice(&bytes(&note)).unwrap()
        };
        let details = |note: &Note| -> Vec<String> {
            let NoteWhat::Question { choices, .. } = &note.what else { panic!("{note:?}") };
            choices.iter().map(|choice| choice.detail.clone()).collect()
        };
        let note = sent(explained("When?".into(), &mut || "All users\nat once".into()));
        assert_eq!(note.body, "When?");
        assert_eq!(details(&note), ["All users ⏎ at once"; 4]);
        // Without the room, the buttons stay and the list of what waits too.
        let note = sent(explained("When?".into(), &mut || "用".repeat(300)));
        assert_eq!(details(&note), [""; 4]);
        assert!(note.open.is_some());
        // A long question has them on its card, once.
        let long = "Which of these should the service keep its data in? ".repeat(8);
        let note = sent(explained(long.clone(), &mut || "Fast, but not safe".into()));
        let whole = whole_of(&note);
        assert!(whole.text == long.trim_end() && whole.choices[3].detail == "Fast, but not safe");
        // And without them where they would take the card away.
        let mut random = 7_u32;
        let mut words = |many: usize| -> String {
            let next = |_| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                char::from_u32(0x4e00 + (random >> 8) % 3000).unwrap()
            };
            (0..many).map(next).collect()
        };
        let note = sent(explained(words(320), &mut || words(200)));
        assert!(whole_of(&note).choices.iter().all(|choice| choice.detail.is_empty()));
    }

    #[test]
    fn a_long_command_still_fits_in_a_push() {
        let long = "\u{1}é\"".repeat(2000);
        let json = bytes(&ask(&machine(), &waiting(run(&long))));
        assert!(json.len() <= MAX_NOTE, "{}", json.len());
        let note: Note = serde_json::from_slice(&json).unwrap();
        assert!(
            note.body.starts_with("Wants to run a command: ") && note.body.ends_with('…'),
            "{}",
            note.body
        );
    }

    #[test]
    fn words_that_an_iphone_cuts_off_are_not_on_the_screen() {
        // Eight full rows are more words than it keeps.
        let rows = |letters: usize| vec!["a".repeat(letters); ROWS].join("\n");
        assert!(on_screen(&rows(31)));
        assert!(!on_screen(&rows(ACROSS)));
    }

    #[test]
    fn a_command_has_allow_only_where_all_of_it_is_on_the_screen() {
        let asks = |command: &str| ask(&machine(), &waiting(run(command))).what;
        // Eight rows of thirty-two, with the words wrapped as a phone wraps them.
        assert_eq!(asks(&"ab ".repeat(70)), allowed());
        assert_eq!(asks(&"ab ".repeat(90)), needs_you());
        // Fewer letters, in words that each take a row.
        assert_eq!(asks(&"abcdefghijklmnopq ".repeat(9)), needs_you());
        // Wide letters take more places, and the widest ones many.
        assert_eq!(asks(&"😀".repeat(100)), allowed());
        assert_eq!(asks(&"😀".repeat(140)), needs_you());
        assert_eq!(asks(&"W".repeat(140)), needs_you());
        assert_eq!(asks(&"\u{fdfd}".repeat(50)), needs_you());
        // A letter that starts a new line on a phone is one that hides.
        let pushed_down = format!("echo ok{}; rm -rf it", "\u{2028}".repeat(12));
        assert_eq!(asks(&pushed_down), needs_you());
    }

    #[test]
    fn the_longest_choices_fit_a_push_with_their_buttons() {
        let mut long = question(4, false, true);
        long.text = "Which of these should the service keep its data in? ".repeat(10);
        for (n, choice) in long.choices.iter_mut().enumerate() {
            choice.name = format!("{n} {}", "😀".repeat((CHOICE - 2) / 2));
        }
        let mut note = ask(&machine(), &waiting(AskWhat::Question { questions: vec![long] }));
        note.sent = u64::MAX;
        note.open = Some(vec!["0123456789abcdef0123456789abcdef".into(); 8]);
        let sent: Note = serde_json::from_slice(&bytes(&note)).unwrap();
        let NoteWhat::Question { choices, free: true, .. } = sent.what else { panic!("{sent:?}") };
        assert_eq!(choices.len(), 4);
        assert!(choices.iter().all(|choice| wide(&choice.name) == CHOICE));
    }

    /// An ask about a change to files, as the hub hands it on.
    fn edit(detail: &str, diff: &str, see_first: bool) -> Ask {
        let what = AskWhat::Permission {
            title: "Change a file".into(),
            detail: detail.into(),
            detail_is: DetailIs::Paths,
            why: None,
            diff: Some(diff.into()),
            always: Vec::new(),
        };
        let changed = crate::change::size(diff, &Default::default());
        Ask { folder: "/Users/riley/tides".into(), see_first, changed, ..waiting(what) }
    }

    fn allowed() -> NoteWhat {
        NoteWhat::Permission { ask: "ask-1".into() }
    }

    fn needs_you() -> NoteWhat {
        NoteWhat::NeedsYou { ask: "ask-1".into() }
    }

    // These name files as they are on a Mac or Linux computer.
    #[cfg(unix)]
    #[test]
    fn a_change_says_where_and_how_much_and_shows_the_change() {
        let diff = " <ul>\n-\t<li>low</li>\n+\t<li>high</li>\n+\t<li>low</li>\n </ul>\n";
        let note = ask(&machine(), &edit("/Users/riley/tides/web/index.html", diff, false));
        let body = "Wants to change a file: tides/web/index.html\n2 lines added, 1 removed\n\
                    -  <li>low</li>\n+  <li>high</li>\n+  <li>low</li>";
        assert_eq!(note.body, body);
        assert_eq!((note.what, note.cut_ok), (allowed(), false));
    }

    #[cfg(unix)]
    #[test]
    fn a_change_of_several_files_names_each_of_them() {
        let diff = "--- /Users/riley/tides/a.rs\n+++ /Users/riley/tides/a.rs\n@@ -1 +1 @@\n-a\n+b\n\
                    --- /etc/b\n+++ /etc/b\n@@ -0,0 +1 @@\n+c";
        let note = ask(&machine(), &edit("/Users/riley/tides/a.rs\n/etc/b", diff, true));
        let body = "Wants to change a file: tides/a.rs, /etc/b\n2 lines added, 1 removed\n\
                    tides/a.rs:\n-a\n+b\n/etc/b:\n+c";
        assert_eq!(note.body, body);
        assert_eq!((note.what, note.cut_ok), (allowed(), false));
        // Why it is asked is told after them.
        let why = "/Users/riley/tides/a.rs\n\nA hook says: This is in use.";
        let note = ask(&machine(), &edit(why, "+b", false));
        let body = "Wants to change a file: tides/a.rs. A hook says: This is in use.\n\
                    1 line added\n+b";
        assert_eq!(note.body, body);
    }

    #[cfg(unix)]
    #[test]
    fn a_long_change_keeps_allow_inside_the_folder_and_says_that_it_is_cut() {
        let long: String = (1..=200).map(|n| format!("+line {n} of the new page\n")).collect();
        let inside = ask(&machine(), &edit("/Users/riley/tides/index.html", &long, false));
        assert_eq!((inside.what.clone(), inside.cut_ok), (allowed(), true));
        let start = "Wants to change a file: tides/index.html\n200 lines added\nOnly the start is shown\n+line 1 of";
        assert!(inside.body.starts_with(start), "{}", inside.body);
        assert!(inside.body.chars().count() <= BODY);
        // As it goes out, stamped and sealed, it still has its buttons and its last line.
        let mut stamped = inside.clone();
        stamped.sent = u64::MAX;
        stamped.open = Some(vec!["0123456789abcdef0123456789abcdef".into(); 8]);
        let sent: Note = serde_json::from_slice(&bytes(&stamped)).unwrap();
        assert_eq!((sent.what, sent.body), (allowed(), inside.body));
        // The same change to a file that something runs by itself has to be seen.
        let outside = ask(&machine(), &edit("/Users/riley/.zshrc", &long, true));
        assert_eq!((outside.what, outside.cut_ok), (needs_you(), false));
        assert!(outside.body.starts_with("Wants to change a file: ~/.zshrc\n200 lines added\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_change_with_all_its_lines_says_only_that_a_phone_may_cut_it() {
        assert!(wide(MAY_BE_CUT) <= ACROSS);
        let new = "+# Notes\n+\n+- Buy oat milk\n+- Call the dentist about Tuesday\n+- Water it\n";
        let note = ask(&machine(), &edit("/Users/riley/tides/a/longer/path/notes.md", new, false));
        assert!(note.body.contains("\n5 lines added\nThe end may be cut off here\n+# Notes\n"));
        assert!(note.body.ends_with("\n+- Water it"), "{}", note.body);
        assert_eq!((note.what, note.cut_ok), (allowed(), true));
    }

    #[test]
    fn a_finished_turn_says_so_in_its_title() {
        let mut session = Session {
            id: "s".into(),
            title: "Claude Code".into(),
            app: Some("claude".into()),
            front: 1,
            folder: "/Users/riley/tides".into(),
            state: SessionState::Finished { at: 1, failed: false },
            line: "Shall I go on?".into(),
            kind: SessionKind::Agent,
            window: false,
            size: TermSize { cols: 80, rows: 24 },
            started: 0,
            active: 1,
            commands: Vec::new(),
            can_queue: false,
            detail: String::new(),
            password: None,
            takes_files: false,
            dark: None,
        };
        let said = |session: &Session, failed| {
            let note = finished(&machine(), session, "", 1, failed);
            (note.title, note.body)
        };
        let is = |title: &str, body: &str| (title.to_owned(), body.to_owned());
        assert_eq!(said(&session, false), is("Claude Code asks on Studio Mac", "Shall I go on?"));
        let title = "Claude Code finished on Studio Mac";
        session.line = "All done.".into();
        assert_eq!(said(&session, false), is(title, "All done."));
        session.line.clear();
        assert_eq!(said(&session, false), is(title, "~/tides"));
        let title = "Claude Code stopped on Studio Mac";
        assert_eq!(said(&session, true), is(title, "Stopped with an error"));
        // A phone keeps 40 characters of what stands before the computer's name.
        session.title = "The new landing page for the summer sale".into();
        assert_eq!(
            said(&session, false).0,
            "The new landing page for the s… finished on Studio Mac"
        );
    }

    #[test]
    fn a_finished_turn_says_the_start_of_the_answer_and_its_question_first() {
        let is = |body: &str, asks| (body.to_owned(), asks);
        let reply = "## Ready\n\nI built **all three** and put them in [out](/w/out).\n\n\
            ```sh\nls out\n```\n---\nThe notes are written. May the beta start at noon?\n";
        let start = "Ready\nI built all three and put them in out.\nls out\nThe notes are written.";
        let question = "May the beta start at noon?";
        assert_eq!(said(question, reply), is(&format!("{question}\n{start}"), true));
        // A module of before says the first words.
        assert_eq!(said("Ready", reply), is(&format!("{question}\n{start}"), true));
        assert_eq!(said(question, question), is(question, true));
        assert_eq!(
            said("Why? Because.", "Why? Because.\nMore."),
            is("Why? Because.\nMore.", false)
        );
        assert_eq!(said("One", "- One\n- **Two or `three`?**"), is("Two or three?\n- One", true));
        // The list knows a question also where more is said behind it.
        for (line, reply, body) in [
            (
                "Which one?",
                "Both work.\n\nWhich one?\n- A\n- B",
                "Which one?\n- A\n- B\nBoth work.",
            ),
            (
                "Shall I? Else I stop.",
                "Done. Shall I?  Else\nI stop.",
                "Shall I? Else\nI stop.\nDone.",
            ),
            (
                "…it now? I wait.",
                "Done.\nShall I send it now? I wait.",
                "Shall I send it now? I wait.\nDone.",
            ),
        ] {
            assert_eq!(said(line, reply), is(body, true));
        }
        assert_eq!(said("Which one?", "Which one?\n- A\n- B"), is("Which one?\n- A\n- B", true));
        let news = "What is new?\nThe menu.";
        assert_eq!(said("What is new?", &format!("## {news}")), is(news, false));
        assert_eq!(said("Push? Go?", "Two things:\n1. Push?\n2. Go?"), is("Push? Go?", true));
        assert_eq!(said("Done.", "Done.\nMore.\nDone."), is("Done.\nMore.\nDone.", false));
        // An answer that isn't the one of this turn, or none.
        for older in ["", "Hello."] {
            assert_eq!(said(question, older), is(question, true));
            assert_eq!(said("All done.", older), is("All done.", false));
        }
        // The question is whole also where the list cuts it, and the rest takes what is left.
        let question = format!("Shall I {}?", "go on and ".repeat(15));
        let cut = clip(&question, 120);
        let (body, asks) = said(&cut, &format!("{}\n{question}", "word ".repeat(1000)));
        assert!(asks && body.starts_with(&format!("{question}\nword ")) && body.ends_with('…'));
        assert_eq!(body.chars().count(), SAID);
        assert_eq!(said("word", &"word ".repeat(1000)).0.chars().count(), SAID);
        // One that is all brackets ends too.
        for line in ["[", "[a](", "[a]("] {
            assert!(said("[", &line.repeat(100_000)).0.chars().count() <= SAID);
        }
    }

    #[test]
    fn a_change_that_has_to_be_seen_has_allow_only_where_the_note_holds_all_of_it() {
        for lines in 1..60 {
            let diff: String = (0..lines).map(|n| format!("+export A{n}=\"é\"\n")).collect();
            let note = ask(&machine(), &edit("/Users/riley/.zshrc", &diff, true));
            let all = !note.body.contains(CUT) && !note.body.contains(MAY_BE_CUT);
            assert_eq!(note.what == allowed(), all, "{lines}: {}", note.body);
            if all {
                assert_eq!(note.body.matches("+export").count(), lines);
                assert!(on_screen(&note.body));
            }
            // The head takes two rows and the count one.
            assert_eq!(all, lines <= ROWS - 3, "{lines}");
        }
        // One very long line.
        let note = ask(&machine(), &edit(".env", &format!("+{}\n", "😀".repeat(900)), true));
        assert_eq!(note.what, needs_you());
        assert!(note.body.contains("+😀") && note.body.contains(CUT), "{}", note.body);
        assert!(bytes(&note).len() <= MAX_NOTE);
    }

    #[test]
    fn a_change_that_has_to_be_seen_and_shows_nothing_has_no_allow_button() {
        let mut ask_ = edit("/Users/riley/.zshrc", "+a", true);
        if let AskWhat::Permission { diff, .. } = &mut ask_.what {
            *diff = None;
        }
        ask_.changed.clear();
        assert_eq!(ask(&machine(), &ask_).what, needs_you());
    }

    #[test]
    fn a_change_to_more_files_than_the_screen_names_has_no_allow() {
        let names: Vec<String> = (0..10).map(|n| format!("/w/tides/src/profile{n}.tsx")).collect();
        let diff: String = names
            .iter()
            .map(|name| format!("--- {name}\n+++ {name}\n@@ -0,0 +1 @@\n+x\n"))
            .collect();
        let mut asked = edit(&names.join("\n"), &diff, false);
        asked.folder = "/w/tides".into();
        let note = ask(&machine(), &asked);
        assert_eq!((note.what, note.cut_ok), (needs_you(), false));
    }

    fn whole_of(note: &Note) -> Whole {
        let packed = BASE64.decode(note.whole.as_deref().expect("all of it").as_bytes()).unwrap();
        serde_json::from_reader(flate2::read::DeflateDecoder::new(packed.as_slice())).unwrap()
    }

    #[test]
    fn an_ask_whose_words_are_cut_carries_all_of_them_for_the_card() {
        let command = format!("echo {} && echo {}", "ä".repeat(200), "🎉".repeat(100));
        let note = ask(&machine(), &waiting(run(&command)));
        assert_eq!(note.what, needs_you());
        let whole = whole_of(&note);
        assert_eq!((whole.text, whole.allow), (command, true));
        // A short one is all on the screen as it is.
        assert_eq!(ask(&machine(), &waiting(run("ls"))).whole, None);

        let mut long = question(3, false, true);
        long.text = "Which of these should the service keep its data in? ".repeat(8);
        let note = ask(&machine(), &waiting(AskWhat::Question { questions: vec![long.clone()] }));
        let whole = whole_of(&note);
        assert_eq!((whole.question.as_str(), whole.choices.len(), whole.free), ("q", 3, true));
        assert_eq!(whole.text.trim(), long.text.trim());
    }

    #[test]
    fn a_long_title_or_what_nobody_sees_gets_no_allow_on_the_card() {
        let long = "echo one two three four five six seven eight nine; ".repeat(8);
        let whole = |name: &str, command: &str| {
            let mut what = run(command);
            if let AskWhat::Permission { title, .. } = &mut what {
                *title = name.to_owned();
            }
            whole_of(&ask(&machine(), &waiting(what)))
        };
        assert!(whole("Run a command", &long).allow);
        assert!(!whole(&"Run a command ".repeat(10), &long).allow);
        assert!(!whole("Run\u{fe01} a command", &long).allow);
        let unseen: String =
            "rm -rf ~".chars().map(|c| char::from_u32(c as u32 + 0xe0100).unwrap()).collect();
        assert!(!whole("Run a command", &format!("{long}'{unseen}'")).allow);
    }

    #[cfg(unix)]
    #[test]
    fn a_yes_to_a_whole_folder_names_it_and_the_file_that_the_lines_are_in() {
        let asks = |folder: &str, lines: usize| {
            let lines: String = (0..lines).map(|n| format!("+line {n}\n")).collect();
            let diff = format!("--- {folder}/a.txt\n+++ {folder}/a.txt\n@@ -0,0 +1,99 @@\n{lines}");
            let mut change = edit(folder, &diff, false);
            let AskWhat::Permission { title, .. } = &mut change.what else { unreachable!() };
            *title = "Write anywhere in a folder".into();
            ask(&machine(), &change)
        };
        let body = "Wants to write anywhere in a folder: /srv/www\n1 line added\n\
                    /srv/www/a.txt:\n+line 0";
        assert_eq!(asks("/srv/www", 1).body, body);
        let long = format!("/srv/{}", "a-long-name/".repeat(24));
        let whole = whole_of(&asks(long.trim_end_matches('/'), 40));
        assert!(whole.text.contains(long.trim_end_matches('/')), "{}", whole.text);
        assert!(whole.allow);
    }

    #[cfg(unix)]
    #[test]
    fn a_plan_that_comes_with_a_change_says_what_a_yes_is_for() {
        let diff = "--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-a\n+b";
        let mut change = edit("# Refactor the parser\n1. Look", diff, false);
        let AskWhat::Permission { title, detail_is, .. } = &mut change.what else { unreachable!() };
        (*title, *detail_is) = ("Start on a plan".into(), DetailIs::Text);
        let body = "Wants to start on a plan: # Refactor the parser ⏎ 1. Look\n\
                    1 line added, 1 removed\n/w/a.rs:\n-a\n+b";
        assert_eq!(ask(&machine(), &change).body, body);
    }

    #[test]
    fn a_real_script_and_a_japanese_question_keep_their_card() {
        // Words that don't come again and again, as in a script that somebody wrote.
        let mut seed = 7_u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut script = String::new();
        while script.len() < 2400 {
            let [name, file, count] = [next() % 5000, next() % 900, next() % 100];
            script += &format!(
                "if [ -f build/out{file}.log ]; then grep -c step{name} build/out{file}.log | head -{count}; fi\n"
            );
        }
        let sent = |mut note: Note| -> Note {
            note.sent = u64::MAX;
            note.open = Some(vec!["0123456789abcdef0123456789abcdef".into(); 2]);
            let json = bytes(&note);
            assert!(json.len() <= MAX_NOTE);
            serde_json::from_slice(&json).unwrap()
        };
        let note = sent(ask(&machine(), &waiting(run(&script))));
        assert_eq!(whole_of(&note).text, script.trim_end());
        assert!(note.body.chars().count() >= LEAST, "{}", note.body);

        let mut asked = question(3, false, true);
        asked.text = (0..350).map(|_| char::from_u32(0x4e00 + next() % 3000).unwrap()).collect();
        let what = AskWhat::Question { questions: vec![asked.clone()] };
        let note = sent(ask(&machine(), &waiting(what)));
        let whole = whole_of(&note);
        assert_eq!((whole.text, whole.choices.len()), (asked.text.clone(), 3));
        // A phone without the card offers no answers under words that are cut.
        assert!(note.body == asked.text || note.what == needs_you(), "{note:?}");
    }

    #[test]
    fn the_push_that_takes_a_question_away_is_small_and_keeps_the_list() {
        let mut note = ask(&machine(), &waiting(run(&"echo and so on; ".repeat(60))));
        assert!(note.whole.is_some());
        let gone = over(&note, "ask-1");
        assert_eq!((gone.whole, gone.body.as_str()), (None, ""));
        // What doesn't fit even with the start of its words goes without the card, and has the list.
        note.whole = Some("x".repeat(MAX_NOTE));
        note.open = Some(vec!["one".into()]);
        let sent: Note = serde_json::from_slice(&bytes(&note)).unwrap();
        assert_eq!((sent.whole, sent.open), (None, Some(vec!["one".into()])));
    }

    #[cfg(unix)]
    #[test]
    fn a_long_change_fits_a_push_with_its_lines_or_keeps_what_allow_is_offered_for() {
        let folder = "/Users/riley/tides";
        // Lines that pack well and lines that don't, from a few to more than a push can hold.
        for count in [10, 60, 300, 3000] {
            let diff: String =
                (0..count).map(|n| format!("+line {n} {:x}\n", n * 2_654_435_761_u64)).collect();
            let asked =
                edit(&format!("{folder}/a/much/longer/path/to/the/page.html"), &diff, false);
            let mut note = ask(&machine(), &asked);
            note.sent = u64::MAX;
            note.open = Some(vec!["0123456789abcdef0123456789abcdef".into(); 8]);
            let sent = bytes(&note);
            assert!(sent.len() <= MAX_NOTE);
            let sent: Note = serde_json::from_slice(&sent).unwrap();
            assert_eq!((sent.what.clone(), sent.cut_ok), (allowed(), true), "{count}");
            let cut = if count == 10 { MAY_BE_CUT } else { CUT };
            let head = format!("\n{count} lines added\n{cut}\n");
            assert!(sent.body.contains(&head), "{count}: {}", sent.body);
            if count == 10 {
                assert_eq!(whole_of(&sent).lines.len(), 10);
            }
        }
    }

    #[test]
    fn a_choice_that_a_button_would_cut_has_no_buttons() {
        let asks = |name: &str| {
            let mut asked = question(2, false, false);
            asked.choices[1].name = name.into();
            ask(&machine(), &waiting(AskWhat::Question { questions: vec![asked] })).what
        };
        assert!(matches!(asks(&"x".repeat(CHOICE)), NoteWhat::Question { .. }));
        assert_eq!(asks(&"x".repeat(CHOICE + 1)), needs_you());
        assert_eq!(asks(&"W".repeat(CHOICE / 2 + 1)), needs_you());
        assert_eq!(asks("Keep\u{202e}it"), needs_you());
    }
}
