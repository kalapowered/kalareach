// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a program's arguments mean, by the rules in its plugin file: `ssh host` opens a shell for
//! the person, and `ssh host make` runs a command.

use super::is_shell;
use kr_plugin_api::manifest::{Program, Rule, Scripts, When};

/// The arguments of a program, without its own name.
pub struct Args<'a> {
    all: &'a [String],
    /// How many of them are the program's own: those behind `--`, and of what it runs, are not.
    own: usize,
    /// The single letters of options such as `-iu`, where it is known which of them take a value.
    letters: Vec<char>,
    /// What is no option and no option's value.
    words: Vec<&'a str>,
    /// Where the command that it runs begins, or the script.
    command: Option<usize>,
    /// The options that take a value are known, and with them the first word that is none.
    knows_values: bool,
}

impl<'a> Args<'a> {
    pub fn read(all: &'a [String], program: &Program) -> Args<'a> {
        let long = |arg: &String| program.takes_value.contains(arg);
        // Without a word about them, letters behind one dash may be anything, as in `-uroot`.
        let short: String = program
            .takes_value
            .iter()
            .filter(|_| !program.whole_words)
            .filter_map(|one| {
                let mut letters = one.strip_prefix('-')?.chars();
                letters.next().filter(|letter| *letter != '-' && letters.next().is_none())
            })
            .collect();
        let dashes = all.iter().position(|arg| arg == "--").unwrap_or(all.len());
        let ends = program.leads || program.scripts.is_some();
        // `uv run bot.py`, `bun run bot.ts`. A script can have that name too: `python3 run bot`.
        let endings = program.scripts.iter().flat_map(|scripts| &scripts.endings);
        let is_script = |word: &String| endings.clone().any(|end| word.ends_with(end.as_str()));
        // `deno run --config deno.json bot.ts`
        let next = |from: usize| {
            let mut words = all[from..].iter();
            loop {
                let word = words.next()?;
                if !word.starts_with('-') {
                    return Some(word);
                }
                if long(word) {
                    words.next();
                }
            }
        };
        let runs =
            |at: usize| all[at] == "run" && (program.leads || next(at + 1).is_some_and(is_script));
        let mut before = program.before;
        let mut args = Args {
            all,
            own: dashes,
            letters: Vec::new(),
            words: Vec::new(),
            command: None,
            knows_values: !program.takes_value.is_empty(),
        };
        let mut at = 0;
        while let Some(arg) = all.get(at) {
            at += 1;
            if at > dashes + 1 || !arg.starts_with('-') {
                let open = ends && args.command.is_none_or(runs);
                // `sudo LANG=C make`
                if open && program.leads && arg.contains('=') {
                    continue;
                }
                if open && before > 0 {
                    before -= 1;
                    continue;
                }
                args.words.push(arg);
                if open {
                    args.command = Some(at - 1);
                }
                // From here on it is said to the other program.
                let most = program.own_words.map_or(usize::MAX, |most| most as usize);
                if args.words.len() > most || args.command.is_some_and(|at| !runs(at)) {
                    args.own = args.own.min(at - 1);
                    break;
                }
            } else if arg.starts_with("--") || long(arg) {
                at += usize::from(long(arg));
            } else if !short.is_empty() {
                // One that takes a value takes the rest of the word, or the next word.
                for (place, letter) in arg.char_indices().skip(1) {
                    // Behind the script they are the script's: `bash plot.sh -n 5`.
                    if args.command.is_none() {
                        args.letters.push(letter);
                    }
                    if short.contains(letter) {
                        at += usize::from(place + letter.len_utf8() == arg.len());
                        break;
                    }
                }
            }
        }
        args
    }

    /// The command that the program runs, if it is one that does.
    pub fn command(&self) -> Option<&'a [String]> {
        self.command.map(|at| &self.all[at..])
    }

    /// It listens to the person once its script is over.
    pub fn goes_on(&self, scripts: &Scripts) -> bool {
        scripts.goes_on.iter().any(|one| self.has(one))
    }

    /// The place of the script that the program runs, unless it is given its lines as an argument, or
    /// only checks them.
    pub fn script(&self, scripts: &Scripts) -> Option<usize> {
        let at = self.command?;
        let code = |one: &String| self.has(one) || *one == self.all[at];
        (!scripts.code.iter().any(code)).then_some(at)
    }

    fn begins(&self, with: &[String]) -> bool {
        let word = self.words.first().filter(|_| self.knows_values).copied();
        let first = self.all.first().map(String::as_str);
        with.iter().any(|one| Some(one.as_str()) == first || Some(one.as_str()) == word)
    }

    fn has(&self, wanted: &str) -> bool {
        let own = &self.all[..self.own.min(self.command.unwrap_or(self.own))];
        if let Some(start) = wanted.strip_suffix('*') {
            return own.iter().any(|arg| arg.starts_with(start));
        }
        let mut letter = wanted.strip_prefix('-').unwrap_or_default().chars();
        let letter = letter.next().filter(|_| letter.next().is_none());
        own.iter().any(|arg| arg == wanted)
            || letter.is_some_and(|letter| self.letters.contains(&letter))
    }
}

pub fn hold(when: &When, args: &Args) -> bool {
    match when {
        When::Always(always) => *always,
        When::Rules(rules) => rules.iter().any(|rule| holds(rule, args)),
    }
}

pub fn holds(rule: &Rule, args: &Args) -> bool {
    let any = |wanted: &[String]| wanted.iter().any(|one| args.has(one));
    (rule.has.is_empty() || any(&rule.has))
        && (rule.also.is_empty() || any(&rule.also))
        && !any(&rule.no)
        && (rule.first.is_empty() || args.begins(&rule.first))
        && rule.words.is_none_or(|most| args.words.len() <= most as usize)
        && rule.words_over.is_none_or(|most| args.words.len() > most as usize)
        && rule.shell_after.as_ref().is_none_or(|after| ends_with_a_shell(args.all, after))
}

/// The last words are a shell and its options, with no script.
fn ends_with_a_shell(args: &[String], after: &[String]) -> bool {
    let shell = |word: &String| is_shell(word.rsplit('/').next().unwrap_or(word));
    let Some(at) = args.iter().rposition(shell) else { return false };
    let set = at
        .checked_sub(1)
        .is_some_and(|before| args[before].starts_with('-') && !after.contains(&args[before]));
    !set && args[at + 1..].iter().all(|arg| arg.starts_with('-'))
}
