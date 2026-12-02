//! The crawl script against a program that prints recorded help pages.
//!
//! The pages are what `kr` prints for `--help` of the commands below, with the list of commands of
//! the root and of `voice credential` cut to the commands whose pages are here. They hold both
//! forms of clap's help: a flag and its description on one line, and a description on the lines
//! below the flag, which clap prints where any flag has a long description.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

const ROOT: &[&str] = &[
    "KalaReach: persistent terminal sessions",
    "",
    "Usage: kr [OPTIONS] <COMMAND>",
    "",
    "Commands:",
    "  list          List sessions [alias: l]",
    "  export        Write a closed session's retained output to a file you name",
    "  voice         Manage what this host holds for voice calls",
    "",
    "Options:",
    "      --json     Print machine-readable output instead of text for people",
    "  -h, --help     Print help",
    "  -V, --version  Print version",
];

const LIST: &[&str] = &[
    "List sessions",
    "",
    "Usage: kr list [OPTIONS]",
    "",
    "Options:",
    "      --include-closed             Include sessions that have already closed",
    "      --json                       Print machine-readable output instead of text for people",
    "      --environment <ENVIRONMENT>  Restrict the listing to one environment",
    "  -h, --help                       Print help",
];

const EXPORT: &[&str] = &[
    "Write a closed session's retained output to a file you name",
    "",
    "Usage: kr export [OPTIONS] --output <OUTPUT> <SESSION>",
    "",
    "Arguments:",
    "  <SESSION>",
    "          The closed session, by display number or identifier",
    "",
    "Options:",
    "      --json",
    "          Print machine-readable output instead of text for people",
    "",
    "      --output <OUTPUT>",
    "          The file to write. It is created new: an existing file, or a link to one, is refused and never replaced. Its mode is 0600 on Unix; on Windows it takes the access list of the folder it is in",
    "",
    "      --environment <ENVIRONMENT>",
    "          The environment the session is in: one of this host's own, by identifier, or an enrolled WSL distribution or container, by label or identifier, which an export never starts",
    "",
    "      --max-bytes <MAX_BYTES>",
    "          The most retained output to read, in bytes. The start of what is retained is kept. The file holds at most 192 MiB whatever this is, and keeps the start of the output the same way. A session keeps at most 128 MiB, so 134217728 reads all of it",
    "          ",
    "          [default: 16777216]",
    "",
    "      --format <FORMAT>",
    "          What to write: the semantic JSON document, or an asciicast recording that plays the output at the times it was written",
    "",
    "          Possible values:",
    "          - json:      One JSON document: the session, its closure, and the output as pieces with their cursors and the time each was written",
    "          - asciicast: An asciicast v2 recording of the output, with the omissions declared in its header",
    "          ",
    "          [default: json]",
    "",
    "  -h, --help",
    "          Print help (see a summary with '-h')",
];

const VOICE: &[&str] = &[
    "Manage what this host holds for voice calls",
    "",
    "Usage: kr voice [OPTIONS] <COMMAND>",
    "",
    "Commands:",
    "  credential  Keep or delete the key this host holds for voice calls on your own provider account",
    "",
    "Options:",
    "      --json  Print machine-readable output instead of text for people",
    "  -h, --help  Print help",
];

const CREDENTIAL: &[&str] = &[
    "Keep or delete the key this host holds for voice calls on your own provider account",
    "",
    "Usage: kr voice credential [OPTIONS] <COMMAND>",
    "",
    "Commands:",
    "  set           Keep a provider's key on this host, replacing the one it holds",
    "",
    "Options:",
    "      --json  Print machine-readable output instead of text for people",
    "  -h, --help  Print help",
];

const SET: &[&str] = &[
    "Keep a provider's key on this host, replacing the one it holds.",
    "",
    "The key is read from standard input and never from an argument: type it where nothing is shown, or pipe it in. This host keeps it in its secret store and never prints it.",
    "",
    "Usage: kr voice credential set [OPTIONS] --provider <PROVIDER>",
    "",
    "Options:",
    "      --json",
    "          Print machine-readable output instead of text for people",
    "",
    "      --provider <PROVIDER>",
    "          The provider the key is for. Only openai-live is accepted.",
    "          ",
    "          A plain word and not a list the parser checks, because a parser that refuses a value repeats it, and a key typed here by mistake would be shown.",
    "",
    "      --environment <ENVIRONMENT>",
    "          The environment to act in, by identifier. Without it, this installation's own",
    "",
    "  -h, --help",
    "          Print help (see a summary with '-h')",
];

const EXPECTED: &[&str] = &[
    "command\tkr\t-",
    "option\tkr --json\t-\t-\t-",
    "option\tkr --help\t-h\t-\t-",
    "option\tkr --version\t-V\t-\t-",
    "command\tkr list\t-",
    "option\tkr list --include-closed\t-\t-\t-",
    "option\tkr list --json\t-\t-\t-",
    "option\tkr list --environment\t-\t<ENVIRONMENT>\t-",
    "option\tkr list --help\t-h\t-\t-",
    "command\tkr export\t-",
    "argument\tkr export <SESSION>\t-\t-\t-",
    "option\tkr export --json\t-\t-\t-",
    "option\tkr export --output\t-\t<OUTPUT>\t-",
    "option\tkr export --environment\t-\t<ENVIRONMENT>\t-",
    "option\tkr export --max-bytes\t-\t<MAX_BYTES>\t16777216",
    "option\tkr export --format\t-\t<FORMAT>\tjson",
    "option\tkr export --help\t-h\t-\t-",
    "command\tkr voice\t-",
    "option\tkr voice --json\t-\t-\t-",
    "option\tkr voice --help\t-h\t-\t-",
    "command\tkr voice credential\t-",
    "option\tkr voice credential --json\t-\t-\t-",
    "option\tkr voice credential --help\t-h\t-\t-",
    "command\tkr voice credential set\t-",
    "option\tkr voice credential set --json\t-\t-\t-",
    "option\tkr voice credential set --provider\t-\t<PROVIDER>\t-",
    "option\tkr voice credential set --environment\t-\t<ENVIRONMENT>\t-",
    "option\tkr voice credential set --help\t-h\t-\t-",
];

/// The pages of the commands of the recorded tree, by the words that the program is run with.
fn pages() -> Vec<(&'static [&'static str], String)> {
    let page = |lines: &[&str]| lines.join("\n") + "\n";
    vec![
        (&[][..], page(ROOT)),
        (&["list"][..], page(LIST)),
        (&["export"][..], page(EXPORT)),
        (&["voice"][..], page(VOICE)),
        (&["voice", "credential"][..], page(CREDENTIAL)),
        (&["voice", "credential", "set"][..], page(SET)),
    ]
}

/// A program that prints the page of the words it is run with, as `kr` prints the help of a command.
struct Program {
    directory: PathBuf,
}

impl Program {
    fn new(name: &str, pages: &[(&[&str], String)]) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "kr-protocol-gen-crawl-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("pages")).expect("a directory");
        for (words, text) in pages {
            let file: String = words
                .iter()
                .chain(&["--help"])
                .map(|word| format!("{word}_"))
                .collect();
            std::fs::write(directory.join("pages").join(file), text).expect("a page");
        }
        let program = directory.join("kr");
        std::fs::write(
            &program,
            "#!/bin/sh\ndirectory=$(dirname \"$0\")\nexec cat \"$directory/pages/$(printf '%s_' \"$@\")\"\n",
        )
        .expect("the program");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("a program that runs");
        Self { directory }
    }

    /// A program whose root page changes with the width in `COLUMNS`, as clap's does under
    /// `wrap_help`.
    fn reading_columns(self) -> Self {
        let program = self.directory.join("kr");
        std::fs::write(
            &program,
            "#!/bin/sh\ndirectory=$(dirname \"$0\")\ncat \"$directory/pages/$(printf '%s_' \"$@\")\"\n\
             [ \"${COLUMNS:-}\" = 80 ] && [ $# -eq 1 ] && echo \"      --narrow  Print less\"\nexit 0\n",
        )
        .expect("the program");
        self
    }

    /// A program that styles the word `Usage:` with escape codes unless `NO_COLOR` is set.
    fn styling_unless_no_colour(self) -> Self {
        let program = self.directory.join("kr");
        std::fs::write(
            &program,
            "#!/bin/sh\ndirectory=$(dirname \"$0\")\nescape=$(printf '\\033')\n\
             if [ -n \"${NO_COLOR:-}\" ]; then cat \"$directory/pages/$(printf '%s_' \"$@\")\"; \
             else sed \"s/^Usage:/${escape}[1mUsage:${escape}[0m/\" \"$directory/pages/$(printf '%s_' \"$@\")\"; fi\n",
        )
        .expect("the program");
        self
    }

    /// The crawl of this program, without a width in `COLUMNS` and without a choice of colour.
    fn crawl(&self) -> Output {
        self.crawl_with(|command| command)
    }

    /// The same crawl, with the command changed by `change` before it runs.
    fn crawl_with(&self, change: impl FnOnce(&mut Command) -> &mut Command) -> Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/cli-census.sh");
        let mut command = Command::new("bash");
        command
            .arg(script)
            .arg(self.directory.join("kr"))
            .arg(COMMIT)
            .arg("debug")
            .env_remove("COLUMNS")
            .env_remove("NO_COLOR");
        change(&mut command).output().expect("bash runs")
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// The lines a crawl printed after its first line, and the first line.
fn crawl_lines(output: &Output) -> (String, Vec<String>) {
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut lines = text.lines().map(str::to_owned);
    let first = lines.next().unwrap_or_default();
    (first, lines.collect())
}

#[test]
fn the_crawl_prints_every_command_flag_value_name_and_default() {
    let program = Program::new("golden", &pages());
    let output = program.crawl();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (first, lines) = crawl_lines(&output);
    assert!(
        first.starts_with(&format!("== crawl commit {COMMIT} binary-sha256 "))
            && first.ends_with(" profile debug width none"),
        "{first}"
    );
    assert_eq!(lines.join("\n"), EXPECTED.join("\n"));
}

#[test]
fn the_crawl_prints_a_line_for_a_planted_flag() {
    let plain = Program::new("plain", &pages());
    let planted: Vec<(&[&str], String)> = pages()
        .into_iter()
        .map(|(words, text)| {
            let text = if words == ["list"] {
                text.replacen(
                    "  -h, --help",
                    "      --planted <WHAT>  A flag no release has\n  -h, --help",
                    1,
                )
            } else {
                text
            };
            (words, text)
        })
        .collect();
    let changed = Program::new("planted", &planted);
    let (before, after) = (plain.crawl(), changed.crawl());
    assert!(
        before.status.success() && after.status.success(),
        "{}{}",
        String::from_utf8_lossy(&before.stderr),
        String::from_utf8_lossy(&after.stderr)
    );
    let (_, before) = crawl_lines(&before);
    let (_, after) = crawl_lines(&after);
    let new: Vec<&String> = after.iter().filter(|line| !before.contains(line)).collect();
    assert_eq!(new, ["option\tkr list --planted\t-\t<WHAT>\t-"]);
    assert!(before.iter().all(|line| after.contains(line)));
}

#[test]
fn the_crawl_refuses_a_binary_whose_help_depends_on_the_width() {
    let steady = Program::new("steady", &pages());
    let output = steady.crawl();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let wrapping = Program::new("wrapping", &pages()).reading_columns();
    let output = wrapping.crawl();
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("COLUMNS"));
}

/// Whether a `Cargo.lock` holds the package `name`.
fn lock_holds_package(lock: &str, name: &str) -> bool {
    let wanted = format!("name = \"{name}\"");
    lock.lines().any(|line| line == wanted)
}

#[test]
fn the_width_guard_sees_the_package_that_reads_the_terminal_width() {
    let planted = "[[package]]\nname = \"clap_builder\"\nversion = \"4.6.7\"\n\n\
                   [[package]]\nname = \"terminal_size\"\nversion = \"0.4.2\"\n";
    let control = planted.replace("terminal_size", "terminal_sizes");
    assert!(lock_holds_package(planted, "terminal_size"));
    assert!(!lock_holds_package(&control, "terminal_size"));
}

/// Clap reads the width of a terminal, and then `COLUMNS`, only with its `wrap_help` feature, which
/// pulls in `terminal_size`. While no package of the workspace's lock is that one, the header of a
/// crawl can say `width none`.
#[test]
fn the_workspace_holds_no_package_that_reads_the_terminal_width() {
    let lock =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock"))
            .expect("the workspace lock");
    assert!(
        lock_holds_package(&lock, "clap_builder"),
        "the lock was not read"
    );
    assert!(
        !lock_holds_package(&lock, "terminal_size"),
        "a build of kr can read the terminal width: the crawl's header has to name it"
    );
}

/// The script's own refusal: its exit status is 2 and nothing else.
fn is_refused(output: &Output) -> bool {
    output.status.code() == Some(2)
}

#[test]
fn the_crawl_fails_for_a_help_that_has_no_usage_line() {
    let mut pages = pages();
    pages[0].1 = String::new();
    let empty = Program::new("empty", &pages).crawl();
    assert!(is_refused(&empty));
    assert!(String::from_utf8_lossy(&empty.stderr).contains("Usage"));
    pages[0].1 = "Nothing to see here\n".to_owned();
    let unrelated = Program::new("unrelated", &pages).crawl();
    assert!(is_refused(&unrelated));
    assert!(String::from_utf8_lossy(&unrelated.stderr).contains("Usage"));
}

#[test]
fn the_crawl_fails_for_a_help_that_lists_no_help_option() {
    let mut pages = pages();
    pages[0].1 = pages[0].1.replace("  -h, --help     Print help\n", "");
    assert!(!pages[0].1.contains("--help"), "the page keeps its option");
    let output = Program::new("helpless", &pages).crawl();
    assert!(is_refused(&output));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--help"));
}

#[test]
fn the_crawl_asks_for_no_colour() {
    let program = Program::new("colour", &pages()).styling_unless_no_colour();
    let output = program.crawl();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (_, lines) = crawl_lines(&output);
    assert_eq!(lines.join("\n"), EXPECTED.join("\n"));
}

#[test]
fn the_crawl_fails_when_the_digest_of_the_binary_cannot_be_made() {
    let program = Program::new("digest", &pages());
    let tools = program.directory.join("tools");
    std::fs::create_dir_all(&tools).expect("a directory");
    for name in ["sha256sum", "shasum"] {
        let tool = tools.join(name);
        std::fs::write(&tool, "#!/bin/sh\necho broken\n").expect("a tool");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
            .expect("a tool that runs");
    }
    let path = format!(
        "{}:{}",
        tools.display(),
        std::env::var("PATH").expect("a search path")
    );
    let output = program.crawl_with(|command| command.env("PATH", path));
    assert!(
        is_refused(&output),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}
