//! The writers of an instance's history, read from the worker's own sources.
//!
//! An entry of the kind `message` is an agent's own words, and it is written by one writer from
//! one decoder's item. The compiler keeps the members of the proof private to its module and the
//! kinds of the closed list apart from `message`; these cases keep the two doors that the compiler
//! cannot count: a second place that decodes or writes an agent's words, and a kind on the closed
//! list that nothing writes. They read the sources and run nothing.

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

/// What a file holds outside its test module, which is what runs in the product.
fn production(text: &str) -> &str {
    text.find("#[cfg(test)]\nmod ")
        .map_or(text, |end| &text[..end])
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
        .flat_map(|(path, text)| production(text).matches(needle).map(move |_| path.as_str()))
        .collect();
    sites.sort_unstable();
    sites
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
    for (needle, allowed) in [
        ("AgentWords::decode(", DECODER_CALLERS),
        (".append_agent_words(", WRITER_CALLERS),
    ] {
        assert!(
            called_only_where(&sources, needle, allowed),
            "`{needle}` is called from {:?}, and is called once, from {allowed:?}",
            call_sites(&sources, needle)
        );
    }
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

#[test]
fn the_agents_words_reach_no_fact_notice_journal_or_file() {
    let sources = sources();
    for needle in [".note_event(", ".note_thread(", ".note_intent("] {
        let feeders: Vec<&str> = files_that_hold(&sources, needle)
            .into_iter()
            .filter(|path| *path != "description_facts.rs")
            .collect();
        assert!(
            feeders.iter().all(|path| FACT_FEEDERS.contains(path)),
            "`{needle}` feeds the lists' facts from a file that is not named for it: {feeders:?}"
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
