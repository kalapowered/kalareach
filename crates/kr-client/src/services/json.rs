//! The one reader of what a managed service answers.
//!
//! A JSON text that names one member twice in one object says two things at once. `serde_json`'s
//! value tree keeps the last of the two, a derived shape refuses a member it names twice and never
//! looks at one it does not name, and another reader, the service's own among them, may keep the
//! first. A client that read such an answer would be acting on one of two answers the service did
//! not give once. So [`read`] refuses the text before anything reads a member of it, whichever
//! object repeats a name, at whatever depth, and whatever the member is. Names are compared as the
//! strings they decode to, so `"a"` and `"\u0061"` are one name. The service holds the requests it
//! receives to the same rule.
//!
//! One more text says two things at once, in a build that has `serde_json`'s `raw_value` feature.
//! Read as `serde_json::Value`, an object whose first member is named
//! `$serde_json::private::RawValue` is read as the JSON text that member's string holds, and the
//! walk sees only a string there. A build without the feature reads the same text as an object
//! with one string member. So [`read`] refuses an object that names it as well, wherever it stands
//! and whatever it holds, and a text is read one way by a build with the feature and by one
//! without. That holds for this feature and for a reader that asks for the library's own value
//! type. The library has a second reserved name under its `arbitrary_precision` feature, which no
//! crate of this workspace turns on and which this walk cannot refuse, because with that feature
//! every number reaches it under that name. A caller that parses the content of a string member
//! again needs a check of its own.
//!
//! Every service client in this crate reads an answer through [`read`], and so does the host where
//! it reads the gateway's answers itself. A test in this module walks the service modules and fails
//! when one of them decodes JSON text any other way.
//!
//! What a failure says is [`Unreadable`]: which rule the text broke and where, and nothing that was
//! in it. An answer carries whatever answered, and a message that quoted it would print it.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;

use serde::de::{self, DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};

use crate::shown::{Said, Shown};

/// Reads one JSON text as `T`, once no object in it names a member twice or names the member
/// `serde_json` reads as a second text.
///
/// The whole text is walked first, so a repeat anywhere refuses it, in a member `T` never reads as
/// much as in one it does: the text is what the service said, and a text that says two things is
/// not one answer. Only a text that passes is read as `T`.
///
/// # Errors
///
/// Returns [`Unreadable`] when the text is not JSON, when an object in it names one member twice,
/// or when it is not the shape `T` gives it. An object that names the member `serde_json` reads as
/// a second text is not the shape `T` gives it, whatever `T` is.
pub fn read<T: DeserializeOwned>(text: &[u8]) -> Result<T, Unreadable> {
    let named_twice = Cell::new(false);
    let mut walk = serde_json::Deserializer::from_slice(text);
    Distinct {
        named_twice: &named_twice,
    }
    .deserialize(&mut walk)
    .and_then(|()| walk.end())
    .map_err(|error| {
        let fault = Unreadable::from(&error);
        if named_twice.get() {
            Unreadable {
                fault: Fault::NamedTwice,
                ..fault
            }
        } else {
            fault
        }
    })?;
    serde_json::from_slice(text).map_err(|error| Unreadable::from(&error))
}

/// Why a JSON text was not read, in words that carry none of it.
///
/// Which rule the text broke, and the line and column it was found at. Both help somebody
/// diagnosing a mismatch, and neither is anything that travelled. It is also what this crate says
/// about any other JSON failure, through [`crate::shown::Shown::json`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Unreadable {
    fault: Fault,
    line: usize,
    column: usize,
}

/// Which rule a text broke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// The bytes could not be read at all.
    Unread,
    /// The text is not JSON.
    NotJson,
    /// The text ended before its value did.
    EndedEarly,
    /// An object in the text names one member twice.
    NamedTwice,
    /// The text is JSON, and not the shape the caller reads, or an object in it names
    /// [`RESERVED_MEMBER`].
    NotTheShape,
}

impl Unreadable {
    /// Whether the text was refused because an object in it names one member twice.
    #[must_use]
    #[cfg(test)]
    pub fn names_a_member_twice(&self) -> bool {
        self.fault == Fault::NamedTwice
    }
}

impl From<&serde_json::Error> for Unreadable {
    /// The class `serde_json` gives a failure, and its position. Never its message, which quotes
    /// the value it rejected.
    fn from(error: &serde_json::Error) -> Self {
        let fault = match error.classify() {
            serde_json::error::Category::Io => Fault::Unread,
            serde_json::error::Category::Syntax => Fault::NotJson,
            serde_json::error::Category::Data => Fault::NotTheShape,
            serde_json::error::Category::Eof => Fault::EndedEarly,
        };
        Self {
            fault,
            line: error.line(),
            column: error.column(),
        }
    }
}

impl Said for Unreadable {
    fn said(&self) -> Shown {
        let what = match self.fault {
            Fault::Unread => "could not be read",
            Fault::NotJson => "is not JSON",
            Fault::EndedEarly => "ended early",
            Fault::NamedTwice => "names one member of an object twice",
            Fault::NotTheShape => "is not the shape this client reads",
        };
        crate::shown!("it {} at line {} column {}", what, self.line, self.column)
    }
}

crate::display_as_said!(Unreadable);
crate::debug_as_display!(Unreadable);

impl std::error::Error for Unreadable {}

/// The member name that `serde_json`, built with its `raw_value` feature, reads as a second JSON
/// text: an object whose first member has this name is read as the text that member's string
/// holds. No service writes it, and the library does not export it, so a test holds it to the
/// library.
const RESERVED_MEMBER: &str = "$serde_json::private::RawValue";

/// One JSON value of any kind, walked for an object that names a member twice or names
/// [`RESERVED_MEMBER`].
///
/// The walk keeps the names of the objects it is inside and nothing else. A repeated name is set in
/// `named_twice` as well as returned as an error, because the error `serde_json` hands back is one
/// of its own and says nothing of which rule it was. The reserved name is returned as an error
/// alone, which `serde_json` classes as a text that is not the shape read.
#[derive(Clone, Copy)]
struct Distinct<'a> {
    named_twice: &'a Cell<bool>,
}

impl<'de> DeserializeSeed<'de> for Distinct<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Distinct<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        while items.next_element_seed(self)?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut members: A) -> Result<(), A::Error> {
        // A name is read as the string it decodes to, so two spellings of one name are one name.
        let mut names = BTreeSet::new();
        while let Some(name) = members.next_key::<String>()? {
            // The library reads only a first member so. This refuses the name at any place among
            // the members, so a later release that reads it elsewhere finds the text refused.
            if name == RESERVED_MEMBER {
                return Err(de::Error::custom(
                    "an object names a member read as a second text",
                ));
            }
            if !names.insert(name) {
                self.named_twice.set(true);
                return Err(de::Error::custom("an object names one member twice"));
            }
            members.next_value_seed(self)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::services::rendering::NEVER_RENDERED;

    /// Decodes of JSON text under `services/` that read no answer, each named by the file it is in
    /// and the code that makes it. Each must still be there, once, so an exception cannot outlive
    /// the code it excused.
    const NOT_AN_ANSWER: [(&str, &str); 4] = [
        // A header value this client sends, which is not JSON at all.
        (
            "http.rs",
            "reqwest::header::HeaderValue::from_str(header.value)",
        ),
        // The sign-in this device stored.
        (
            "account.rs",
            "let document: GrantDocument = serde_json::from_slice(bytes)",
        ),
        // The revocations this device keeps until the service acknowledges them.
        (
            "account.rs",
            "let document: PendingDocument = serde_json::from_slice(bytes.expose())",
        ),
        // The record of a deletion this device made, kept until the removal is done.
        (
            "account/deletion.rs",
            "serde_json::from_slice::<Record>(bytes.expose())",
        ),
    ];

    /// The names `serde_json`'s deserializer is reached by: its three decoders and the constructors
    /// they are built on. `from_str` is also how `FromStr` is reached, which `serde_json::Value`
    /// implements, and the other way to it, `parse`, is held by [`PARSED_INTO`].
    const DECODERS: [&str; 5] = [
        "from_slice",
        "from_str",
        "from_reader",
        "Deserializer::new",
        "StreamDeserializer",
    ];

    /// The types a service module parses text into. None of them is JSON. A `parse` into any other
    /// type, or into one the compiler infers, fails the walk: `Value` implements `FromStr`, and an
    /// inferred type or another name for it could be it.
    const PARSED_INTO: [&str; 8] = [
        "u32",
        "u64",
        "Uuid",
        "DeviceId",
        "ProxyUrl",
        "jiff::Timestamp",
        "std::net::Ipv4Addr",
        "std::net::Ipv6Addr",
    ];

    /// Where `name` is a whole word in `code`: nothing that could be part of a name before it, and,
    /// when it ends in a character a name can hold, nothing that could continue it after.
    fn words<'a>(code: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
        let part = |character: char| character.is_alphanumeric() || character == '_';
        code.match_indices(name)
            .map(|(at, _)| at)
            .filter(move |&at| {
                let joined_before = code[..at].chars().next_back().is_some_and(part);
                let joined_after = name.chars().next_back().is_some_and(part)
                    && code[at + name.len()..].chars().next().is_some_and(part);
                !joined_before && !joined_after
            })
    }

    /// Every way `code` decodes JSON text round [`read`]: a name in [`DECODERS`], and a call of
    /// `parse`, as a method or by its path, that does not name a type in [`PARSED_INTO`]. The word
    /// in a message is not a call, and `Url::parse` reads an address, not JSON.
    fn decodes_in(code: &str) -> Vec<String> {
        let mut found: Vec<String> = DECODERS
            .into_iter()
            .filter(|name| words(code, name).next().is_some())
            .map(str::to_owned)
            .collect();
        for at in words(code, "parse") {
            let called = code[..at].ends_with('.') || code[..at].ends_with("::");
            if !called || code[..at].ends_with("Url::") {
                continue;
            }
            let target = code[at + "parse".len()..]
                .strip_prefix("::<")
                .and_then(|rest| rest.split_once('>'))
                .map(|(target, _)| target);
            if !target.is_some_and(|target| PARSED_INTO.contains(&target)) {
                found.push(code[at..].chars().take(48).collect());
            }
        }
        found
    }

    /// What a source holds outside its tests, without its comments and with its layout taken out.
    ///
    /// A file's tests are its last item, `#[cfg(test)] mod tests`, which clippy's
    /// `items_after_test_module` holds every file to, so everything from there on is left out. A
    /// comment line names things rather than calling them, and the rest is read with every run of
    /// white space as one space, so a call split across lines reads as one.
    fn product_code(source: &str) -> String {
        source
            .split("\n#[cfg(test)]\nmod tests {")
            .next()
            .unwrap_or(source)
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The file that declares the test module `relative` is part of, when it is part of one: a
    /// `tests.rs`, or a file under a `tests` directory, belongs to the module its parent declares.
    fn declared_by_test_module(relative: &Path) -> Option<PathBuf> {
        let parts: Vec<_> = relative.components().collect();
        let at = parts
            .iter()
            .position(|part| part.as_os_str() == "tests" || part.as_os_str() == "tests.rs")?;
        Some(match at {
            0 => PathBuf::from("mod.rs"),
            _ => {
                let parent: PathBuf = parts[..at].iter().collect();
                parent.with_extension("rs")
            }
        })
    }

    /// Every Rust source in one directory and the directories under it, read whole.
    fn rust_sources(directory: &Path) -> Vec<(PathBuf, String)> {
        let mut sources = Vec::new();
        let mut pending = vec![directory.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).expect("a directory of the module") {
                let path = entry.expect("an entry of the module").path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let source = std::fs::read_to_string(&path).expect("a source of the module");
                    sources.push((path, source));
                }
            }
        }
        sources
    }

    /// KR-REQ-04.19: every service module reads an answer through [`read`], and this is what keeps
    /// that true.
    ///
    /// JSON text becomes a value in one of two ways: through `serde_json`'s deserializer, reached
    /// by a name in [`DECODERS`], or through `FromStr`, which `serde_json::Value` implements and
    /// `from_str` or `parse` reaches. So every file under `services/` but this one is read for those
    /// names, and for a `parse` that does not name one of the types in [`PARSED_INTO`], and one
    /// found there fails this test whatever it decodes. The exceptions read this device's own
    /// stored files, or no JSON at all, and each is named by its code in [`NOT_AN_ANSWER`].
    ///
    /// Tests are left out: a file's own tests are its last item, and a module declared under
    /// `#[cfg(test)]` is test code whole, which is checked where it is declared. The directory is
    /// walked rather than listed, so a file added to the module is read the day it arrives.
    #[test]
    fn nothing_but_this_reader_decodes_the_text_of_an_answer() {
        let services = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/services");
        let reader = services.join("json.rs");
        let sources = rust_sources(&services);
        assert!(
            sources.iter().any(|(path, _)| path == &reader),
            "the reader is where this expects it: {}",
            reader.display()
        );
        assert!(
            sources.len() >= 10,
            "the service modules are there to be read: {}",
            services.display()
        );

        let mut excused = [0; NOT_AN_ANSWER.len()];
        for (path, source) in &sources {
            if path == &reader {
                continue;
            }
            let relative = path.strip_prefix(&services).expect("a file of the module");
            if let Some(declaring) = declared_by_test_module(relative) {
                let parent = std::fs::read_to_string(services.join(&declaring))
                    .expect("the file that declares a test module");
                assert!(
                    parent.contains("#[cfg(test)]\nmod tests;"),
                    "{} is read as test code, so {} declares it under #[cfg(test)]",
                    relative.display(),
                    declaring.display()
                );
                continue;
            }
            let mut code = product_code(source);
            for (index, (file, excuse)) in NOT_AN_ANSWER.into_iter().enumerate() {
                if relative == Path::new(file) {
                    assert_eq!(
                        code.matches(excuse).count(),
                        1,
                        "{file} still holds, once, the decode it is excused for: {excuse}"
                    );
                    code = code.replacen(excuse, "", 1);
                    excused[index] += 1;
                }
            }
            let found = decodes_in(&code);
            assert!(
                found.is_empty(),
                "{} decodes JSON text round the one reader of an answer: {found:?}",
                relative.display()
            );
        }
        assert_eq!(
            excused,
            [1; NOT_AN_ANSWER.len()],
            "every exception names a file that is still there"
        );
    }

    /// KR-REQ-04.19: the control for the walk above. Each way of decoding text is seen, and a name
    /// that only ends in one of them, a comment that mentions one, and a parse into a scalar or an
    /// address are not.
    #[test]
    fn the_walk_finds_a_decode_however_it_is_written() {
        for written in [
            "let envelope: Envelope = serde_json::from_slice(&answer.body)?;",
            "let envelope = serde_json::from_str::<Envelope>(\n    text,\n)?;",
            "use serde_json::{from_slice as decode, Value};",
            "serde_json::from_reader(std::io::Cursor::new(bytes))",
            "let mut walk = serde_json::Deserializer::new(serde_json::de::SliceRead::new(bytes));",
            "let pages = serde_json::StreamDeserializer::<_, Page>::new(read);",
            "let value: serde_json::Value = text.parse()?;",
            "let value = text.parse::<Value>()?;",
            "let value = str::parse::<serde_json::Value>(text)?;",
            "let values = texts.iter().map(|text| text.parse::<Json>());",
            "let values: Vec<Value> = texts.iter().filter_map(|text| str::parse(text).ok()).collect();",
            "let value = texts\n    .first()\n    .and_then(|text| text\n        .parse()\n        .ok());",
            "let value = Value::from_str(text)?;",
            "let value = <Value as FromStr>::from_str(text)?;",
        ] {
            assert!(!decodes_in(&product_code(written)).is_empty(), "{written}");
        }
        for innocent in [
            "buffer.extend_from_slice(&chunk);",
            "/// Reads it with `serde_json::from_slice`.",
            "    // serde_json::from_str would quote the text",
            "let value = serde_json::from_value(data)?;",
            "fn product() {}\n#[cfg(test)]\nmod tests {\n    let _ = serde_json::from_slice(b\"{}\");\n}",
            "let seconds = text.parse::<u64>()?;",
            "let address = host.parse::<std::net::Ipv6Addr>()?;",
            "let origin = url::Url::parse(origin)?;",
            "let parsed = parsed_before + 1;",
            "let origin = Url::parse(ORIGIN).expect(\"the pinned origin and path parse\");",
            "let figure = u64::from_str_radix(text, 16)?;",
        ] {
            assert!(decodes_in(&product_code(innocent)).is_empty(), "{innocent}");
        }
    }

    fn refused(text: &str) -> Unreadable {
        read::<serde_json::Value>(text.as_bytes()).expect_err(text)
    }

    /// KR-REQ-04.19: a text that names one member twice, in any object at any depth, is refused,
    /// and two spellings of one name are one name.
    #[test]
    fn a_text_that_names_a_member_twice_is_refused_at_any_depth() {
        for text in [
            r#"{"a":1,"a":1}"#,
            r#"{"a":1,"b":2,"a":3}"#,
            r#"{"data":{"recovery_id":null,"recovery_id":"x"}}"#,
            r#"[{"ok":true},{"ok":true,"ok":false}]"#,
            r#"{"outer":[[{"inner":{"deep":1,"deep":2}}]]}"#,
            // Two spellings of one name are one name, whichever way round.
            r#"{"a":1,"\u0061":2}"#,
            r#"{"\u0061":1,"a":2}"#,
            r#"{"A":2,"\u0041":{}}"#,
            r#"{"\ud834\udd1e":1,"𝄞":2}"#,
            r#"{"a\nb":1,"a\u000ab":2}"#,
        ] {
            let fault = refused(text);
            assert!(fault.names_a_member_twice(), "{text}: {fault}");
        }
    }

    /// KR-REQ-04.19: the controls for the test above.
    #[test]
    fn names_that_are_not_one_name_or_are_in_two_objects_are_read() {
        // The controls: a name is one only within one object, and only as the string it decodes to.
        for text in [
            r#"{"a":1,"\u0041":2}"#,
            r#"{"a":{"a":1},"b":{"a":2}}"#,
            r#"[{"a":1},{"a":2}]"#,
            r#"{"a ":1,"a":2}"#,
            r#"{"a":"a","b":"a"}"#,
            "{}",
            "[]",
            "null",
            r#"{"n":-1,"f":1.5e3,"t":true,"s":"\"quoted\""}"#,
        ] {
            read::<serde_json::Value>(text.as_bytes()).expect(text);
        }
    }

    /// KR-REQ-04.19: the text is refused whole, whether or not the shape it is read as names the
    /// member it repeats.
    #[test]
    fn a_repeat_in_a_member_the_shape_never_reads_still_refuses_the_text() {
        #[derive(Debug, serde::Deserialize)]
        struct Shape {
            #[allow(dead_code, reason = "read only to give the text a shape")]
            read: u8,
        }
        // A derived shape ignores a member it does not name, so on its own it would read this.
        assert!(serde_json::from_str::<Shape>(r#"{"read":1,"other":2,"other":3}"#).is_ok());
        let fault = read::<Shape>(br#"{"read":1,"other":2,"other":3}"#).expect_err("repeated");
        assert!(fault.names_a_member_twice(), "{fault}");
        // And one the text names once is read.
        assert_eq!(
            read::<Shape>(br#"{"read":1,"other":2}"#)
                .expect("a shape")
                .read,
            1
        );
    }

    /// KR-REQ-04.19: what a failure says is the rule and the place, and nothing of the text.
    #[test]
    fn a_failure_names_the_rule_and_the_place_and_nothing_of_the_text() {
        let text =
            format!(r#"{{"note":"{NEVER_RENDERED}","{NEVER_RENDERED}":1,"{NEVER_RENDERED}":2}}"#);
        let fault = read::<serde_json::Value>(text.as_bytes()).expect_err("repeated");
        let said = fault.to_string();
        assert!(!said.contains(NEVER_RENDERED), "{said}");
        assert!(!format!("{fault:?}").contains(NEVER_RENDERED));
        assert!(
            said.starts_with("it names one member of an object twice at line 1 column "),
            "{said}"
        );

        #[derive(Debug, serde::Deserialize)]
        struct Shape {
            #[allow(dead_code, reason = "the failure to read it is the subject")]
            member: u8,
        }
        let text = format!(r#"{{"member":"{NEVER_RENDERED}"}}"#);
        let fault = read::<Shape>(text.as_bytes()).expect_err("not the shape");
        assert!(!fault.to_string().contains(NEVER_RENDERED), "{fault}");
        assert!(
            fault
                .to_string()
                .contains("is not the shape this client reads")
        );
        assert!(!fault.names_a_member_twice());

        for (text, what) in [
            ("{", "ended early"),
            (r#"{"a":1} {"a":1}"#, "is not JSON"),
            (r#"{"a":1,}"#, "is not JSON"),
        ] {
            let fault = refused(text);
            assert!(fault.to_string().contains(what), "{text}: {fault}");
            assert!(!fault.names_a_member_twice(), "{text}");
        }
    }

    /// What a text that is not read says, in its `Display` and its `Debug` alike: the rule it broke
    /// and where, and nothing it held.
    #[test]
    fn an_unread_text_says_its_rule_and_its_place() {
        let rejected = serde_json::from_str::<u8>(&format!("\"{NEVER_RENDERED}\""))
            .expect_err("a string is not a number");
        let said = Unreadable::from(&rejected);
        assert_eq!(
            said.to_string(),
            "it is not the shape this client reads at line 1 column 28"
        );
        assert_eq!(
            format!("{said:?}"),
            "Unreadable(\"it is not the shape this client reads at line 1 column 28\")"
        );
        let twice = read::<serde_json::Value>(b"{\"a\":1,\"a\":2}").expect_err("a repeated name");
        assert_eq!(
            twice.to_string(),
            "it names one member of an object twice at line 1 column 10"
        );
    }

    /// The text that passes a walk which sees only a string where the library reads a second text:
    /// the reserved member first, and in its string an object that names a member twice.
    fn second_text() -> String {
        format!(r#"{{"{RESERVED_MEMBER}":"{{\"a\":1,\"a\":2}}"}}"#)
    }

    /// A text refused for the reserved member: it is JSON and no shape a client reads, and it is
    /// not read as a repeated name.
    fn assert_refused_as_reserved(text: &str) {
        let fault = refused(text);
        assert_eq!(fault.fault, Fault::NotTheShape, "{text}: {fault}");
    }

    /// KR-REQ-04.19: the name this reader refuses is the one the library reads as a second text.
    ///
    /// The library does not export it, so this holds the constant to the library. The test build of
    /// this crate has `raw_value` through a dependency, and there an object whose first member has
    /// the name is read as the text in its string. A name one character longer is only a name.
    #[test]
    fn the_reserved_member_is_the_name_the_library_reads_as_a_second_text() {
        let inner = r#"{"a":1,"a":2}"#;
        let library = serde_json::from_str::<serde_json::Value>(&second_text()).expect("JSON");
        assert_eq!(
            library,
            serde_json::json!({ "a": 2 }),
            "the library did not read the member as a second text: this build needs its raw_value feature"
        );
        let longer = format!("{RESERVED_MEMBER}s");
        let text = format!(r#"{{"{longer}":"{{\"a\":1,\"a\":2}}"}}"#);
        let library = serde_json::from_str::<serde_json::Value>(&text).expect("JSON");
        assert_eq!(library.as_object().map(serde_json::Map::len), Some(1));
        assert_eq!(
            library
                .get(longer.as_str())
                .and_then(serde_json::Value::as_str),
            Some(inner)
        );
    }

    /// KR-REQ-04.19: a text whose first member is the reserved member, and whose string holds a
    /// second text that names a member twice, is refused as a text that is not the shape read.
    #[test]
    fn a_text_that_names_the_reserved_member_first_is_refused() {
        let text = second_text();
        let outcome = read::<serde_json::Value>(text.as_bytes());
        assert!(outcome.is_err(), "{text} was read as {outcome:?}");
        let fault = outcome.expect_err("refused");
        assert_eq!(fault.fault, Fault::NotTheShape, "{fault}");
    }

    /// KR-REQ-04.19: the reserved member is refused wherever it stands among an object's members,
    /// and whatever it holds.
    #[test]
    fn the_reserved_member_is_refused_after_other_members_and_whatever_it_holds() {
        for text in [
            format!(r#"{{"a":1,"{RESERVED_MEMBER}":"{{}}"}}"#),
            format!(r#"{{"a":1,"b":[],"{RESERVED_MEMBER}":"{{\"a\":1,\"a\":2}}"}}"#),
            // The next four hold a number, null, a plain string and an array. With the feature on
            // the library itself refuses them, so they test this walk only in a build without it.
            format!(r#"{{"{RESERVED_MEMBER}":1,"a":1}}"#),
            format!(r#"{{"{RESERVED_MEMBER}":null}}"#),
            format!(r#"{{"{RESERVED_MEMBER}":"text"}}"#),
            format!(r#"{{"{RESERVED_MEMBER}":[]}}"#),
            format!(r#"{{"x":0,"{RESERVED_MEMBER}":{{"b":1}}}}"#),
        ] {
            assert_refused_as_reserved(&text);
        }
    }

    /// KR-REQ-04.19: the reserved member is refused inside an array and inside another object, at
    /// any depth.
    #[test]
    fn the_reserved_member_is_refused_at_any_depth() {
        for text in [
            format!(r#"[{{"{RESERVED_MEMBER}":"{{}}"}}]"#),
            format!(r#"{{"outer":{{"{RESERVED_MEMBER}":"{{}}"}}}}"#),
            format!(r#"{{"outer":[[{{"inner":{{"{RESERVED_MEMBER}":"{{\"a\":1,\"a\":2}}"}}}}]]}}"#),
            format!(r#"[1,[{{"a":{{"b":1,"{RESERVED_MEMBER}":2}}}}]]"#),
        ] {
            assert_refused_as_reserved(&text);
        }
    }

    /// KR-REQ-04.19: an escaped spelling of the reserved member is the same name, to the library
    /// and here.
    ///
    /// The escapes are made here, and each text is checked to hold one: a JSON escape is a
    /// backslash, `u` and four hexadecimal digits, and a text that a tool had decoded to the plain
    /// name would test nothing.
    #[test]
    fn an_escaped_spelling_of_the_reserved_member_is_refused() {
        let backslash = char::from(92_u8);
        let escape = |character: char| format!("{backslash}u{:04x}", u32::from(character));
        let escape_start = format!("{backslash}u");
        let names = [
            // The first character escaped.
            format!("{}{}", escape('$'), &RESERVED_MEMBER[1..]),
            // A later character escaped.
            format!(
                "{}{}awValue",
                &RESERVED_MEMBER[..RESERVED_MEMBER.len() - "RawValue".len()],
                escape('R')
            ),
            // Every character escaped.
            RESERVED_MEMBER.chars().map(escape).collect::<String>(),
        ];
        for name in &names {
            let first = format!(r#"{{"{name}":"{{\"a\":1,\"a\":2}}"}}"#);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&first).expect("JSON"),
                serde_json::json!({ "a": 2 }),
                "the library did not read {name} as the reserved member"
            );
            // The member first, later among the members, and inside an array.
            for text in [
                first,
                format!(r#"{{"a":1,"{name}":"{{}}"}}"#),
                format!(r#"{{"a":[{{"{name}":0}}]}}"#),
            ] {
                assert!(
                    text.contains(&escape_start) && !text.contains(RESERVED_MEMBER),
                    "{text} holds no JSON escape, or spells the name plainly: it tests no escaped spelling"
                );
                assert_refused_as_reserved(&text);
            }
        }
    }

    /// KR-REQ-04.19: the refusal is exact. The reserved name as a string value, and a member whose
    /// name only begins with it, ends with it or is a part of it, are read as the library reads
    /// them.
    #[test]
    fn the_reserved_name_as_a_value_or_as_part_of_another_name_is_read() {
        let shorter = &RESERVED_MEMBER[..RESERVED_MEMBER.len() - 1];
        for text in [
            format!(r#"{{"a":"{RESERVED_MEMBER}"}}"#),
            format!(r#"["{RESERVED_MEMBER}",{{"b":["{RESERVED_MEMBER}"]}}]"#),
            format!(r#""{RESERVED_MEMBER}""#),
            format!(r#"{{"{RESERVED_MEMBER}s":1}}"#),
            format!(r#"{{"{RESERVED_MEMBER} ":1}}"#),
            format!(r#"{{"x{RESERVED_MEMBER}":1}}"#),
            format!(r#"{{"{shorter}":1}}"#),
            r#"{"$serde_json::private":{"RawValue":1}}"#.to_owned(),
        ] {
            assert_eq!(
                read::<serde_json::Value>(text.as_bytes()).expect(&text),
                serde_json::from_str::<serde_json::Value>(&text).expect(&text),
                "{text}"
            );
        }
    }
}
