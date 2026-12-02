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

    /// The crawl of this program, with the width the caller names in `COLUMNS` or none.
    fn crawl(&self, columns: Option<&str>) -> Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/cli-census.sh");
        let mut command = Command::new("bash");
        command
            .arg(script)
            .arg(self.directory.join("kr"))
            .arg(COMMIT)
            .arg("debug");
        match columns {
            Some(columns) => command.env("COLUMNS", columns),
            None => command.env_remove("COLUMNS"),
        };
        command.output().expect("bash runs")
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
    let output = program.crawl(None);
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
    let (before, after) = (plain.crawl(None), changed.crawl(None));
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
fn the_crawl_is_the_same_at_two_widths() {
    let program = Program::new("widths", &pages());
    let (narrow, wide) = (program.crawl(Some("80")), program.crawl(Some("200")));
    assert!(
        narrow.status.success() && wide.status.success(),
        "{}{}",
        String::from_utf8_lossy(&narrow.stderr),
        String::from_utf8_lossy(&wide.stderr)
    );
    assert_eq!(narrow.stdout, wide.stdout);
}
