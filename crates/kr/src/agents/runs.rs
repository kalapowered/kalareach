// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which scripts a command runs. `cat bot.py`, `git add bot.py` and `python3 -m py_compile bot.py`
//! run none. In doubt it is none: what a script names would be taken for the agent's work.

use crate::plugins;
use std::iter::Peekable;
use std::path::{Component, Path, PathBuf};
use std::str::Chars;

/// Words of a shell in front of a command.
const BEFORE: &[&str] =
    &["!", "builtin", "command", "do", "else", "exec", "if", "then", "time", "until", "while"];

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
    let words = without_files(words);
    let before = |word: &&String| {
        BEFORE.contains(&word.as_str()) || word.starts_with('-') || word.contains('=')
    };
    let words = &words[words.iter().take_while(before).count()..];
    let command = plugins::led(words);
    let (program, args) = command.split_first()?;
    let at = match plugins::script_of(plugins::command_name(program), args) {
        Some((_, at)) => at?,
        None if program == "." || program == "source" => 0,
        None => {
            // A shell looks for a bare name elsewhere.
            let by_runner = words[..words.len() - command.len()].iter().any(|word| word == "run");
            return (by_runner || program.contains('/')).then(|| program.clone());
        }
    };
    let asks = |word: &String| matches!(word.as_str(), "-h" | "--help" | "--version");
    let (script, rest) = args.get(at..)?.split_first()?;
    (!rest.iter().any(asks)).then(|| script.clone())
}

/// Without the files that the output goes to, or that the whole command reads.
fn without_files(words: Vec<String>) -> Vec<String> {
    let mut kept = Vec::new();
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "->" => drop(words.next()),
            "-<" if kept.is_empty() => drop(words.next()),
            "-<" => {}
            _ => kept.push(word),
        }
    }
    kept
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
