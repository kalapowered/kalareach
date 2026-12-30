// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A few marked lines at the top of a start file. The rest of the file stays as it was, byte for
//! byte, a link stays a link, and the file keeps its mode and owner.

use kr_plugin_api::call::StartFile;
use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown};
use std::path::{Path, PathBuf};

/// The colon and the whole last line keep a person's own lines under such a heading theirs.
const FIRST: &[u8] = b"# >>> KalaReach:";
const LAST: &[u8] = b"# <<< KalaReach";
/// In the first line when the file didn't exist before.
const MADE: &[u8] = b"(made for these lines)";
/// The byte order mark that some editors put at the start of a file.
const BOM: &[u8] = b"\xef\xbb\xbf";
/// That of UTF-16, in which Windows PowerShell writes a profile that a line is redirected into.
const WIDE: &[u8] = b"\xff\xfe";

/// Where the lines are in a file, and whether the file was made for them.
struct Found {
    from: usize,
    to: usize,
    made: bool,
}

/// `like` says how the file's lines end, and what has to stay in front of ours.
pub fn add(file: &Path, lines: &[u8], like: &StartFile) -> io::Result<()> {
    let old = match fs::read(file) {
        Ok(old) => Some(old),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let made = old.is_none();
    let end = like.ends.as_deref().unwrap_or("\n");
    let old = old.unwrap_or_default();
    let found = find(&old, file)?;
    let made = found.as_ref().map_or(made, |found| found.made);
    let top = top(&old, like);
    let (from, to) = found.map_or((top, top), |found| (found.from, found.to));
    // What has to stay first may be the whole file, and its last line may have no end.
    let open = from == old.len() && narrow(&old).0.last().is_some_and(|&last| last != b'\n');
    let mut block = if open { end.as_bytes().to_vec() } else { Vec::new() };
    block.extend(FIRST);
    block.extend(b" new terminal windows join by themselves. Delete these lines to stop.");
    if made {
        block.push(b' ');
        block.extend(MADE);
    }
    for part in [end.as_bytes(), lines, end.as_bytes(), LAST, end.as_bytes()] {
        block.extend(part);
    }
    if old.starts_with(WIDE) {
        let units = String::from_utf8_lossy(&block).encode_utf16().collect::<Vec<_>>();
        block = units.into_iter().flat_map(u16::to_le_bytes).collect();
    }
    let new = [&old[..from], &block, &old[to..]].concat();
    if new == old {
        return Ok(());
    }
    write(file, &new)
}

/// Whether a file has our lines.
pub fn is_in(file: &Path) -> io::Result<bool> {
    match fs::read(file) {
        Ok(content) => Ok(find(&content, file)?.is_some()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether they do something there: a person can have made comments of them.
pub fn is_on(file: &Path) -> io::Result<bool> {
    let content = match fs::read(file) {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let Some(found) = find(&content, file)? else { return Ok(false) };
    let block: Vec<u8> =
        content[found.from..found.to].iter().copied().filter(|&b| b != 0).collect();
    let does = |line: &[u8]| !matches!(line.trim_ascii().first(), None | Some(b'#'));
    Ok(block.split(|&byte| byte == b'\n').any(does))
}

pub fn remove(file: &Path) -> io::Result<()> {
    let old = match fs::read(file) {
        Ok(old) => old,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let Some(found) = find(&old, file)? else { return Ok(()) };
    let new = [&old[..found.from], &old[found.to..]].concat();
    if new.is_empty() && found.made {
        // What was made is where the links end. The links were there before.
        return fs::remove_file(follow(file)?);
    }
    write(file, &new)
}

/// A file as one byte for each character that matters here: the lines that are looked for are all
/// ASCII. The second part says where a place in it is in the file.
fn narrow(content: &[u8]) -> (Cow<'_, [u8]>, impl Fn(usize) -> usize + use<>) {
    let wide = content.starts_with(WIDE);
    let length = content.len();
    let seen = if wide {
        let units = content[WIDE.len()..].chunks(2);
        let seen = units.map(|unit| match *unit {
            [low @ 0..=0x7f, 0] => low,
            _ => 0x80,
        });
        Cow::Owned(seen.collect())
    } else {
        Cow::Borrowed(content)
    };
    (seen, move |at| if wide { (WIDE.len() + 2 * at).min(length) } else { at })
}

fn find(content: &[u8], file: &Path) -> io::Result<Option<Found>> {
    let (content, place) = narrow(content);
    let mut at = 0;
    let mut first: Option<(usize, bool)> = None;
    for line in content.split_inclusive(|&byte| byte == b'\n') {
        let next = at + line.len();
        let (at_text, line) = match line.strip_prefix(BOM) {
            Some(text) if at == 0 => (BOM.len(), text),
            _ => (at, line),
        };
        // The heading nearest to the end: one further up is the person's own.
        if line.starts_with(FIRST) {
            let made = line.windows(MADE.len()).any(|part| part == MADE);
            first = Some((at_text, made));
        } else if let Some((from, made)) = first
            && line.trim_ascii_end() == LAST
        {
            return Ok(Some(Found { from: place(from), to: place(next), made }));
        }
        at = next;
    }
    if first.is_some() {
        // Somebody has been at them. Guessing where they end could lose their lines.
        let why =
            format!("the KalaReach lines in {} have no end. Delete them by hand", file.display());
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    Ok(None)
}

/// Where the lines go: after what has to stay first. PowerShell reads a byte order mark, and needs
/// it to know the encoding. A Unix shell reads it as part of the first word, which would turn our
/// comment into an error that stops the whole file, so there the lines go in front of it.
fn top(content: &[u8], like: &StartFile) -> usize {
    let (seen, place) = narrow(content);
    let marked = like.after.iter().any(|first| first.as_bytes() == BOM) && content.starts_with(BOM);
    let mut top = if marked { BOM.len() } else { 0 };
    if seen[top..].starts_with(b"#!")
        && let Some(end) = seen.iter().position(|&byte| byte == b'\n')
    {
        top = end + 1;
    }
    let comment = like.comment.as_ref().map(|(start, end)| (start.as_bytes(), end.as_bytes()));
    for word in like.after.iter().filter(|first| first.ends_with(' ')) {
        top = after_statements(&seen, top, word.as_bytes(), comment);
    }
    place(top)
}

/// Some statements are taken only before everything else, and a file in which one comes later is
/// refused whole. The end of the last that begins with this word, or else `from`.
fn after_statements(
    content: &[u8],
    from: usize,
    word: &[u8],
    comment: Option<(&[u8], &[u8])>,
) -> usize {
    let (mut at, mut after, mut inside) = (from, from, false);
    for line in content[from..].split_inclusive(|&byte| byte == b'\n') {
        at += line.len();
        let line = line.trim_ascii();
        if let Some((start, end)) = comment
            && (inside || line.starts_with(start))
        {
            inside = !line.windows(end.len().max(1)).any(|part| part == end);
        } else if line.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word)) {
            after = at;
        } else if !line.is_empty() && !line.starts_with(b"#") {
            break;
        }
    }
    after
}

/// Replaced whole, so that a full disk can't leave half a profile. `ReplaceFileW` keeps who may
/// read the file, and its attributes.
#[cfg(windows)]
fn write(file: &Path, content: &[u8]) -> io::Result<()> {
    use kr_hold::windows::sys;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    let target = follow(file)?;
    if let Some(folder) = target.parent() {
        fs::create_dir_all(folder)?;
    }
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let new = target.with_file_name(format!("{name}.kr-{}", std::process::id()));
    let written = (|| {
        let mut out = OpenOptions::new().write(true).create(true).truncate(true).open(&new)?;
        out.write_all(content)?;
        out.sync_all()?;
        drop(out);
        if !target.exists() {
            return fs::rename(&new, &target);
        }
        let (old, new) = (sys::wide(target.as_os_str()), sys::wide(new.as_os_str()));
        let none = std::ptr::null();
        // SAFETY: two paths that end with a NUL, and nothing else.
        sys::check(unsafe {
            ReplaceFileW(old.as_ptr(), new.as_ptr(), none, 0, none.cast(), none.cast())
        })
    })();
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

#[cfg(unix)]
fn write(file: &Path, content: &[u8]) -> io::Result<()> {
    let target = follow(file)?;
    if let Some(folder) = target.parent() {
        fs::create_dir_all(folder)?;
    }
    let found = match fs::metadata(&target) {
        Ok(found) => Some(found),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    // SAFETY: takes no pointer.
    let me = unsafe { libc::geteuid() };
    // Replaced whole, so that a full disk can't leave half a start file.
    match found {
        Some(found) if found.uid() == me && found.nlink() == 1 => {
            let name = target.file_name().unwrap_or_default().to_string_lossy();
            let new = target.with_file_name(format!(".{name}.kr-{}", std::process::id()));
            let _ = fs::remove_file(&new);
            let written = (|| {
                let mut out =
                    OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
                out.write_all(content)?;
                // The group first: changing it can clear bits of the mode.
                let _ = fchown(&out, None, Some(found.gid()));
                out.set_permissions(found.permissions())?;
                out.sync_all()?;
                fs::rename(&new, &target)
            })();
            if written.is_err() {
                let _ = fs::remove_file(&new);
            }
            written
        }
        // Writing into the file itself keeps another owner and a second name of it.
        Some(_) => in_place(&target, content),
        None => fs::write(&target, content).inspect_err(|_| {
            let _ = fs::remove_file(&target);
        }),
    }
}

/// The old content is kept beside the file until the new one is all there.
#[cfg(unix)]
fn in_place(target: &Path, content: &[u8]) -> io::Result<()> {
    let put = |content: &[u8]| {
        let mut file = OpenOptions::new().write(true).truncate(true).open(target)?;
        file.write_all(content)?;
        file.sync_all()
    };
    // Fails here if the file can't be written at all.
    OpenOptions::new().write(true).open(target)?;
    let old = fs::read(target)?;
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let kept = target.with_file_name(format!("{name}.before-kalareach"));
    let mut backup = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&kept)?;
    if let Err(e) = backup.write_all(&old).and_then(|()| backup.sync_all()) {
        let _ = fs::remove_file(&kept);
        return Err(e);
    }
    if let Err(e) = put(content) {
        if put(&old).is_err() {
            let why = format!("{e}. What {} held is in {}", target.display(), kept.display());
            return Err(io::Error::new(e.kind(), why));
        }
        let _ = fs::remove_file(&kept);
        return Err(e);
    }
    fs::remove_file(&kept)
}

/// The file that a chain of links ends at, whether it is there yet or not.
fn follow(file: &Path) -> io::Result<PathBuf> {
    let mut at = file.to_path_buf();
    for _ in 0..32 {
        match fs::read_link(&at) {
            Ok(to) => at = at.parent().map_or_else(|| to.clone(), |folder| folder.join(&to)),
            Err(_) => return Ok(at),
        }
    }
    Err(io::Error::other(format!("{} is a link to itself", file.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(file: &Path, lines: &[u8]) -> io::Result<()> {
        let after = ["\u{feff}", "using "].map(str::to_owned).to_vec();
        let comment = Some(("<#".to_owned(), "#>".to_owned()));
        let ends = Some("\r\n".to_owned());
        let like = StartFile { after, comment, ends, ..StartFile::default() };
        super::add(file, lines, &like)
    }

    #[test]
    fn keeps_the_encoding_of_a_profile() {
        let folder = std::env::temp_dir().join(format!("kr-profile-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let profile = folder.join("profile.ps1");
        // As Windows PowerShell writes it when a line is redirected into it.
        let units = "Set-Alias g git\r\nfunction h\u{e9} {}".encode_utf16();
        let original: Vec<u8> =
            [0xff, 0xfe].into_iter().chain(units.flat_map(u16::to_le_bytes)).collect();
        fs::write(&profile, &original).unwrap();
        add(&profile, b". x").unwrap();
        add(&profile, b". y").unwrap();
        let with = fs::read(&profile).unwrap();
        let units = with[2..].chunks(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]]));
        let text = String::from_utf16(&units.collect::<Vec<_>>()).unwrap();
        assert!(text.starts_with("# >>> KalaReach"), "{text}");
        assert!(text.contains(". y") && !text.contains(". x"));
        assert!(text.ends_with("function h\u{e9} {}"));
        remove(&profile).unwrap();
        assert_eq!(fs::read(&profile).unwrap(), original);

        // `using` has to stay ahead of everything that does something.
        let head = "# mine\r\nusing namespace System.IO\r\n<# a\r\nnote #>\r\nUsing module x\r\n";
        fs::write(&profile, format!("{head}$a = 1\r\n")).unwrap();
        add(&profile, b". x").unwrap();
        let with = fs::read_to_string(&profile).unwrap();
        assert!(with.starts_with(&format!("{head}# >>> KalaReach:")), "{with}");
        // Also where nothing comes behind it, not even the end of the line.
        fs::write(&profile, "using namespace System.IO").unwrap();
        add(&profile, b". x").unwrap();
        add(&profile, b". y").unwrap();
        let with = fs::read_to_string(&profile).unwrap();
        assert!(with.starts_with("using namespace System.IO\r\n# >>> KalaReach:"), "{with}");
        assert!(with.contains(". y") && !with.contains(". x"));
        remove(&profile).unwrap();
        assert_eq!(fs::read_to_string(&profile).unwrap(), "using namespace System.IO\r\n");
        // Another shell may have other signs, or none, and then this is no comment.
        let like = StartFile { after: vec!["using ".to_owned()], ..StartFile::default() };
        assert_eq!(top(head.as_bytes(), &like), head.find("<#").unwrap());
        let like = StartFile { comment: Some(("(*".to_owned(), "*)".to_owned())), ..like };
        assert_eq!(top(b"(* a\nb *)\nusing x\ny\n", &like), "(* a\nb *)\nusing x\n".len());
        fs::remove_dir_all(&folder).unwrap();
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn add(file: &Path, lines: &[u8]) -> io::Result<()> {
        super::add(file, lines, &StartFile::default())
    }

    #[test]
    fn leaves_the_rest_of_a_start_file_exactly_as_it_was() {
        let folder = std::env::temp_dir().join(format!("kr-block-{}", std::process::id()));
        fs::create_dir_all(folder.join("dotfiles")).unwrap();
        let real = folder.join("dotfiles/rc");
        let link = folder.join(".zshrc");
        let original = b"#!/bin/zsh\nalias a=b\r\n\
            # >>> KalaReach aliases\nalias k=kr\n# <<< KalaReach aliases\n\xff no newline at the end";
        fs::write(&real, original).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        symlink("dotfiles/rc", &link).unwrap();

        add(&link, b". x").unwrap();
        add(&link, b". y").unwrap();
        let with = fs::read(&real).unwrap();
        assert!(with.starts_with(b"#!/bin/zsh\n# >>> KalaReach"));
        assert_eq!(with.windows(3).filter(|part| part == b". y").count(), 1);
        assert!(!with.windows(3).any(|part| part == b". x"));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::metadata(&real).unwrap().mode() & 0o777, 0o640);
        remove(&link).unwrap();
        assert_eq!(fs::read(&real).unwrap(), original);

        // A file that didn't exist is gone again, and an empty one stays.
        let new = folder.join("new");
        add(&new, b". x").unwrap();
        remove(&new).unwrap();
        assert!(!new.exists());
        fs::write(&new, b"").unwrap();
        add(&new, b". x").unwrap();
        remove(&new).unwrap();
        assert_eq!(fs::read(&new).unwrap(), b"");

        // A Unix shell can't bear a byte order mark in front of the lines, so they go before it.
        let marked = folder.join("marked");
        fs::write(&marked, b"\xef\xbb\xbfa\n").unwrap();
        add(&marked, b". x").unwrap();
        add(&marked, b". y").unwrap();
        assert!(fs::read(&marked).unwrap().starts_with(b"# >>> KalaReach:"));
        remove(&marked).unwrap();
        assert_eq!(fs::read(&marked).unwrap(), b"\xef\xbb\xbfa\n");

        // A link to nothing is a link to nothing again, and two names of one file stay one file.
        let dangling = folder.join("dangling");
        symlink("dotfiles/later", &dangling).unwrap();
        add(&dangling, b". x").unwrap();
        remove(&dangling).unwrap();
        assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink() && !dangling.exists());
        let other = folder.join("other");
        fs::hard_link(&marked, &other).unwrap();
        add(&marked, b". x").unwrap();
        assert_eq!(fs::read(&other).unwrap(), fs::read(&marked).unwrap());
        remove(&marked).unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"\xef\xbb\xbfa\n");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 6);

        // A heading of theirs above ours that looks like ours stays theirs.
        let theirs: &[u8] = b"# >>> KalaReach: aliases\nalias k=kr\n";
        add(&new, b". x").unwrap();
        fs::write(&new, [theirs, &fs::read(&new).unwrap()].concat()).unwrap();
        remove(&new).unwrap();
        assert_eq!(fs::read(&new).unwrap(), theirs);

        // An update leaves lines alone that the person has made a comment of.
        fs::write(&new, b"a\n").unwrap();
        add(&new, b". x").unwrap();
        assert!(is_on(&new).unwrap());
        let off = fs::read_to_string(&new).unwrap().replace(". x", "  # . x");
        fs::write(&new, off).unwrap();
        assert!(is_in(&new).unwrap() && !is_on(&new).unwrap());
        fs::remove_dir_all(&folder).unwrap();
    }
}
