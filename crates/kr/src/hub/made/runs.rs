// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which scripts a command runs. `cat bot.py`, `git add bot.py` and `python3 -m py_compile bot.py`
//! run none. In doubt it is none: what a script names would be taken for the agent's work.

use crate::plugins;
use crate::shells::Shell;
use std::path::{Component, Path, PathBuf};

/// Whether a command that names these scripts runs the one at `path`.
pub fn is_one(scripts: &[String], path: &Path) -> bool {
    scripts.iter().any(|script| {
        // From another folder, as in `../plot.py`, it is still the same one.
        let away = |part: &Component| matches!(part, Component::CurDir | Component::ParentDir);
        let script: PathBuf = Path::new(script).components().skip_while(away).collect();
        script.file_name().is_some() && path.ends_with(script)
    })
}

/// The scripts that a command runs, as it writes them. `shell` is the name of the one that ran it.
pub fn scripts(command: &str, shell: Option<&str>) -> Vec<String> {
    let shell = shell.and_then(Shell::called).or_else(Shell::usual);
    let Some(shell) = shell else { return Vec::new() };
    let commands = shell.split(command).commands;
    commands.iter().filter_map(|words| script(words.command(), &shell)).collect()
}

/// What one command runs: `plot.py` in `uv run python3 -u plot.py`, and `./plot.py` in itself.
fn script(words: &[String], shell: &Shell) -> Option<String> {
    let command = plugins::led(words);
    let (program, args) = command.split_first()?;
    let at = match plugins::script_of(plugins::command_name(program), args) {
        Some(script) => script.at?,
        None if shell.facts().sources.contains(program) => 0,
        None => {
            // A shell looks for a bare name elsewhere.
            let by_runner = words[..words.len() - command.len()].iter().any(|word| word == "run");
            let path = program.contains(std::path::is_separator);
            return (by_runner || path).then(|| program.clone());
        }
    };
    let asks = |word: &String| matches!(word.as_str(), "-h" | "--help" | "--version");
    let (script, rest) = args.get(at..)?.split_first()?;
    (!rest.iter().any(asks)).then(|| script.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(command: &str) -> bool {
        is_one(&scripts(command, Some("bash")), Path::new("/w/bot.py"))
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
            "powershell -ExecutionPolicy Bypass -File bot.py",
            "source bot.py",
            // The option is the script's.
            "bash bot.py -n 5",
        ] {
            assert!(runs(command), "{command}");
        }
        // Each shell reads its own way.
        let runs = |shell| is_one(&scripts("python 'it''s.py'", shell), Path::new("/w/it's.py"));
        assert_eq!([Some("powershell"), Some("bash")].map(runs), [true, false]);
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
            "git commit -m \"$(cat <<'EOF'\nMake it 5\" wide:\n\npython3 bot.py\nEOF\n)\"",
            "cat > README <<EOF\npython3 bot.py\nEOF",
            "# don't\ngit commit -m 'x; python3 bot.py'",
            "",
        ] {
            assert!(!runs(command), "{command}");
        }
    }
}
