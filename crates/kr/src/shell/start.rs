// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The start files that get our line. Which ones, and what the line says, a shell's plugin answers.
//! What stands in them already stays here: no plugin gets to see it.

use super::{block, files, system};
use crate::paths;
use crate::setup::traces;
use crate::shells::{Shell, plain};
use kr_plugin_api::call::StartFile;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A shell and what it reads when it starts.
pub struct Start {
    pub shell: Shell,
    /// The names of all that read the same files: sh, dash.
    kinds: Vec<String>,
    files: Vec<StartFile>,
    /// One of them there says that the person uses this shell.
    #[cfg_attr(windows, allow(dead_code))]
    signs: Vec<PathBuf>,
}

/// Every shell that we have lines for on this system.
fn all() -> io::Result<Vec<Start>> {
    let mut all: Vec<Start> = Vec::new();
    for shell in Shell::all() {
        let (files, signs) = ask(&shell)?;
        if files.is_empty() {
            continue;
        }
        let signs = signs.into_iter().map(PathBuf::from).collect();
        let kind = shell.kind().to_owned();
        match all.iter_mut().find(|start| start.shell == shell && start.files == files) {
            Some(start) => start.kinds.push(kind),
            None => all.push(Start { kinds: vec![kind], shell, files, signs }),
        }
    }
    Ok(all)
}

/// The shells that this person has, and the one that they are in, however little they have set
/// it up.
pub fn wanted(current: Option<&Shell>) -> io::Result<Vec<Start>> {
    let current =
        |start: &Start| current.is_some_and(|shell| start.shell.joins() && start.is(shell));
    Ok(all()?.into_iter().filter(|start| system::uses(start) || current(start)).collect())
}

impl Start {
    /// Whether this shell reads these files.
    pub fn is(&self, shell: &Shell) -> bool {
        self.shell == *shell && self.kinds.iter().any(|kind| kind == shell.kind())
    }

    #[cfg(unix)]
    pub fn kinds(&self) -> &[String] {
        &self.kinds
    }

    #[cfg(unix)]
    pub fn signs(&self) -> &[PathBuf] {
        &self.signs
    }

    /// Adds the lines. Doing it twice changes nothing.
    pub fn add(&self) -> io::Result<()> {
        files::write_files()?;
        system::prepare(&self.shell)?;
        for file in &self.files {
            let Some((path, _)) = place(file)? else { continue };
            let missing = traces::missing_above(&path);
            put(file)?;
            traces::note_made(&missing);
            traces::note_lines(&path);
        }
        Ok(())
    }

    /// What a person types in a window that is open already, to get what a new one gets.
    pub fn read_again(&self) -> Option<String> {
        // Of two with the lines the second is for a login, as a window is where there are two.
        let paths = self.files.last()?.paths.iter().map(Path::new);
        let there = paths.clone().find(|path| path.exists()).or_else(|| paths.clone().next())?;
        self.shell.read_again(&typed(there, &self.shell))
    }
}

/// What the shell's plugin says of its start files, and of what tells that a person uses it.
fn ask(shell: &Shell) -> io::Result<(Vec<StartFile>, Vec<String>)> {
    let mut folders = BTreeMap::new();
    #[cfg(windows)]
    folders.insert("documents".to_owned(), text(&system::documents()?)?);
    for (name, folder) in [("home", paths::home()), ("root", paths::root())] {
        folders.insert(name.to_owned(), text(&folder)?);
    }
    let facts = shell.facts();
    let env = facts.env.iter().chain(facts.tells.keys()).filter_map(|name| {
        let set = std::env::var(name).ok().filter(|value| !value.is_empty());
        let told = || tells(shell, facts.tells.get(name)?);
        Some((name.clone(), set.or_else(told)?))
    });
    shell.start_files(folders, env.collect()).ok_or_else(|| no_answer(shell))
}

/// What the shell itself prints when it runs with these arguments, behind the last zero byte.
fn tells(shell: &Shell, args: &[String]) -> Option<String> {
    let mut asked = Command::new(shell.kind())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + Duration::from_secs(5);
    while asked.try_wait().ok()?.is_none() {
        if Instant::now() > until {
            let _ = asked.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let said = asked.wait_with_output().ok()?.stdout;
    let value = said.rsplit(|&byte| byte == 0).next()?;
    String::from_utf8(value.to_vec()).ok().filter(|value| !value.is_empty())
}

pub fn no_answer(shell: &Shell) -> io::Error {
    io::Error::other(format!("the plugin for {} gave no answer", shell.name()))
}

pub fn text(path: &Path) -> io::Result<String> {
    let text = path.to_str().map(ToOwned::to_owned);
    text.ok_or_else(|| io::Error::other(format!("{} isn't a name in UTF-8", path.display())))
}

/// A path as a person can type it: with `~` for the home folder, or else in quotes.
pub fn typed(path: &Path, shell: &Shell) -> String {
    let below = path.strip_prefix(paths::home()).ok().and_then(Path::to_str);
    match below.map(|below| below.replace('\\', "/")) {
        Some(below) if plain(&below) => format!("~/{below}"),
        _ => {
            let path = path.to_string_lossy();
            shell.quote(&path).unwrap_or_else(|| path.into_owned())
        }
    }
}

/// Puts the line into the file that it belongs in.
pub fn put(file: &StartFile) -> io::Result<()> {
    match place(file)? {
        Some((path, line)) => block::add(&path, line.as_bytes(), file),
        None => Ok(()),
    }
}

/// The same where our lines are already. Another file stays as it is.
fn renew(file: &StartFile) -> io::Result<()> {
    match place(file)? {
        Some((path, _)) if block::is_in(&path)? => put(file),
        _ => Ok(()),
    }
}

/// Where the line goes, and which one. None: this file loads another one that has our line.
fn place(file: &StartFile) -> io::Result<Option<(PathBuf, &str)>> {
    let paths = file.paths.iter().map(PathBuf::from);
    let Some(there) = paths.clone().find(|path| path.exists()) else {
        let line = file.made.as_ref().unwrap_or(&file.line);
        return Ok(paths.clone().next().map(|first| (first, line.as_str())));
    };
    if !file.unless.is_empty() {
        let text = String::from_utf8_lossy(&fs::read(&there)?).into_owned();
        if file.unless.iter().any(|says| text.contains(says)) {
            return Ok(None);
        }
    }
    Ok(Some((there, &file.line)))
}

/// After an update: the lines as this version writes them, where they are already. An installation
/// from before 31 December 2026 has no note of where they are, and gets it here. Another `KR_HOME`
/// shares the start files, so only the real one does this.
pub fn refresh() -> io::Result<()> {
    if std::env::var_os("KR_HOME").is_some() {
        return Ok(());
    }
    for start in all()? {
        for file in &start.files {
            renew(file)?;
            for path in file.paths.iter().map(Path::new) {
                if block::is_in(path).unwrap_or(false) {
                    traces::note_lines(path);
                }
            }
        }
    }
    Ok(())
}

/// Takes the lines out again, also of files that no shell reads any more, and leaves the rest of
/// each as it was. Says what it couldn't do.
pub fn remove() -> Result<(), Vec<String>> {
    let mut paths = traces::with_lines();
    let mut failed = Vec::new();
    match all() {
        Ok(all) => {
            let files = all.into_iter().flat_map(|start| start.files);
            paths.extend(files.flat_map(|file| file.paths).map(PathBuf::from));
        }
        Err(error) => failed.push(error.to_string()),
    }
    paths.sort();
    paths.dedup();
    for path in paths {
        if let Err(error) = block::remove(&path) {
            failed.push(format!("{}: {error}", path.display()));
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(failed) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(folder: &Path, line: &str) -> StartFile {
        StartFile {
            paths: ["first", "second"].map(|name| text(&folder.join(name)).unwrap()).to_vec(),
            line: line.to_owned(),
            made: Some("loads the other".to_owned()),
            unless: vec!["loads the other".to_owned()],
            after: Vec::new(),
            ends: None,
        }
    }

    #[test]
    fn the_line_goes_into_the_one_file_that_the_shell_reads() {
        let folder = std::env::temp_dir().join(format!("kr-start-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (first, second) = (folder.join("first"), folder.join("second"));
        let read = |path: &Path| fs::read_to_string(path).unwrap();

        // None is there: the first is made, and doing it again changes nothing.
        put(&file(&folder, "one")).unwrap();
        put(&file(&folder, "one")).unwrap();
        assert!(!second.exists() && read(&first).contains("\nloads the other\n"));
        fs::remove_file(&first).unwrap();

        // An update makes no file, and leaves one without our lines alone.
        renew(&file(&folder, "one")).unwrap();
        assert!(!first.exists());
        fs::write(&second, "mine\n").unwrap();
        renew(&file(&folder, "one")).unwrap();
        assert_eq!(read(&second), "mine\n");

        // The second is there, so a new first one would hide it.
        put(&file(&folder, "one")).unwrap();
        assert!(!first.exists() && read(&second).contains("\none\n"));
        renew(&file(&folder, "two")).unwrap();
        let now = read(&second);
        assert!(now.contains("\ntwo\n") && !now.contains("\none\n"), "{now}");
        assert!(now.ends_with("\nmine\n"), "{now}");
        fs::remove_dir_all(&folder).unwrap();
    }
}
