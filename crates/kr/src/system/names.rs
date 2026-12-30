// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a program is called, when the command that started it says something else.

use std::path::Path;

/// Runtimes whose name says nothing about the program they run.
const RUNTIMES: &[&str] = &["node", "nodejs", "bun", "deno", "python", "python3", "tsx"];

/// Folders that only one program lives in, whatever the script in them is called.
const PACKAGES: &[(&str, &str)] = &[
    ("@anthropic-ai/claude-code", "claude"),
    ("claude/versions/", "claude"),
    ("@openai/codex", "codex"),
    ("opencode-ai", "opencode"),
    ("@google/gemini-cli", "gemini"),
    ("@qwen-code/qwen-code", "qwen"),
    ("@github/copilot", "copilot"),
    ("@sourcegraph/amp", "amp"),
];

/// Shells, by the name of what runs. A program that took a shell's place with `exec` is none.
pub const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "rbash",
    "zsh",
    "fish",
    "dash",
    "ash",
    "ksh",
    "mksh",
    "csh",
    "tcsh",
    "nu",
    "xonsh",
    "elvish",
    "pwsh",
    "powershell",
    "cmd",
    "busybox",
];

pub fn shell(name: &str) -> bool {
    SHELLS.contains(&name)
}

/// Shows a page of something and waits for the person to leaf on or leave.
pub fn pager(name: &str) -> bool {
    matches!(name, "less" | "more" | "most")
}

/// `kr open`: the terminal that it runs in shows another session, and has nothing of its own.
pub fn shows_another(name: &str, args: &[String]) -> bool {
    name.eq_ignore_ascii_case("kr") && args.get(1).is_some_and(|word| word == "open")
}

/// Has shells of its own inside, so what is typed into it goes to a prompt.
pub fn multiplexer(name: &str) -> bool {
    matches!(name, "tmux" | "screen" | "zellij")
}

/// Has the person pick a line from a list, as fzf does.
pub fn picker(name: &str, args: &[String]) -> bool {
    let has = |wanted: &[&str]| args.iter().any(|arg| wanted.contains(&arg.as_str()));
    // With these they ask nothing: they filter by themselves, or write what a shell loads.
    let filters = || args.iter().any(|arg| arg.starts_with("-f") || arg.starts_with("--filter"));
    match name {
        "fzf" => !filters() && !has(&["--bash", "--zsh", "--fish"]),
        "sk" => !filters(),
        "hstr" => !has(&["-n", "--non-interactive"]),
        "peco" => true,
        // A search of its history runs by itself too, for what a shell suggests while you type.
        "atuin" => has(&["search"]) && has(&["-i", "--interactive"]),
        "mcfly" => has(&["search"]),
        _ => false,
    }
}

/// The command without the folder, also when a runtime runs it.
pub fn name(path: &Path, args: &[String]) -> String {
    let first = args.first().map(String::as_str).unwrap_or_default();
    // A login shell starts its name with "-". The Python of macOS frameworks calls itself "Python".
    let first = plain(base(first.trim_start_matches('-')));
    let first = if first == "Python" { "python3" } else { first };
    // Debian's stand-ins for whatever pager or editor is set up say nothing: the file does.
    let first = if matches!(first, "pager" | "editor") { "" } else { first };
    let exe = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let exe = plain(&exe);
    if let Some(known) = package(path.to_string_lossy().as_ref()) {
        return known.to_owned();
    }
    // `kr codex` and `kr opencode` stand in for the program that they name.
    if (first == "kr" || first == "kr.exe")
        && let Some(word) = args.get(1).filter(|word| *word == "codex" || *word == "opencode")
    {
        return word.clone();
    }
    let runtime = RUNTIMES.iter().any(|runtime| first == *runtime || *exe == **runtime);
    if runtime && let Some(script) = script(args) {
        if let Some(known) = package(script) {
            return known.to_owned();
        }
        let script = base(script);
        let stem = [".js", ".mjs", ".cjs", ".ts", ".py"]
            .iter()
            .find_map(|end| script.strip_suffix(end))
            .unwrap_or(script);
        return stem.to_owned();
    }
    if first.is_empty() { exe.to_owned() } else { first.to_owned() }
}

/// The first argument that isn't an option, unless the program is given on the command line.
fn script(args: &[String]) -> Option<&String> {
    args.iter()
        .skip(1)
        .take_while(|arg| !matches!(arg.as_str(), "-c" | "-e" | "--eval" | "-p" | "--print"))
        .find(|arg| !arg.starts_with('-'))
}

fn package(path: &str) -> Option<&'static str> {
    let path = path.replace('\\', "/");
    PACKAGES.iter().find(|(part, _)| path.contains(part)).map(|(_, name)| *name)
}

/// A program's name without the ending that Windows gives it.
pub fn plain(name: &str) -> &str {
    let end = name.len().saturating_sub(4);
    match name.get(end..) {
        Some(ending) if ending.eq_ignore_ascii_case(".exe") => &name[..end],
        _ => name,
    }
}

fn base(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::name;
    use std::path::Path;

    #[test]
    fn says_which_program_it_is() {
        let cases: &[(&str, &[&str], &str)] = &[
            ("/bin/zsh", &["-zsh"], "zsh"),
            (
                "/usr/bin/node",
                &["node", "/usr/lib/node_modules/@openai/codex/bin/codex.js"],
                "codex",
            ),
            ("/opt/homebrew/bin/node", &["node", "--no-warnings", "/opt/x/bin/claude"], "claude"),
            ("/u/.local/share/claude/versions/2.1.0", &["claude"], "claude"),
            ("/u/.local/share/claude/versions/2.1.0", &["/u/.local/bin/sr-claude"], "claude"),
            ("/usr/bin/python3", &["python3", "-m", "aider"], "aider"),
            ("/u/.kalareach/bin/kr", &["kr", "opencode", "mini"], "opencode"),
            ("/u/.kalareach/bin/kr", &["opencode"], "opencode"),
            ("/usr/bin/python3", &["python3", "-c", "import time"], "python3"),
            ("/opt/x/Python.app/Contents/MacOS/Python", &["/opt/x/MacOS/Python", "-q"], "python3"),
            ("/u/.kalareach/bin/kr", &["kr", "codex", "resume"], "codex"),
            ("/u/.kalareach/bin/kr", &["codex"], "codex"),
            ("/usr/bin/nano", &["nano", "notes.md"], "nano"),
            ("/usr/bin/less", &["/usr/bin/pager"], "less"),
            (r"C:\Users\u\.local\bin\claude.exe", &["claude"], "claude"),
            (
                r"C:\Program Files\nodejs\node.exe",
                &[r"C:\Program Files\nodejs\node.exe", r"C:\n\@openai\codex\bin\codex.js"],
                "codex",
            ),
            (r"C:\Windows\System32\PING.EXE", &["ping", "-t"], "ping"),
        ];
        for (path, args, expected) in cases {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            assert_eq!(name(Path::new(path), &args), *expected, "{args:?}");
        }
    }
}
