//! The writers of an instance's history, read from the worker's own sources.
//!
//! An entry of the kind `message` is an agent's own words, and it is written by one writer from
//! one decoder's item. The compiler keeps the members of the proof private to its module, the
//! decoder and the writer to a caller that shows the router's one value (a call from another module
//! of the broker does not compile), and the kinds of the closed list apart from `message`; these
//! cases keep the doors that the compiler cannot count: the router's own file, where a second
//! making of that value or a second call of either would still compile, and a kind on the closed
//! list that nothing writes. The sources are read with each test module taken out by its braces,
//! so that the product code that follows a test module is read too. They read the sources and run
//! nothing.

use std::fs;
use std::path::{Path, PathBuf};

/// The place, below the worker's `src` and by path from it, of the one call of the one decoder of
/// an agent's words. The router that joins a qualified connector's stream to the history is the
/// one entry to add, and no second.
const DECODER_CALLERS: &[&str] = &["broker/words.rs"];

/// The place of the one call of the one writer of an agent's words, by path from `src`.
const WRITER_CALLERS: &[&str] = &["broker/words.rs"];

/// The file that holds the decoder and the writer.
const THE_MODULE: &str = "broker/semantic/agent_words.rs";

/// The router's file, which alone can make the value that a call of the decoder or of the writer
/// must show.
const THE_ROUTER: &str = "broker/words.rs";

/// The text of that value's making, which also stands once in its definition.
const THE_MAKING: &str = "WordsEntry(())";

/// The most source files these cases read before they conclude that the walk is wrong.
const MOST_FILES: usize = 4_000;

fn sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    let mut pending: Vec<PathBuf> = vec![root.clone()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).expect("a folder of the worker's sources") {
            let path = entry.expect("a source entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let relative = path
                    .strip_prefix(&root)
                    .expect("under the sources")
                    .to_string_lossy()
                    .replace('\\', "/");
                let text = fs::read_to_string(&path).expect("a readable source");
                found.push((relative, text));
            }
        }
        assert!(
            found.len() <= MOST_FILES,
            "the walk of the sources went past {MOST_FILES} files"
        );
    }
    found
}

/// What a file holds outside its test modules, which is what runs in the product: each module that
/// `#[cfg(test)]` marks is taken out by its braces, wherever it stands in the file, and the text
/// before it, between the modules and after them stays.
fn production(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut kept = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        if let Some(end) = test_module_end(&chars, at) {
            at = end;
            continue;
        }
        let end = token_end(&chars, at);
        kept.extend(&chars[at..end]);
        at = end;
    }
    kept
}

/// Where the test module that starts at `at` ends (the index just past its closing brace), where a
/// module that `#[cfg(test)]` marks starts there; nothing for any other text, and for a module
/// whose body stands in a file of its own.
fn test_module_end(chars: &[char], at: usize) -> Option<usize> {
    let starts = |from: usize, text: &str| {
        text.chars()
            .enumerate()
            .all(|(offset, wanted)| chars.get(from + offset) == Some(&wanted))
    };
    if !starts(at, "#[cfg(test)]") {
        return None;
    }
    let mut at = at + "#[cfg(test)]".len();
    let blanks = |mut at: usize| {
        while chars.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
        }
        at
    };
    at = blanks(at);
    // Any attribute that follows.
    while starts(at, "#[") {
        at += 1;
        let mut depth = 0_usize;
        loop {
            match *chars.get(at)? {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            at = token_end(chars, at);
        }
        at = blanks(at + 1);
    }
    // A visibility, then the keyword.
    if starts(at, "pub") {
        at += "pub".len();
        if chars.get(at) == Some(&'(') {
            while *chars.get(at)? != ')' {
                at += 1;
            }
            at += 1;
        }
        at = blanks(at);
    }
    if !starts(at, "mod") || chars.get(at + 3).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    at += "mod".len();
    while !matches!(*chars.get(at)?, '{' | ';') {
        at += 1;
    }
    (chars[at] == '{').then(|| past_the_closing_brace(chars, at))
}

/// The index just past the `}` that closes the `{` at `open`. Braces inside comments, strings, raw
/// strings and character literals do not count.
fn past_the_closing_brace(chars: &[char], open: usize) -> usize {
    let mut depth = 0_usize;
    let mut at = open;
    while at < chars.len() {
        match chars[at] {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
            _ => {}
        }
        at = token_end(chars, at);
    }
    panic!("a test module's brace is never closed");
}

/// The index just past the token that starts at `at`: a comment, a string, a raw string or a
/// character literal as a whole, and one character of anything else.
fn token_end(chars: &[char], at: usize) -> usize {
    let next = |offset: usize| chars.get(at + offset).copied();
    match chars[at] {
        '/' if next(1) == Some('/') => (at..chars.len())
            .find(|&index| chars[index] == '\n')
            .unwrap_or(chars.len()),
        '/' if next(1) == Some('*') => {
            let mut depth = 0_usize;
            let mut index = at;
            while index < chars.len() {
                if chars[index] == '/' && chars.get(index + 1) == Some(&'*') {
                    depth += 1;
                    index += 2;
                } else if chars[index] == '*' && chars.get(index + 1) == Some(&'/') {
                    depth -= 1;
                    index += 2;
                    if depth == 0 {
                        return index;
                    }
                } else {
                    index += 1;
                }
            }
            chars.len()
        }
        '"' => string_end(chars, at + 1),
        'r' => {
            let hashes = chars[at + 1..].iter().take_while(|c| **c == '#').count();
            if chars.get(at + 1 + hashes) == Some(&'"') {
                let closing: Vec<char> = std::iter::once('"')
                    .chain(std::iter::repeat_n('#', hashes))
                    .collect();
                (at + 2 + hashes..chars.len())
                    .find(|&index| chars[index..].starts_with(&closing))
                    .map_or(chars.len(), |index| index + closing.len())
            } else {
                at + 1
            }
        }
        '\'' => {
            if next(1) == Some('\\') {
                // An escape: the character after the backslash is part of it, then to the quote.
                (at + 3..chars.len())
                    .find(|&index| chars[index] == '\'')
                    .map_or(chars.len(), |index| index + 1)
            } else if next(2) == Some('\'') {
                at + 3
            } else {
                // A lifetime or a label.
                at + 1
            }
        }
        _ => at + 1,
    }
}

/// The index just past the `"` that closes the string whose body starts at `body`.
fn string_end(chars: &[char], body: usize) -> usize {
    let mut index = body;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            '"' => return index + 1,
            _ => index += 1,
        }
    }
    chars.len()
}

fn files_that_hold<'a>(sources: &'a [(String, String)], needle: &str) -> Vec<&'a str> {
    let mut files: Vec<&str> = sources
        .iter()
        .filter(|(_, text)| production(text).contains(needle))
        .map(|(path, _)| path.as_str())
        .collect();
    files.sort_unstable();
    files
}

/// Every call site of `needle` in the production part of every file, the defining module included,
/// as the path of the file it stands in: a file with two calls is named twice.
fn call_sites<'a>(sources: &'a [(String, String)], needle: &str) -> Vec<&'a str> {
    let mut sites: Vec<&str> = sources
        .iter()
        .flat_map(|(path, text)| {
            std::iter::repeat_n(path.as_str(), production(text).matches(needle).count())
        })
        .collect();
    sites.sort_unstable();
    sites
}

/// How often `needle` stands in the production part of the file at `path`.
fn count_in(sources: &[(String, String)], path: &str, needle: &str) -> usize {
    sources
        .iter()
        .filter(|(held, _)| held == path)
        .map(|(_, text)| production(text).matches(needle).count())
        .sum()
}

/// What is wrong with the way `sources` make the router's value and call the decoder and the
/// writer, one line for each fault; nothing is wrong where the list is empty.
///
/// The compiler already keeps a call of either from every module of the broker but the router's
/// (it needs the value, and only the router can make it). This counts what the compiler cannot:
/// inside the router, one making of the value, one call of the decoder and one of the writer, and
/// in the module of the log, the one definition of each.
fn faults(sources: &[(String, String)]) -> Vec<String> {
    let mut faults = Vec::new();
    // The value: its definition and its one making stand in the router, and nowhere else.
    let making = call_sites(sources, THE_MAKING);
    if making != [THE_ROUTER, THE_ROUTER] {
        faults.push(format!(
            "`{THE_MAKING}` stands in {making:?}, and it is its definition and one making in {THE_ROUTER}"
        ));
    }
    // The decoder by its path, in the production part of any file.
    if !called_only_where(sources, "AgentWords::decode(", DECODER_CALLERS) {
        faults.push(format!(
            "`AgentWords::decode(` is called from {:?}, and is called once, from {DECODER_CALLERS:?}",
            call_sites(sources, "AgentWords::decode(")
        ));
    }
    // The decoder in any form (`Self::decode(`, a path through an alias, a function value held
    // under a name): `decode(` stands once in the router, which calls it, and once in the module
    // of the log, which defines it.
    for path in [THE_ROUTER, THE_MODULE] {
        let held = count_in(sources, path, "decode(");
        if held != 1 {
            faults.push(format!(
                "`decode(` stands {held} times in {path}, and stands once"
            ));
        }
    }
    // The writer in any path form (`.append_agent_words(`, `SemanticLog::append_agent_words(`):
    // its definition in the module of the log and its one call.
    let mut expected: Vec<&str> = WRITER_CALLERS.to_vec();
    expected.push(THE_MODULE);
    expected.sort_unstable();
    let writing = call_sites(sources, "append_agent_words(");
    if writing != expected {
        faults.push(format!(
            "`append_agent_words(` stands in {writing:?}, and is defined in {THE_MODULE} and called once, from {WRITER_CALLERS:?}"
        ));
    }
    faults
}

/// True when `needle` is called exactly as many times as `allowed` names places, each in its place.
fn called_only_where(sources: &[(String, String)], needle: &str, allowed: &[&str]) -> bool {
    let mut expected: Vec<&str> = allowed.to_vec();
    expected.sort_unstable();
    call_sites(sources, needle) == expected
}

#[test]
fn one_decoder_and_one_writer_make_and_write_an_agents_words() {
    let sources = sources();
    assert_eq!(
        faults(&sources),
        Vec::<String>::new(),
        "the worker's sources make the router's value, and decode and write, more than once"
    );
}

/// The router's file as the scan finds it when all is as it should be: the value's definition and
/// its one making, the one call of the decoder and of the writer, and a test module that makes
/// the value for the cases of the module of the log.
const SAMPLE_ROUTER: &str = "pub(in crate::broker) struct WordsEntry(());\n\
fn route() {\n    let entry = WordsEntry(());\n    let words = AgentWords::decode(&entry, a, b);\n    \
state.log.append_agent_words(&entry, words);\n}\n\
#[cfg(test)]\npub(in crate::broker) mod tests {\n    fn an_entry() -> WordsEntry { WordsEntry(()) }\n}\n";

/// The module of the log as the scan finds it when all is as it should be: the definition of each,
/// and calls of each in its test module.
const SAMPLE_LOG: &str = "fn decode(entry: &WordsEntry) {}\nfn append_agent_words(entry: &WordsEntry) {}\n\
#[cfg(test)]\nmod tests {\n    fn t() { AgentWords::decode(&e); log.append_agent_words(&e); }\n}\n";

fn sample(router: &str, log: &str) -> Vec<(String, String)> {
    vec![
        (THE_ROUTER.to_owned(), router.to_owned()),
        (THE_MODULE.to_owned(), log.to_owned()),
    ]
}

#[test]
fn the_scan_finds_nothing_wrong_with_one_making_and_one_call_of_each() {
    assert_eq!(
        faults(&sample(SAMPLE_ROUTER, SAMPLE_LOG)),
        Vec::<String>::new()
    );
}

#[test]
fn a_second_making_of_the_routers_value_fails_the_scan() {
    let twice = SAMPLE_ROUTER.replace(
        "let entry = WordsEntry(());",
        "let entry = WordsEntry(());\n    let again = WordsEntry(());",
    );
    let found = faults(&sample(&twice, SAMPLE_LOG));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains(THE_MAKING), "{found:?}");
    // A making in another file is one too.
    let found = faults(
        &[
            sample(SAMPLE_ROUTER, SAMPLE_LOG),
            vec![(
                "broker/endpoint.rs".to_owned(),
                "fn f() { let x = WordsEntry(()); }\n".to_owned(),
            )],
        ]
        .concat(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
}

#[test]
fn a_call_in_product_code_after_a_test_module_fails_the_scan() {
    // The shape of `broker/endpoint.rs`: a test module in the middle, product code after it.
    let after = "fn before() {}\n#[cfg(test)]\nmod tests {\n    fn t() { let s = \"}\"; let c = '}'; }\n}\n\
fn after() { AgentWords::decode(&e, y); }\n";
    let found = faults(
        &[
            sample(SAMPLE_ROUTER, SAMPLE_LOG),
            vec![("broker/endpoint.rs".to_owned(), after.to_owned())],
        ]
        .concat(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("AgentWords::decode("), "{found:?}");
    // The same call inside the test module is no product call.
    let inside = "fn before() {}\n#[cfg(test)]\nmod tests {\n    fn t() { AgentWords::decode(&e, y); }\n}\nfn after() {}\n";
    let found = faults(
        &[
            sample(SAMPLE_ROUTER, SAMPLE_LOG),
            vec![("broker/endpoint.rs".to_owned(), inside.to_owned())],
        ]
        .concat(),
    );
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn the_decoder_called_as_self_and_the_writer_called_by_its_path_fail_the_scan() {
    // `Self::decode(` in the module of the log: the compiler holds it (the call needs a value that
    // module cannot make); the scan holds it too, by the one definition of `decode(` there.
    let own = SAMPLE_LOG.replace(
        "fn append_agent_words(entry: &WordsEntry) {}",
        "fn append_agent_words(entry: &WordsEntry) {}\nfn again(entry: &WordsEntry) { Self::decode(entry); }",
    );
    let found = faults(&sample(SAMPLE_ROUTER, &own));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`decode(` stands 2 times"), "{found:?}");
    // The writer by its path in the router: the compiler holds it in any other module of the
    // broker; in the router the scan counts `append_agent_words(` in any form.
    let by_path = SAMPLE_ROUTER.replace(
        "state.log.append_agent_words(&entry, words);",
        "state.log.append_agent_words(&entry, words);\n    SemanticLog::append_agent_words(&mut log, &entry, other);",
    );
    let found = faults(&sample(&by_path, SAMPLE_LOG));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("append_agent_words("), "{found:?}");
}

#[test]
fn a_test_module_ends_at_its_own_brace_whatever_its_strings_and_comments_hold() {
    let text = "fn one() {}\n#[cfg(test)]\n#[allow(dead_code)]\npub(in crate::broker) mod tests {\n    \
fn t<'a>(x: &'a str) {\n        let _ = '}';\n        let _ = \"{\";\n        let _ = r#\"}\"#;\n        \
let _ = '\\'';\n        /* } /* { */ } */\n        // }\n    }\n}\nfn two() {}\n";
    let kept = production(text);
    assert!(
        kept.contains("fn one()") && kept.contains("fn two()"),
        "{kept:?}"
    );
    assert!(
        !kept.contains("mod tests") && !kept.contains("fn t<"),
        "{kept:?}"
    );
    // A marked item that is no module stays, and so does a module whose body is in a file of its
    // own; two test modules in one file both go.
    let items = "#[cfg(test)]\nfn only_in_tests() {}\n#[cfg(test)]\nmod outside;\n\
#[cfg(test)]\nmod a { fn x() {} }\nfn middle() {}\n#[cfg(test)]\nmod b { fn y() {} }\nfn last() {}\n";
    let kept = production(items);
    assert!(
        kept.contains("only_in_tests") && kept.contains("mod outside;"),
        "{kept:?}"
    );
    assert!(
        kept.contains("fn middle()") && kept.contains("fn last()"),
        "{kept:?}"
    );
    assert!(
        !kept.contains("fn x()") && !kept.contains("fn y()"),
        "{kept:?}"
    );
}

#[test]
fn a_second_call_anywhere_in_the_production_part_of_a_file_is_counted() {
    let permitted = DECODER_CALLERS[0];
    let source = |path: &str, text: &str| (path.to_owned(), text.to_owned());
    let one = [source(permitted, "let a = AgentWords::decode(x);\n")];
    assert!(called_only_where(
        &one,
        "AgentWords::decode(",
        DECODER_CALLERS
    ));

    // A second call in the permitted file fails the count.
    let two = [source(
        permitted,
        "let a = AgentWords::decode(x);\nlet b = AgentWords::decode(y);\n",
    )];
    assert!(!called_only_where(
        &two,
        "AgentWords::decode(",
        DECODER_CALLERS
    ));

    // So does a call in the defining module, which the count no longer leaves out.
    let beside = [
        source(permitted, "let a = AgentWords::decode(x);\n"),
        source(THE_MODULE, "let b = AgentWords::decode(y);\n"),
    ];
    assert!(!called_only_where(
        &beside,
        "AgentWords::decode(",
        DECODER_CALLERS
    ));

    // A call that stands in a test module is no production call.
    let tested = [
        source(permitted, "let a = AgentWords::decode(x);\n"),
        source(
            THE_MODULE,
            "fn f() {}\n#[cfg(test)]\nmod tests { fn g() { AgentWords::decode(z); } }\n",
        ),
    ];
    assert!(called_only_where(
        &tested,
        "AgentWords::decode(",
        DECODER_CALLERS
    ));
}

#[test]
fn no_member_of_an_agents_words_is_built_outside_its_module() {
    let sources = sources();
    for needle in ["AgentWords {", "MESSAGE_KIND"] {
        let files: Vec<&str> = files_that_hold(&sources, needle);
        assert_eq!(
            files,
            [THE_MODULE],
            "`{needle}` appears outside the module of the one decoder"
        );
    }
}

#[test]
fn every_kind_on_the_closed_list_is_written_by_something() {
    let sources = sources();
    let log = &sources
        .iter()
        .find(|(path, _)| path == "broker/semantic.rs")
        .expect("the log's source")
        .1;
    let start = log
        .find("pub enum HistoryKind {")
        .expect("the closed list of kinds");
    let list = &log[start..];
    let list = &list[..list.find("\n}\n").expect("the end of the list")];
    let kinds: Vec<&str> = list
        .lines()
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|line| !line.starts_with(' ') && !line.starts_with("//"))
        .filter_map(|line| line.strip_suffix(','))
        .collect();
    assert!(
        kinds.len() >= 9,
        "the list of kinds was not read: {kinds:?}"
    );
    for kind in kinds {
        let needle = format!("HistoryKind::{kind}");
        let writers: Vec<&str> = sources
            .iter()
            .filter(|(path, _)| path != "broker/semantic.rs" && path != THE_MODULE)
            .filter(|(_, text)| production(text).contains(&needle))
            .map(|(path, _)| path.as_str())
            .collect();
        assert!(
            !writers.is_empty(),
            "the kind {kind} is on the closed list and nothing writes it"
        );
    }
}

/// The files, below the worker's `src`, that feed the facts from which the lists' title and
/// activity line are made, besides the module that keeps them. Each reads what a person typed or
/// what a hook reported, and none reads an entry of the log.
const FACT_FEEDERS: &[&str] = &["broker/bridge.rs", "broker/methods.rs"];

/// What a file holds outside its comments and its test module, which is what runs in the product.
fn code_of(text: &str) -> String {
    production(text)
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[allow(
    dead_code,
    reason = "only the source lexer and function boundaries are needed here"
)]
#[path = "standing_scan/mod.rs"]
mod scan;

// The stream writes binding changes to instance history. The one-argument
// method of the same name writes description facts and must never occur here.
fn stream_history_only(source: &str) -> bool {
    let code: Vec<_> = scan::blank(&production(source)).chars().collect();
    let owners = scan::function_at(&code);
    let calls = scan::idents(&code);
    let expected = [
        (
            "adopt_thread",
            "instance.note_thread(HistoryKind::ThreadEnded,left.as_str(),now,privacy);",
        ),
        (
            "adopt_thread",
            "instance.note_thread(HistoryKind::ThreadStarted,thread.as_str(),now,privacy);",
        ),
        (
            "adopt_leave",
            "instance.note_thread(HistoryKind::ThreadEnded,&left,now,privacy);",
        ),
        (
            "adopt_thread_left",
            "instance.note_thread(HistoryKind::ThreadEnded,left,now,privacy);",
        ),
    ];
    let mut actual = Vec::new();
    for (at, name) in calls {
        match name.as_str() {
            "note_event" | "note_intent" => return false,
            "note_thread" => {}
            _ => continue,
        }
        let start = code[..at]
            .iter()
            .rposition(|c| matches!(*c, '{' | ';'))
            .map_or(0, |i| i + 1);
        let Some(end) = code[at..].iter().position(|c| *c == ';') else {
            return false;
        };
        let call = code[start..=at + end]
            .iter()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .replace(",)", ")");
        actual.push((owners[at].as_deref().unwrap_or(""), call));
    }
    actual
        .iter()
        .map(|(name, call)| (*name, call.as_str()))
        .eq(expected)
}

#[test]
fn only_the_four_binding_history_calls_belong_in_the_stream() {
    let stream = include_str!("../src/broker/stream.rs");
    assert!(stream_history_only(stream));
    let sample = "fn adopt_thread() {
        instance.note_thread(HistoryKind::ThreadEnded,left.as_str(),now,privacy);
        instance.note_thread(HistoryKind::ThreadStarted,thread.as_str(),now,privacy);
    }
    fn adopt_leave() { instance.note_thread(HistoryKind::ThreadEnded,&left,now,privacy); }
    fn adopt_thread_left() { instance.note_thread(HistoryKind::ThreadEnded,left,now,privacy,); }";
    assert!(stream_history_only(sample));
    assert!(stream_history_only(&format!(
        "{sample} /* facts.note_event(kind, text); */"
    )));
    for added in [
        "facts.note_thread(None);",
        "instance.note_thread(None);",
        "Type::note_thread(&mut facts, None);",
        "let write = DescriptionFacts::note_thread;",
        "facts.note_event(kind, text);",
        "facts.note_intent(text);",
    ] {
        assert!(!stream_history_only(&format!(
            "{sample}\nfn extra() {{ {added} }}"
        )));
    }
    for changed in [
        "facts.note_thread(",
        "self.instance.note_thread(",
        "other_instance.note_thread(",
        "// instance.note_thread(",
    ] {
        assert!(!stream_history_only(&sample.replacen(
            "instance.note_thread(",
            changed,
            1
        )));
    }
    assert!(!stream_history_only(
        &sample.replace("fn adopt_leave(", "fn other(")
    ));
    assert!(!stream_history_only(&sample.replace(
        "fn adopt_leave() {",
        "fn adopt_leave() {} fn other() {"
    )));
}

// Calls and references to a method both count. Only the declaration
// of the instance method in broker/mod.rs is not a use.
fn fact_names_allowed(path: &str, source: &str) -> bool {
    if path == "description_facts.rs" || FACT_FEEDERS.contains(&path) {
        return true;
    }
    if path == "broker/stream.rs" {
        return stream_history_only(source);
    }
    let code: Vec<_> = scan::blank(&production(source)).chars().collect();
    let mut previous = String::new();
    for (_, name) in scan::idents(&code) {
        if matches!(name.as_str(), "note_event" | "note_thread" | "note_intent")
            && !(path == "broker/mod.rs" && previous == "fn" && name == "note_thread")
        {
            return false;
        }
        previous = name;
    }
    true
}

#[test]
fn the_agents_words_reach_no_fact_notice_journal_or_file() {
    let sources = sources();
    for name in ["note_event", "note_thread", "note_intent"] {
        let indirect =
            format!("fn write() {{ let f = DescriptionFacts::{name}; f(facts, None); }}");
        assert!(!fact_names_allowed("other.rs", &indirect));
        assert!(!fact_names_allowed("broker/mod.rs", &indirect));
    }
    for (path, source) in &sources {
        assert!(
            fact_names_allowed(path, source),
            "unexpected fact writer in {path}"
        );
    }
    // The entry of the agent's words, and the module that holds the decoder and the writer: the
    // words pass through both.
    for place in ["broker/words.rs", THE_MODULE] {
        let code = code_of(
            &sources
                .iter()
                .find(|(path, _)| path == place)
                .expect("a source the words pass through")
                .1,
        );
        for needle in [
            "description_facts",
            "session_notices",
            "ledger",
            "journal",
            "std::fs",
            "tokio::fs",
            "println!",
            "tracing::",
            "format!",
        ] {
            assert!(
                !code.contains(needle),
                "{place} names `{needle}`, a place the words may not go"
            );
        }
    }
}
