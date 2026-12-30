// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a program is called, when the command that started it says something else.

use crate::plugins;
use std::path::Path;

/// `kr open`: the terminal that it runs in shows another session, and has nothing of its own.
pub fn shows_another(name: &str, args: &[String]) -> bool {
    name.eq_ignore_ascii_case("kr") && args.get(1).is_some_and(|word| word == "open")
}

/// The command without the folder, also when a runtime runs it.
pub fn name(path: &Path, args: &[String]) -> String {
    read(path, args).0
}

/// The arguments of the program that [`name`] names: behind its own name, and not those of the
/// runtime that runs it.
pub fn own_args<'a>(path: &Path, args: &'a [String]) -> &'a [String] {
    args.get(read(path, args).1..).unwrap_or_default()
}

fn read(path: &Path, args: &[String]) -> (String, usize) {
    let first = args.first().map(String::as_str).unwrap_or_default();
    // A login shell starts its name with "-".
    let first = plain(base(first.trim_start_matches('-')));
    let called = plugins::called(first);
    let first = called.as_deref().unwrap_or(first);
    // Debian's stand-ins for whatever pager or editor is set up say nothing: the file does. They
    // are no programs, so no plugin can say it.
    let first = if matches!(first, "pager" | "editor") { "" } else { first };
    let exe = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let exe = plain(&exe);
    let runs = if first.is_empty() { exe } else { first };
    if let Some(known) = package(&path.to_string_lossy(), runs) {
        return (known, 1);
    }
    // `kr codex` stands in for the program that it names.
    if first == "kr"
        && let Some(word) = args.get(1).filter(|word| plugins::stands_in(word))
    {
        return (word.clone(), 2);
    }
    // An interpreter's name says nothing about the program that it runs. A shell keeps its own.
    let rest = args.get(1..).unwrap_or_default();
    let script = |name| plugins::script_of(name, rest).filter(|_| !plugins::is_shell(name));
    let named = script(first);
    let says = named.is_none().then_some(first);
    if let Some(plugins::Script { plugin, at: Some(at), goes_on: false }) =
        named.or_else(|| script(exe))
    {
        let script = base(&rest[at]);
        if let Some(known) = package(&rest[at], script) {
            return (known, at + 2);
        }
        // `exec -a "$0" python3.14 .../main.py`: the one that started it says what it is.
        if let Some(name) = says.filter(|name| plugins::for_command(name).is_some()) {
            return (name.to_owned(), at + 2);
        }
        let endings = plugin.program.scripts.iter().flat_map(|scripts| &scripts.endings);
        let stem = endings.into_iter().find_map(|end| script.strip_suffix(end.as_str()));
        // A person's own `claude.py` is no Claude Code: an agent is known by its package.
        let stem =
            stem.filter(|name| !plugins::for_command(name).is_some_and(|one| one.program.agent));
        return (stem.unwrap_or(script).to_owned(), at + 2);
    }
    (runs.to_owned(), 1)
}

fn package(path: &str, name: &str) -> Option<String> {
    plugins::in_package(path, name)?.program.commands.first().cloned()
}

/// A program's name without the ending that Windows gives it.
pub fn plain(name: &str) -> &str {
    let end = name.len().saturating_sub(4);
    match name.get(end..) {
        Some(ending) if ending.eq_ignore_ascii_case(".exe") => &name[..end],
        _ => name,
    }
}

/// The program that a person means by this word, which can be a path. npm puts programs in place as
/// scripts on Windows.
pub fn meant(word: &str) -> &str {
    let name = plain(base(word));
    let end = name.len().saturating_sub(4);
    let script = |end: &str| [".cmd", ".bat", ".ps1"].iter().any(|it| end.eq_ignore_ascii_case(it));
    if name.get(end..).is_some_and(script) { &name[..end] } else { name }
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
            ("/usr/bin/python3", &["python3", "./claude.py"], "claude.py"),
            ("/usr/bin/python3.14", &["/x/bin/aider", "/x/main.py"], "aider"),
            ("/usr/bin/python3.12", &["/usr/bin/python3.12", "/x/bin/aider"], "aider"),
            ("/u/.kalareach/bin/kr", &["kr", "opencode", "mini"], "opencode"),
            ("/u/.kalareach/bin/kr", &["opencode"], "opencode"),
            ("/usr/bin/python3", &["python3", "-c", "import time"], "python3"),
            ("/usr/bin/python3", &["python3", "-i", "bot.py"], "python3"),
            ("/usr/bin/python3", &["python3", "run", "opencode"], "run"),
            ("/usr/bin/bun", &["bun", "run", "bot.ts"], "bot"),
            ("/usr/bin/deno", &["deno", "run", "--config", "deno.json", "bot.ts"], "bot"),
            ("/x/node_modules/opencode-ai-tools/bin/tool", &["tool"], "tool"),
            ("/usr/bin/python3", &["python3", "a=b.py", "-config"], "a=b"),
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
