// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which scripts a command runs. `cat bot.py`, `git add bot.py` and `python3 -m py_compile bot.py`
//! run none. In doubt it is none: what a script names would be taken for the agent's work.

use std::iter::Peekable;
use std::path::{Component, Path, PathBuf};
use std::str::Chars;

/// They run the command that follows them.
const BEFORE: &[&str] = &[
    "!",
    "builtin",
    "bunx",
    "caffeinate",
    "command",
    "do",
    "else",
    "env",
    "exec",
    "if",
    "nice",
    "nohup",
    "npx",
    "sudo",
    "then",
    "time",
    "until",
    "while",
    "xvfb-run",
];
/// The same when `run` follows.
const RUNNERS: &[&str] = &["conda", "hatch", "pdm", "pipenv", "pixi", "poetry", "rye", "uv"];
/// Their options that take the next word, and what `<` and `>` become in [`parts`].
const BEFORE_VALUED: &[&str] = &["-n", "-u", "--python", "--with", "-<", "->"];

/// They run the script that follows them, also with a version, as in `python3.12`.
const INTERPRETERS: &[&str] = &[
    "bash",
    "bun",
    "dash",
    "deno",
    "fish",
    "gnuplot",
    "go",
    "ipython",
    "julia",
    "ksh",
    "lua",
    "node",
    "nodejs",
    "osascript",
    "perl",
    "php",
    "powershell",
    "pwsh",
    "py",
    "pypy",
    "python",
    "rscript",
    "ruby",
    "sh",
    "source",
    "swift",
    "ts-node",
    "tsx",
    "zsh",
];
/// Their options that take the next word.
const VALUED: &[&str] = &["-W", "-X", "-r", "--import", "--require", "-ExecutionPolicy"];
/// With one of these they check the script, or run something else.
const RUNS_NOT: &[&str] = &["-c", "-l", "-m", "-n", "--check", "--test"];

/// Whether a command that names these scripts runs the one at `path`.
pub fn is_one(scripts: &[String], path: &Path) -> bool {
    scripts.iter().any(|script| {
        // From another folder, as in `../plot.py`, it is still the same one.
        let away = |part: &Component| matches!(part, Component::CurDir | Component::ParentDir);
        let script: PathBuf = Path::new(script).components().skip_while(away).collect();
        script.file_name().is_some() && path.ends_with(script)
    })
}

/// The scripts that a command runs, as it writes them.
pub fn scripts(command: &str) -> Vec<String> {
    let command = without_documents(command);
    parts(&command).into_iter().filter_map(script).collect()
}

/// What one part of a command runs: `plot.py` in `MPLBACKEND=Agg uv run python3 -u plot.py`, and
/// `./plot.py` in itself.
fn script(words: Vec<String>) -> Option<String> {
    let mut words = words.into_iter().peekable();
    let mut by_runner = false;
    let program = loop {
        let word = words.next()?;
        let name = name(&word);
        if BEFORE_VALUED.contains(&word.as_str()) || name == "timeout" {
            words.next();
        } else if RUNNERS.contains(&name.as_str()) {
            words.next_if(|next| next == "run")?;
            by_runner = true;
        } else if !(word.starts_with('-') || word.contains('=') || BEFORE.contains(&name.as_str()))
        {
            break word;
        }
    };
    let name = name(&program);
    let kind = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if name != "." && !INTERPRETERS.contains(&kind) {
        // A shell looks for a bare name elsewhere.
        return (by_runner || program.contains('/')).then_some(program);
    }
    loop {
        let word = words.next()?;
        if RUNS_NOT.contains(&word.as_str()) {
            return None;
        } else if VALUED.contains(&word.as_str()) {
            words.next();
        } else if !(word.starts_with('-') || word == "run") {
            let asks = words.any(|word| matches!(word.as_str(), "-h" | "--help" | "--version"));
            return (!asks).then_some(word);
        }
    }
}

fn name(program: &str) -> String {
    let name = program.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
    name.trim_end_matches(".exe").to_owned()
}

/// The command without what `<<EOF` puts into it, which is text and not run.
fn without_documents(command: &str) -> String {
    let mut kept = String::new();
    let mut lines = command.lines();
    while let Some(line) = lines.next() {
        kept.push_str(line);
        kept.push('\n');
        for (at, _) in line.match_indices("<<") {
            let after = &line[at + 2..];
            if after.starts_with('<') || line[..at].ends_with('<') {
                continue;
            }
            let word =
                after.trim_start_matches('-').trim_start().trim_start_matches(['\'', '"', '\\']);
            let end: String =
                word.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if !end.is_empty() {
                lines.by_ref().find(|line| line.trim() == end);
            }
        }
    }
    kept
}

/// The commands that a line holds, each as its words. What stands in quotes is one word.
fn parts(line: &str) -> Vec<Vec<String>> {
    let mut parts = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => quoted(c, &mut chars, word.get_or_insert_default()),
            '\\' => match chars.next_if(|next| !next.is_alphanumeric() && *next != '.') {
                Some('\n') => {}
                Some(next) => word.get_or_insert_default().push(next),
                // Windows writes its paths this way.
                None => word.get_or_insert_default().push('/'),
            },
            '#' if word.is_none() => while chars.next_if(|next| *next != '\n').is_some() {},
            // Not those of `${NAME}`.
            '{' | '}' if word.is_some() => word.get_or_insert_default().push(c),
            ';' | '|' | '&' | '\n' | '(' | ')' | '{' | '}' | '`' => {
                parts.last_mut().expect("the first").extend(word.take());
                parts.push(Vec::new());
            }
            '<' | '>' => {
                let part = parts.last_mut().expect("the first");
                part.extend(word.take());
                // Where it goes to, or comes from, is no script.
                part.push(format!("-{c}"));
            }
            c if c.is_whitespace() => parts.last_mut().expect("the first").extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    parts.last_mut().expect("the first").extend(word);
    parts
}

/// Adds what stands before the quote's end.
fn quoted(end: char, chars: &mut Peekable<Chars>, word: &mut String) {
    while let Some(c) = chars.next() {
        match c {
            c if c == end => return,
            '\\' if end == '"' => word
                .extend(chars.next_if(|next| matches!(next, '"' | '\\' | '$' | '`')).or(Some('/'))),
            c => word.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(command: &str) -> bool {
        is_one(&scripts(command), Path::new("/w/bot.py"))
    }

    #[test]
    fn a_command_that_runs_the_script() {
        for command in [
            "python3 bot.py",
            "cd /w && MPLBACKEND=Agg python3.12 -u ./bot.py --fast > log.txt 2>&1",
            "python3 -W ignore ../w/bot.py | tail -5",
            ".venv/bin/python /w/bot.py",
            "./bot.py",
            "uv run bot.py",
            "uv run --with matplotlib python bot.py",
            "timeout 60 python3 bot.py &",
            "env -u DISPLAY nohup python3 bot.py",
            "if ! python3 'bot.py'; then echo no; fi",
            "x=$(python3 bot.py)",
            "(cd /w; python3 \\\n  bot.py)",
            "cat > bot.py <<'PY'\nprint(\"it's\")\nPY\npython3 bot.py",
            "# don't look\npython3 bot.py",
            "python .\\bot.py",
            "powershell -ExecutionPolicy Bypass -File bot.py",
        ] {
            assert!(runs(command), "{command}");
        }
    }

    #[test]
    fn a_command_that_only_names_it() {
        for command in [
            "git add bot.py && git commit -m 'Trade less'",
            "cat bot.py",
            "wc -l ./bot.py",
            "ruff check bot.py",
            "uv run ruff check bot.py",
            "uvx black bot.py",
            "npx prettier bot.py",
            "python3 -m py_compile bot.py",
            "python3 -m pytest bot.py",
            "python3 test.py bot.py",
            "python3 other/bot.py",
            "python3 bot.py --help",
            "echo x | cat; > ./bot.py",
            "bash -n bot.py",
            "node --check bot.py",
            "deno fmt bot.py",
            "cat ${DIR}bot.py ${DIR}/bot.py",
            "echo 'python3 bot.py'",
            "git commit -m \"Say how; python3 bot.py\"",
            "git commit -m \"$(cat <<'EOF'\nRun it:\n\npython3 bot.py\nEOF\n)\"",
            "cat > README <<EOF\npython3 bot.py\nEOF",
            "# don't\ngit commit -m 'x; python3 bot.py'",
            "",
        ] {
            assert!(!runs(command), "{command}");
        }
    }
}
