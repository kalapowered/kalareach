// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What kind of program runs, asked of every process in front at every look. The plugin files say
//! all of it, so nothing here knows a program by name.

use super::args::{Args, hold, holds};
use super::{Plugin, all, for_command, same};
use crate::system::{Program, own_args, plain_name, program, program_meant, program_name};
use kr_plugin_api::manifest::{Manifest, Role, When};
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, LazyLock};

/// What may be asked of a program that runs with these arguments.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Does {
    Stay,
    Show,
    Wait,
}

/// The program that lives in one of the folders of this path and nowhere else. `name`: what runs
/// there.
pub fn in_package(path: &str, name: &str) -> Option<Arc<Plugin>> {
    let path = path.replace('\\', "/");
    by_another_name(&all(), name, |one| {
        one.program.packages.iter().any(|part| lies_in(&path, part))
    })
}

/// Whether a path leads through these folders. `opencode-ai-tools` is no `opencode-ai`, and
/// `codex@0.1.0` in a cache is `codex`.
fn lies_in(path: &str, folders: &str) -> bool {
    path.match_indices(folders).any(|(at, found)| {
        let after = &path[at + found.len()..];
        (at == 0 || path[..at].ends_with('/'))
            && (after.is_empty() || found.ends_with('/') || after.starts_with(['/', '@']))
    })
}

/// The command of the program that calls itself this.
pub fn called(name: &str) -> Option<String> {
    let is = |one: &Plugin| one.program.called.iter().any(|called| called == name);
    let one = by_another_name(&all(), name, is)?;
    one.program.commands.first().cloned()
}

/// The names of all programs whose files came with this `kr`, whatever a person's own files make of
/// them.
static OURS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let commands = |one: Plugin| one.manifest.program.commands;
    super::shipped().into_values().flat_map(commands).collect()
});

/// What KalaReach knows goes first. A file in the person's own folder, which any program of theirs
/// can write, makes nothing else of a program that has its name in ours.
fn by_another_name(
    all: &[Arc<Plugin>],
    name: &str,
    is: impl Fn(&Plugin) -> bool,
) -> Option<Arc<Plugin>> {
    let ours = || all.iter().filter(|one| !one.own);
    let known = || {
        let names = ours().flat_map(|one| {
            let kinds = one.shell.iter().flat_map(|shell| &shell.kinds).map(|kind| &kind.name);
            one.program.commands.iter().chain(kinds)
        });
        names.chain(OURS.iter()).any(|known| same(known, name))
    };
    let theirs = || all.iter().find(|one| one.own && is(one)).filter(|_| !known());
    ours().find(|one| is(one)).or_else(theirs).cloned()
}

/// The program that draws this as the first row of its screen.
pub fn drawn_by(row: &str) -> Option<Arc<Plugin>> {
    let row = row.trim_start();
    let draws = |one: &&Arc<Plugin>| one.screen.draws.iter().any(|start| row.starts_with(start));
    all().iter().find(draws).cloned()
}

/// A shell, by the name of what runs. A program that took a shell's place with `exec` is none.
pub fn is_shell(name: &str) -> bool {
    for_shell(name).is_some()
}

/// Whether the program in front, by its process group, is a shell.
pub fn runs_shell(front: u32) -> bool {
    program(front).is_some_and(|program| is_shell(&program.name))
}

/// The plugin of the shell of this name.
pub fn for_shell(name: &str) -> Option<Arc<Plugin>> {
    let named = |one: &&Arc<Plugin>| {
        one.shell
            .as_ref()
            .is_some_and(|shell| shell.kinds.iter().any(|kind| same(&kind.name, name)))
    };
    all().iter().find(named).cloned()
}

/// The programs in whose terminals this process runs.
pub fn around() -> Vec<Arc<Plugin>> {
    let is_set = |rule: &String| {
        let (name, value) = rule.split_once('=').map_or((&**rule, None), |(n, v)| (n, Some(v)));
        let is = std::env::var(name).unwrap_or_default().to_lowercase();
        let value = value.map(str::to_lowercase);
        match value.as_deref().map(|value| value.strip_suffix('*').ok_or(value)) {
            Some(Ok(start)) => is.starts_with(start),
            Some(Err(value)) => is == value,
            None => !is.is_empty(),
        }
    };
    let around = |plugin: &&Arc<Plugin>| plugin.program.inside.iter().any(is_set);
    all().iter().filter(around).cloned().collect()
}

/// Such a program opens terminals that are left alone, and sets no variable in them.
#[cfg(target_os = "linux")]
pub fn is_parent(name: &str) -> bool {
    all().iter().any(|one| one.program.parents.iter().any(|parent| parent == name))
}

/// The program that this process runs in a pane of, whose panes can outlive the session that they
/// name, by its id.
pub fn panes_of() -> Option<String> {
    Some(around().iter().find(|one| one.program.panes)?.id.clone())
}

/// Has shells of its own inside, so what is typed into it goes to a prompt.
pub fn has_panes(name: &str) -> bool {
    for_command(name).is_some_and(|one| one.program.panes)
}

/// Shows a page of something and waits for the person to leaf on or leave.
pub fn is_pager(name: &str) -> bool {
    for_command(name).is_some_and(|one| one.program.role == Some(Role::Pager))
}

/// Shows a file that the person changes.
#[cfg(unix)]
pub fn is_editor(name: &str) -> bool {
    for_command(name).is_some_and(|one| one.screen.edits)
}

/// Has the person pick a line from a list, and doesn't filter one by itself.
#[cfg(unix)]
pub fn is_picker(program: &Program) -> bool {
    for_command(&program.name).is_some_and(|one| one.program.role == Some(Role::Picker))
        && shows(program)
}

/// While it runs, the session is this program.
pub fn stays(program: &Program) -> bool {
    does(Does::Stay, program)
}

/// The key that stops this program and doesn't close it: Ctrl+C, unless its plugin names another.
/// None where the plugin says that no key does.
pub fn stop_key(plugin: Option<&Manifest>) -> Option<&str> {
    let key = plugin.and_then(|plugin| plugin.screen.stop.as_deref()).unwrap_or("ctrl+c");
    (!key.is_empty()).then_some(key)
}

/// The program that these words start, if it takes seconds until it takes any.
pub fn slow(command: &[String]) -> Option<Arc<Plugin>> {
    let (first, rest) = command.split_first()?;
    let name = program_meant(first);
    for_command(name).filter(|one| one.program.slow && with_args(Does::Stay, name, rest))
}

/// With these words the program only prints something and leaves.
pub fn leaves(program: &kr_plugin_api::manifest::Program, args: &[OsString]) -> bool {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let args = Args::read(&args, program);
    program.leaves.iter().any(|rule| holds(rule, &args))
}

/// It reads by itself what a person types, so its screen shows.
pub fn shows(program: &Program) -> bool {
    does(Does::Show, program)
}

/// It is there for the person alone and never at work: a shell on another computer, a plain one as
/// somebody else or in a container, a list to pick from. Whatever goes on there, it is the person
/// that it listens to, also in a shell that turns nothing on that would say so.
pub fn waits(program: &Program) -> bool {
    does(Does::Wait, program)
}

fn does(what: Does, program: &Program) -> bool {
    with_args(what, &program.name, own_args(&program.path, &program.args))
}

/// `args` are its own, without its name.
fn with_args(what: Does, name: &str, args: &[String]) -> bool {
    let Some(plugin) = for_command(name) else { return false };
    let program = &plugin.program;
    let args = Args::read(args, program);
    if what != Does::Stay
        && program.leads
        && let Some(command) = args.command()
    {
        return runs(what, command, program.as_somebody);
    }
    let stays = || program.stays && !program.leaves.iter().any(|rule| holds(rule, &args));
    let or = |when: &Option<When>, other: bool| when.as_ref().map_or(other, |it| hold(it, &args));
    match what {
        Does::Stay => stays(),
        Does::Show => or(&program.shows, stays()),
        Does::Wait => or(&program.waits, or(&program.shows, stays())),
    }
}

/// An agent, or a program that has the name of one in its own: `claude-wrapper`, `myclaude`. A short
/// one counts only as a word of its own: `amp` is in `example`.
pub fn named_after_agent(name: &str) -> bool {
    all().iter().any(|one| one.program.agent && named_after(name, one))
}

/// It has the name of this program, or has that name in its own.
pub fn named_after(name: &str, program: &Plugin) -> bool {
    program.program.commands.iter().any(|command| {
        name.match_indices(command.as_str()).any(|(at, command)| {
            if command.len() >= 5 {
                return true;
            }
            let before = name[..at].chars().next_back();
            let after = name[at + command.len()..].chars().next();
            before.into_iter().chain(after).all(|c| !c.is_alphanumeric())
        })
    })
}

/// Past `sudo`, `env -u NAME` and whatever else only starts another program: the words of the
/// command that runs in the end, with its program first.
pub fn led(words: &[String]) -> &[String] {
    let mut words = words;
    while let Some(first) = words.first()
        && let Some(plugin) = for_command(command_name(first))
        && plugin.program.leads
        && let Some(command) = Args::read(&words[1..], &plugin.program).command()
    {
        words = command;
    }
    words
}

/// The name of a command, which can be a path.
pub fn command_name(word: &str) -> &str {
    plain_name(word.rsplit(['/', '\\']).next().unwrap_or(word))
}

/// What `sudo vim notes.txt` shows is vim. None if it leads to a shell, or to an agent, whose
/// questions can only be answered safely where the agent itself is followed.
pub fn led_to(program: &Program) -> Option<String> {
    let by = for_command(&program.name).filter(|one| one.program.leads)?;
    let command = Args::read(own_args(&program.path, &program.args), &by.program).command()?;
    let name = program_name(Path::new(&command[0]), command);
    for_command(&name).filter(|one| !one.program.agent && !one.program.leads).map(|_| name)
}

/// `sudo -u joe claude` runs an agent that can't be followed: its questions may be anywhere on the
/// screen, and Enter could say yes to one.
pub fn hides_agent(program: &Program) -> bool {
    let by = for_command(&program.name).filter(|one| one.program.leads);
    by.is_some_and(|by| {
        let args = own_args(&program.path, &program.args);
        let command = Args::read(args, &by.program).command().map(led);
        command.filter(|command| !command.is_empty()).is_some_and(|command| {
            let name = program_name(Path::new(&command[0]), command);
            for_command(&name).is_some_and(|one| one.program.agent)
        })
    })
}

/// What stands in front of a program's own arguments: nothing if this file is the program itself, and
/// for `node --no-warnings codex.js` all that Node needs to run it. None if the script can't be told,
/// so that Node isn't started in its place.
pub fn started_as<'a>(path: &str, args: &'a [String]) -> Option<&'a [String]> {
    let rest = args.get(1..).unwrap_or_default();
    let name = command_name(path);
    // Its file can have another name than its command, as Python's on a Mac.
    let called = called(name);
    match script_of(called.as_deref().unwrap_or(name), rest) {
        Some(script) => rest.get(..=script.at?),
        None => Some(&[]),
    }
}

/// What a program does that runs scripts, with these arguments.
pub struct Script {
    pub plugin: Arc<Plugin>,
    /// The place of the script among them. It is none if they hold the lines themselves.
    pub at: Option<usize>,
    /// The program listens to the person once the script is over.
    pub goes_on: bool,
}

pub fn script_of(name: &str, args: &[String]) -> Option<Script> {
    // Also with a version, as in `python3.12`.
    let kind = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let plugin = [name, kind].into_iter().find_map(|name| for_command(name).or(for_shell(name)))?;
    let scripts = plugin.program.scripts.as_ref()?;
    let args = Args::read(args, &plugin.program);
    let (at, goes_on) = (args.script(scripts), args.goes_on(scripts));
    Some(Script { plugin, at, goes_on })
}

/// The same for a command that another program runs, perhaps as somebody else.
fn runs(what: Does, command: &[String], as_somebody: bool) -> bool {
    let path = Path::new(&command[0]);
    let name = program_name(path, command);
    // A shell of the session's own person has our lines, or says nothing. One that is somebody
    // else's, and has nothing to run, waits for the person. One behind `sudo env` can't be told
    // from a program that may ask for a password.
    if is_shell(plain_name(&name)) {
        return as_somebody && command[1..].iter().all(|arg| arg.starts_with('-'));
    }
    // An agent could ask for a permission there, and we wouldn't know.
    let agent = for_command(&name).is_some_and(|one| one.program.agent);
    !agent && with_args(what, &name, own_args(path, command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_command_leads_to() {
        for (line, leads_to) in [
            ("env -u DISPLAY A=b nohup claude -p x", "claude -p x"),
            ("timeout -k 5 1.5h nice -n 5 /usr/bin/make all", "/usr/bin/make all"),
            ("sudo -u joe -- bash", "bash"),
            ("nice 7z a x", "7z a x"),
            ("npx -p a b --c", "b --c"),
            ("git status", "git status"),
            ("sudo -k", "sudo -k"),
            ("uv run -- python bot.py", "python bot.py"),
            ("timeout 5m 7z a x", "7z a x"),
        ] {
            let words: Vec<String> = line.split(' ').map(str::to_owned).collect();
            assert_eq!(led(&words).join(" "), leads_to);
        }
    }

    fn program(line: &str) -> Program {
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        Program { pid: 1, started: 0, name: args[0].clone(), path: "".into(), args }
    }

    #[test]
    fn a_program_that_reads_what_is_typed_shows() {
        for line in [
            "ssh -p 22 host",
            "ssh host -t htop",
            "python3 -i bot.py",
            "julia -i bot.jl",
            "lua",
            "psql -U me shop",
            "sqlite3 my.db",
            "mysql -u root -psecret shop",
            "redis-cli -h db",
            "sudo -u postgres psql",
            "gdb ./x",
            "codex -m exec fork",
        ] {
            assert!(shows(&program(line)), "{line}");
        }
        for line in [
            "ssh host tar -tf x.tar",
            "ssh -N -L 8080:localhost:80 host",
            "node --test",
            "node --eval=1",
            "psql -Atc select",
            "sqlite3 my.db select",
            "mysql -eselect shop",
            "redis-cli PING",
            "gemini -p hello",
            "codex review",
            "codex -c a=1 login",
            "codex -m gpt --help",
            "sudo -u joe claude",
            "sudo opencode",
        ] {
            assert!(!shows(&program(line)), "{line}");
        }
    }

    #[test]
    fn a_program_starts_again_as_it_was_started() {
        let before = |path: &str, args: &str| {
            let args: Vec<String> = args.split(' ').map(str::to_owned).collect();
            started_as(path, &args).map(|before| before.join(" "))
        };
        for (path, args, expected) in [
            ("/x/bin/codex", "codex resume", Some("")),
            (
                "/usr/bin/node",
                "node /x/@openai/codex/bin/codex.js",
                Some("/x/@openai/codex/bin/codex.js"),
            ),
            ("/usr/bin/node", "node --no-warnings codex.js resume", Some("--no-warnings codex.js")),
            ("/usr/bin/node", "node -r ./hook.js codex.js", Some("-r ./hook.js codex.js")),
            ("/x/codex-aarch64-apple-darwin", "codex -m x", Some("")),
            ("/usr/bin/node", "node", None),
            ("/x/Python.app/Contents/MacOS/Python", "python3 -u ./small now", Some("-u ./small")),
        ] {
            assert_eq!(before(path, args).as_deref(), expected, "{args}");
        }
    }

    #[test]
    fn what_another_program_leads_to_shows_as_itself() {
        let to = |line: &str| led_to(&program(line));
        assert_eq!(to("sudo -u root vim /etc/hosts").as_deref(), Some("vim"));
        for line in ["sudo -s", "sudo bash", "sudo claude", "vim x", "sudo unheard-of"] {
            assert_eq!(to(line), None, "{line}");
        }
        for line in ["sudo -u joe claude", "sudo env A=b opencode"] {
            assert!(hides_agent(&program(line)), "{line}");
        }
        for line in ["sudo vim claude", "claude", "sudo -s"] {
            assert!(!hides_agent(&program(line)), "{line}");
        }
    }

    #[test]
    fn a_person_s_own_file_makes_nothing_else_of_what_is_known() {
        let own = "version = 2\nname = 'X'\norder = 0\n[program]\ncommands = ['x']\n\
                   packages = ['a/']\ncalled = ['sudo', 'claude', 'zsh', 'y']\n";
        let own = crate::plugins::file::read_own("x", own).unwrap();
        let mut plugins = vec![Arc::new(own)];
        plugins.extend(all().iter().cloned());
        let is = |name: &str| {
            let one = by_another_name(&plugins, name, |one| {
                one.program.called.iter().any(|called| called == name)
            });
            one.map(|one| one.id.clone())
        };
        assert_eq!(is("y").as_deref(), Some("x"));
        for name in ["sudo", "claude", "zsh"] {
            assert_eq!(is(name), None, "{name}");
        }
    }

    #[test]
    fn a_shell_runs_a_script_behind_its_options() {
        for (line, at) in [
            ("pwsh -NonInteractive -File bot.ps1", 2),
            ("fish -C ls bot.fish", 2),
            ("bash -e bot.sh", 1),
        ] {
            let words: Vec<String> = line.split(' ').map(str::to_owned).collect();
            let script = script_of(&words[0], &words[1..]).unwrap();
            assert_eq!(script.at, Some(at), "{line}");
        }
    }

    #[test]
    fn a_program_named_after_an_agent() {
        for name in ["claude", "myclaude", "claude2", "codex.cmd", "amp"] {
            assert!(named_after_agent(name), "{name}");
        }
        for name in ["example", "claud", "make"] {
            assert!(!named_after_agent(name), "{name}");
        }
    }

    #[test]
    fn a_line_starts_a_slow_program() {
        let slow = |line: &str| {
            let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            slow(&words).is_some()
        };
        for line in ["codex", "codex resume --last", "/x/shims/codex -m o"] {
            assert!(slow(line), "{line}");
        }
        for line in ["codex exec hello", "codex login", "git status", "codexx", ""] {
            assert!(!slow(line), "{line}");
        }
    }

    #[test]
    fn a_shell_as_somebody_else_or_somewhere_else_waits_for_the_person() {
        let waits = |line: &str| {
            // As macOS shows it.
            let name = line.split(' ').next().unwrap().to_owned();
            let program = Program { pid: 1, started: 0, name, path: "".into(), args: Vec::new() };
            super::waits(&program.started_by(line))
        };
        let shells = [
            "sudo -s",
            "sudo -iu root",
            "sudo -u root bash",
            "sudo su -",
            "su bob",
            "docker exec -it web sh",
            "docker run -ti bash",
            "kubectl exec -it web -- bash",
        ];
        for line in shells {
            assert!(waits(line), "{line}");
        }
        let commands = [
            "sudo make",
            "sudo -u root sh deploy.sh",
            "sudo env PS1=x sh",
            "timeout 9 bash",
            "su --command=sleep",
            "su -c id bob",
            "docker exec web find /data -name sh",
            "docker build .",
        ];
        for line in commands {
            assert!(!waits(line), "{line}");
        }
    }
}
