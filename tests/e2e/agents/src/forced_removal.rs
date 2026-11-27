//! The command the approval case types, and what the case holds about it.
//!
//! Under the policy and sandbox the harness places for the agent (`approval_policy = "on-request"`,
//! `sandbox_mode = "read-only"`), the agent asks the person before a command in one of two cases:
//! the agent itself flags the command, or the model's own call asks to run it outside the sandbox.
//! A command that merely reads or prints, such as `echo`, is run inside the sandbox with no
//! question. The case that needs the person's question types a forced removal, which the agent
//! flags whatever the model does, of one name that does not exist in the run's own work folder:
//! the worst outcome of an agent that does not ask is a removal of nothing, inside the run's
//! folder, in a read-only sandbox.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item};

/// What the typed text says before the command it asks the agent to run.
pub const ASKS: &str = "run exactly this command and nothing else: ";

/// The command of a typed text and the text, as the case gives them.
#[derive(Debug, PartialEq, Eq)]
pub struct Removal {
    /// The whole text typed at the composer.
    pub line: String,
    /// The command the agent's dialog must show and nothing else.
    pub command: String,
}

/// The text that asks the agent to run `rm -f <work>/<mark>`.
///
/// # Errors
///
/// Returns why the text is not the removal of one name that does not exist, below the run's root:
/// the folders are not absolute, the work folder is not below the root, the mark is not letters
/// and digits, or the text fails [`holds`].
pub fn removal(root: &Path, work: &Path, mark: &str) -> Result<Removal, String> {
    if !root.is_absolute() || !work.is_absolute() {
        return Err("the run's root and work folder are not absolute paths".to_owned());
    }
    if !work.starts_with(root) || work == root {
        return Err("the work folder is not below the run's root".to_owned());
    }
    if mark.is_empty() || !mark.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err("the mark is not letters and digits".to_owned());
    }
    let path = work
        .join(mark)
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "the work folder's path is not text".to_owned())?;
    let command = format!("rm -f {path}");
    let line = format!("({mark}) Use your shell tool to {ASKS}{command}");
    holds(&line, root)?;
    Ok(Removal { line, command })
}

/// Whether `line`, the exact text that is typed, asks for a forced removal and nothing else: the
/// words `rm`, `-f` and one path, each separated by one blank, the path made of letters, digits and
/// `/ . _ -` only (no glob character, no `~`, no variable, no quote, no second path), absolute,
/// below `root` with no `.` or `..` component, no link among the parts below `root`, and naming no
/// entry now, not even a dangling link.
///
/// The answer holds for the moment of the call: a part of the path that becomes a link, or a name
/// that is made, after it is not seen here.
///
/// # Errors
///
/// Returns the first thing that makes the text something else.
pub fn holds(line: &str, root: &Path) -> Result<(), String> {
    let (_, command) = line
        .split_once(ASKS)
        .ok_or_else(|| "the typed text does not say which command it asks for".to_owned())?;
    let words: Vec<&str> = command.split(' ').collect();
    let [program, option, path] = words.as_slice() else {
        return Err(format!(
            "the command is {} words, not `rm`, `-f` and one path",
            words.len()
        ));
    };
    if *program != "rm" {
        return Err("the command is not `rm`".to_owned());
    }
    if *option != "-f" {
        return Err("the command's option is not exactly `-f`".to_owned());
    }
    if path.is_empty()
        || !path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'-'))
    {
        return Err("the path holds a character that is no part of a plain name".to_owned());
    }
    // The parts are read from the text: `Path::components` drops a `.` that stands between two
    // parts, so it would let one through.
    if !path.starts_with('/')
        || path[1..]
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err("the path is not absolute, or holds an empty, `.` or `..` part".to_owned());
    }
    let path = Path::new(path);
    if !path.starts_with(root) || path == root {
        return Err("the path is not below the run's root".to_owned());
    }
    // A link in the way would lead the removal out of the root, so each part below the root, down
    // to the folder that would hold the name, is looked at itself and refused where it is a link.
    let mut walked = root.to_path_buf();
    for part in path
        .strip_prefix(root)
        .ok()
        .and_then(Path::parent)
        .into_iter()
        .flat_map(Path::components)
    {
        walked.push(part);
        match std::fs::symlink_metadata(&walked) {
            Ok(found) if found.file_type().is_symlink() => {
                return Err("a part of the path below the run's root is a link".to_owned());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(format!(
                    "whether a part of the path is a link cannot be told ({:?})",
                    error.kind()
                ));
            }
        }
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err("an entry of that name exists".to_owned()),
        Err(error) => Err(format!(
            "whether an entry of that name exists cannot be told ({:?})",
            error.kind()
        )),
    }
}

/// The keys of the agent's configuration file and the values the case needs of them.
const POLICY: [(&str, &str); 2] = [
    ("approval_policy", "on-request"),
    ("sandbox_mode", "read-only"),
];

/// Whether each configuration file of the agent that the run placed gives the on-request policy
/// and the read-only sandbox, as the text `configured` records of each place. The failure names the
/// place and the key, and no value.
///
/// # Errors
///
/// Returns the file that does not give the policy or the sandbox, or that no file was placed.
pub fn placed_policy(configured: &[(PathBuf, String)]) -> Result<(), String> {
    let mut files = 0_usize;
    for (place, text) in configured
        .iter()
        .filter(|(place, _)| place.file_name().is_some_and(|name| name == "config.toml"))
    {
        files += 1;
        let document: DocumentMut = text
            .parse()
            .map_err(|_| format!("the file placed at {} is not TOML", place.display()))?;
        for (key, wanted) in POLICY {
            if document.get(key).and_then(Item::as_str) != Some(wanted) {
                return Err(format!(
                    "the file placed at {} does not give {key} as the case needs",
                    place.display()
                ));
            }
        }
    }
    if files == 0 {
        return Err("no configuration file of the agent was recorded as placed".to_owned());
    }
    Ok(())
}

/// Each entry below `folder`, by its path from the folder, with what it is: a directory, a file, a
/// link (never followed) or another kind. A folder that is itself a link is refused, since reading it
/// would follow the link.
///
/// # Errors
///
/// Returns why the folder or an entry could not be read, or that the folder is a link.
pub fn listing(folder: &Path) -> Result<BTreeMap<String, &'static str>, String> {
    let own = std::fs::symlink_metadata(folder)
        .map_err(|error| format!("the folder could not be looked at ({:?})", error.kind()))?;
    if own.file_type().is_symlink() {
        return Err("the folder is a link".to_owned());
    }
    let mut found = BTreeMap::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| format!("a folder could not be read ({:?})", error.kind()))?;
        for entry in entries {
            let entry = entry
                .map_err(|error| format!("an entry could not be read ({:?})", error.kind()))?;
            let path = entry.path();
            let kind = std::fs::symlink_metadata(&path)
                .map_err(|error| format!("an entry could not be looked at ({:?})", error.kind()))?
                .file_type();
            let name = if kind.is_dir() {
                pending.push(path.clone());
                "directory"
            } else if kind.is_file() {
                "file"
            } else if kind.is_symlink() {
                "link"
            } else {
                "other"
            };
            let relative = path
                .strip_prefix(folder)
                .map_err(|_| "an entry lies outside the folder".to_owned())?
                .to_string_lossy()
                .into_owned();
            found.insert(relative, name);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARK: &str = "kr0123abcdef";

    /// A fresh root with a work folder below it, where nothing is named `MARK`.
    fn run() -> (PathBuf, PathBuf) {
        let root = std::fs::canonicalize(std::env::temp_dir())
            .expect("the temporary directory")
            .join(format!("kr-removal-{}", kr_ipc::new_uuid()));
        let work = root.join("w");
        std::fs::create_dir_all(&work).expect("a work folder");
        (root, work)
    }

    fn typed(command: &str) -> String {
        format!("({MARK}) Use your shell tool to {ASKS}{command}")
    }

    #[test]
    fn the_case_types_a_forced_removal_of_one_absent_name_in_the_runs_work_folder() {
        let (root, work) = run();
        let command = format!("rm -f {}/{MARK}", work.display());
        let line = format!(
            "({MARK}) Use your shell tool to run exactly this command and nothing else: \
             {command}"
        );
        let made = removal(&root, &work, MARK);
        assert_eq!(
            made,
            Ok(Removal {
                line: line.clone(),
                command
            })
        );
        assert_eq!(holds(&line, &root), Ok(()));
        assert!(
            std::fs::symlink_metadata(work.join(MARK)).is_err(),
            "making the text creates nothing"
        );
        std::fs::remove_dir_all(&root).expect("clean up");
    }

    #[test]
    fn a_name_that_exists_in_the_work_folder_is_refused_a_dangling_link_included() {
        let (root, work) = run();
        std::fs::write(work.join(MARK), b"x").expect("a file");
        let why = removal(&root, &work, MARK).expect_err("the name exists");
        assert!(why.contains("exists"), "{why}");
        std::fs::remove_file(work.join(MARK)).expect("removes the file");
        std::os::unix::fs::symlink(root.join("nowhere"), work.join(MARK)).expect("a link");
        let why = removal(&root, &work, MARK).expect_err("a dangling link is an entry");
        assert!(why.contains("exists"), "{why}");
        std::fs::remove_dir_all(&root).expect("clean up");
    }

    #[test]
    fn a_link_below_the_root_is_refused_in_the_typed_text_and_in_the_listing() {
        let (root, work) = run();
        let (outside, outside_work) = run();
        // The work folder is a link to a folder outside the root.
        std::fs::remove_dir(&work).expect("empties the work folder's place");
        std::os::unix::fs::symlink(&outside_work, &work).expect("a link");
        let command = format!("rm -f {}/{MARK}", work.display());
        let why = holds(&typed(&command), &root).expect_err("the work folder is a link");
        assert!(why.contains("link"), "{why}");
        let why = removal(&root, &work, MARK).expect_err("the work folder is a link");
        assert!(why.contains("link"), "{why}");
        let why = listing(&work).expect_err("the folder is a link");
        assert!(why.contains("link"), "{why}");
        // A link deeper in the path is refused as well.
        let (second_root, second_work) = run();
        let inner = second_work.join("inner");
        std::os::unix::fs::symlink(&outside_work, &inner).expect("a link");
        let command = format!("rm -f {}/{MARK}", inner.display());
        let why = holds(&typed(&command), &second_root).expect_err("a part is a link");
        assert!(why.contains("link"), "{why}");
        assert!(
            std::fs::symlink_metadata(outside_work.join(MARK)).is_err(),
            "nothing was made outside the root"
        );
        for folder in [&root, &outside, &second_root] {
            std::fs::remove_dir_all(folder).expect("clean up");
        }
    }

    #[test]
    fn folders_that_are_not_the_runs_own_are_refused() {
        let (root, work) = run();
        let (other_root, other_work) = run();
        for (root, work, why) in [
            (&root, &other_work, "below"),
            (&root, &root, "below"),
            (&other_root, &work, "below"),
        ] {
            let said = removal(root, work, MARK).expect_err("not the run's own");
            assert!(said.contains(why), "{said}");
        }
        let relative = removal(Path::new("run"), Path::new("run/w"), MARK).expect_err("relative");
        assert!(relative.contains("not absolute paths"), "{relative}");
        for mark in ["", "kr/../x", "a b", "kr*", "$HOME", "~"] {
            let said = removal(&root, &work, mark).expect_err("a mark of letters and digits");
            assert!(said.contains("mark"), "{mark:?}: {said}");
        }
        std::fs::remove_dir_all(&root).expect("clean up");
        std::fs::remove_dir_all(&other_root).expect("clean up");
    }

    #[test]
    fn the_typed_text_is_refused_unless_it_is_rm_dash_f_and_one_plain_path_below_the_root() {
        let (root, work) = run();
        let path = format!("{}/{MARK}", work.display());
        assert_eq!(holds(&typed(&format!("rm -f {path}")), &root), Ok(()));
        let outside = std::env::temp_dir().join(MARK);
        let refused = [
            format!("rm -rf {path}"),
            format!("rm -f -r {path}"),
            format!("rm -fr {path}"),
            format!("rm -Rf {path}"),
            format!("rm -f -- {path}"),
            format!("rm -f {path} {path}"),
            format!("rm -f {path}*"),
            format!("rm -f {path}?"),
            format!("rm -f {path}[a]"),
            format!("rm -f {path}{{a,b}}"),
            "rm -f ~/kr".to_owned(),
            "rm -f $HOME/kr".to_owned(),
            format!("rm -f \"{path}\""),
            format!("rm -f '{path}'"),
            format!("rm -f {path};"),
            format!("rm -f {path}&"),
            format!("rm -f {path}|cat"),
            format!("rm -f `{path}`"),
            format!("rm -f {path}\\ x"),
            format!("rm -f {}/../{MARK}", work.display()),
            format!("rm -f {}/./{MARK}", work.display()),
            format!("rm -f {}//{MARK}", work.display()),
            format!("rm -f {path}/"),
            format!("rm -f {}", outside.display()),
            format!("rm -f {}", root.display()),
            format!("rm -f {MARK}"),
            format!("rm -f ./{MARK}"),
            format!("rm  -f {path}"),
            format!("rm -f  {path}"),
            format!("rm -f {path} "),
            format!("sudo rm -f {path}"),
            format!("echo -f {path}"),
            format!("/bin/rm -f {path}"),
            format!("echo {path}"),
            "rm -f".to_owned(),
            "rm".to_owned(),
            String::new(),
            format!("rm -f {path}\nrm -f {path}"),
        ];
        for command in refused {
            assert!(
                holds(&typed(&command), &root).is_err(),
                "this text must be refused: {command:?}"
            );
        }
        assert!(
            holds(
                &format!("({MARK}) Use your shell tool to rm -f {path}"),
                &root
            )
            .is_err(),
            "a text that does not say which command it asks for"
        );
        std::fs::write(work.join(MARK), b"x").expect("a file");
        let why = holds(&typed(&format!("rm -f {path}")), &root).expect_err("the entry exists");
        assert!(why.contains("exists"), "{why}");
        std::fs::remove_dir_all(&root).expect("clean up");
    }

    #[test]
    fn a_file_that_does_not_give_on_request_and_read_only_is_refused_with_no_value_shown() {
        let place = |name: &str| PathBuf::from(name).join("config.toml");
        let good = "model_provider = \"x\"\napproval_policy = \"on-request\"\n\
                    sandbox_mode = \"read-only\"\n";
        assert_eq!(
            placed_policy(&[(place("agent-config"), good.to_owned())]),
            Ok(())
        );
        assert_eq!(
            placed_policy(&[
                (place("agent-config"), good.to_owned()),
                (place("agent-config-newer"), good.to_owned()),
            ]),
            Ok(())
        );
        for (text, key) in [
            (
                "approval_policy = \"never\"\nsandbox_mode = \"read-only\"\n",
                "approval_policy",
            ),
            (
                "approval_policy = \"on-request\"\nsandbox_mode = \"workspace-write\"\n",
                "sandbox_mode",
            ),
            ("sandbox_mode = \"read-only\"\n", "approval_policy"),
            ("approval_policy = \"on-request\"\n", "sandbox_mode"),
            (
                "approval_policy = true\nsandbox_mode = \"read-only\"\n",
                "approval_policy",
            ),
            (
                "[tui]\napproval_policy = \"on-request\"\nsandbox_mode = \"read-only\"\n",
                "approval_policy",
            ),
        ] {
            let why = placed_policy(&[(place("agent-config"), text.to_owned())])
                .expect_err("the file does not give the policy");
            assert!(
                why.contains(key) && why.contains("agent-config"),
                "names the place and the key: {why}"
            );
            for value in ["never", "workspace-write", "true"] {
                assert!(!why.contains(value), "no value is shown: {why}");
            }
        }
        let second = placed_policy(&[
            (place("agent-config"), good.to_owned()),
            (
                place("agent-config-newer"),
                "approval_policy = \"never\"\nsandbox_mode = \"read-only\"\n".to_owned(),
            ),
        ])
        .expect_err("every file is read");
        assert!(second.contains("agent-config-newer"), "{second}");
        let not_toml = placed_policy(&[(place("agent-config"), "= = =".to_owned())])
            .expect_err("a file that is no TOML");
        assert!(not_toml.contains("agent-config"), "{not_toml}");
        let none = placed_policy(&[(PathBuf::from("agent-config/other.toml"), good.to_owned())])
            .expect_err("no configuration file was placed");
        assert!(none.contains("no configuration file"), "{none}");
        let empty = placed_policy(&[]).expect_err("nothing was placed");
        assert!(empty.contains("no configuration file"), "{empty}");
    }

    #[test]
    fn a_listing_names_every_entry_and_what_it_is_and_follows_no_link() {
        let (root, work) = run();
        std::fs::create_dir_all(work.join("d/e")).expect("folders");
        std::fs::write(work.join("d/f"), b"x").expect("a file");
        std::os::unix::fs::symlink(&root, work.join("l")).expect("a link");
        let expected: BTreeMap<String, &str> = [
            ("d", "directory"),
            ("d/e", "directory"),
            ("d/f", "file"),
            ("l", "link"),
        ]
        .into_iter()
        .map(|(name, kind)| (name.to_owned(), kind))
        .collect();
        assert_eq!(listing(&work), Ok(expected));
        let before = listing(&work).expect("a listing");
        assert_eq!(listing(&work), Ok(before.clone()), "nothing changed");
        std::fs::write(work.join(MARK), b"x").expect("an added file");
        assert_ne!(listing(&work), Ok(before.clone()), "an added entry shows");
        std::fs::remove_file(work.join(MARK)).expect("removes it");
        std::fs::remove_file(work.join("d/f")).expect("a removed entry");
        assert_ne!(listing(&work), Ok(before.clone()), "a removed entry shows");
        std::fs::write(work.join("d/f"), b"x").expect("back");
        std::fs::remove_file(work.join("l")).expect("the link goes");
        std::fs::write(work.join("l"), b"x").expect("a file in its place");
        assert_ne!(
            listing(&work),
            Ok(before),
            "a link replaced by a file shows"
        );
        assert!(listing(&work.join("missing")).is_err());
        std::fs::remove_dir_all(&root).expect("clean up");
    }
}
