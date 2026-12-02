//! The command line, as `scripts/cli-census.sh` crawls it from a built `kr`.
//!
//! A crawl is the text the script prints: a first line that names the commit the binary was built
//! from, and then one line for every command path, flag and argument, each of three columns
//! separated by a tab:
//!
//! ```text
//! == crawl commit <commit> binary-sha256 <sha256> platform <triple> profile <release|debug> width <none|n>
//! command TAB <command path> TAB -
//! option TAB <command path> <flag> TAB <short form> TAB <value name> TAB <default>
//! argument TAB <command path> <name> TAB - TAB - TAB <default>
//! ```
//!
//! A line is keyed by its first two columns, and its third column, which is the rest of the line,
//! is what the key holds. The census prints a line for a key that one crawl has and the other has
//! not, and for a key whose rest differs, a changed default among them. It reads no `kr`: the
//! crawls are two files that a build made at each commit. Two crawls are compared only when they
//! come from one platform, one profile and one width, and from two binaries.

use std::collections::BTreeMap;

/// The two crawl files a census is given.
pub struct Crawls {
    /// The crawl of `kr` at the base.
    pub base: std::path::PathBuf,
    /// The crawl of `kr` at the head.
    pub head: std::path::PathBuf,
}

/// What the first line of a crawl says about the build that made it.
pub struct Header {
    /// The full commit the binary was built from.
    pub commit: String,
    /// The digest of the binary that was crawled.
    pub binary_sha256: String,
    /// The target platform of the build.
    pub platform: String,
    /// `release` or `debug`.
    pub profile: String,
    /// `none` or the number of columns the help was wrapped at.
    pub width: String,
}

/// What a crawl file holds.
pub struct Crawl {
    pub header: Header,
    /// What each key holds, by the key `<kind> <identity>`.
    pub rows: BTreeMap<String, String>,
}

/// A key that the two crawls hold differently.
pub struct Difference<'a> {
    pub key: &'a str,
    /// What the base crawl holds, when it holds the key.
    pub before: Option<&'a str>,
    /// What the head crawl holds, when it holds the key.
    pub after: Option<&'a str>,
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Reads the first line: its words in their places, a full commit and a full digest, a profile that
/// is `release` or `debug`, and a width that is `none` or a number.
fn read_header(line: &str) -> Result<Header, String> {
    let words: Vec<&str> = line.split(' ').collect();
    let [
        "==",
        "crawl",
        "commit",
        commit,
        "binary-sha256",
        digest,
        "platform",
        platform,
        "profile",
        profile,
        "width",
        width,
    ] = words[..]
    else {
        return Err(format!("its first line is not a crawl's: {line:?}"));
    };
    let plain = |word: &str| !word.is_empty() && !word.contains(char::is_whitespace);
    if !is_hex(commit, 40)
        || !is_hex(digest, 64)
        || !plain(platform)
        || !matches!(profile, "release" | "debug")
        || !(width == "none" || (!width.is_empty() && width.bytes().all(|b| b.is_ascii_digit())))
    {
        return Err(format!("its first line is not a crawl's: {line:?}"));
    }
    Ok(Header {
        commit: commit.to_owned(),
        binary_sha256: digest.to_owned(),
        platform: platform.to_owned(),
        profile: profile.to_owned(),
        width: width.to_owned(),
    })
}

/// Reads the text of a crawl file.
///
/// # Errors
///
/// Says what the crawl lacks or holds twice: the first line, a column of a line, the line of the
/// command `kr` itself, or a key that two lines share.
pub fn parse(text: &str) -> Result<Crawl, String> {
    let mut lines = text.lines();
    let header = read_header(lines.next().unwrap_or_default())?;
    let mut rows = BTreeMap::new();
    for line in lines {
        let mut columns = line.splitn(3, '\t');
        let (Some(kind), Some(identity), Some(detail)) =
            (columns.next(), columns.next(), columns.next())
        else {
            return Err(format!("a line has no three columns: {line:?}"));
        };
        // A command has one cell of detail, and an option or an argument has three.
        let cells = detail.split('\t').count();
        let shaped = match kind {
            "command" => detail == "-",
            "option" | "argument" => cells == 3 && detail.split('\t').all(|cell| !cell.is_empty()),
            _ => false,
        };
        if !shaped || identity.is_empty() {
            return Err(format!(
                "a line is not a command, an option or an argument: {line:?}"
            ));
        }
        if rows
            .insert(format!("{kind} {identity}"), detail.to_owned())
            .is_some()
        {
            return Err(format!("two lines name {kind} {identity}"));
        }
    }
    if !rows.contains_key("command kr") {
        return Err("it has no line for the command kr".to_owned());
    }
    Ok(Crawl { header, rows })
}

/// Says why two crawls cannot be compared: a platform, a profile or a width that differs, or one
/// binary for two commits. A pair from two platforms can hide a change, as well as show one that is
/// no change.
///
/// # Errors
///
/// Names the first word of the two first lines that differs, or the digest the two share.
pub fn comparable(old: &Crawl, new: &Crawl) -> Result<(), String> {
    let (old, new) = (&old.header, &new.header);
    for (word, before, after) in [
        ("platform", &old.platform, &new.platform),
        ("profile", &old.profile, &new.profile),
        ("width", &old.width, &new.width),
    ] {
        if before != after {
            return Err(format!(
                "the base crawl has {word} {before} and the head crawl {word} {after}"
            ));
        }
    }
    if old.commit != new.commit && old.binary_sha256 == new.binary_sha256 {
        return Err(format!(
            "the two crawls hold one binary ({}) for two commits",
            old.binary_sha256
        ));
    }
    Ok(())
}

/// Every key that `old` and `new` hold differently, in the order of the keys.
pub fn differences<'a>(old: &'a Crawl, new: &'a Crawl) -> Vec<Difference<'a>> {
    let mut keys: Vec<&str> = old
        .rows
        .keys()
        .chain(new.rows.keys())
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let mut found = Vec::new();
    for key in keys {
        let (before, after) = (
            old.rows.get(key).map(String::as_str),
            new.rows.get(key).map(String::as_str),
        );
        match (before, after) {
            (Some(old), Some(new)) if old != new => found.push(Difference { key, before, after }),
            (Some(_), None) => found.push(Difference { key, before, after }),
            (None, Some(_)) => found.push(Difference { key, before, after }),
            _ => {}
        }
    }
    found
}
