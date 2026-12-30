// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the tool call that asks for a permission is going to do, from its own input. OpenCode's
//! request names parts of it at most: of a command, only the programs that it finds in it.

use crate::agents::claude::changed_lines;
use crate::change::{self, Files, resolved};
use serde_json::Value;

/// The tool that asks, and its input. With OpenCode's code tool that is the call of a tool which
/// runs inside it, and with several of those we can't tell which one asks.
pub fn tool<'a>(call: &'a Value, action: &str) -> Option<(&'a str, &'a Value)> {
    let name = call["name"].as_str()?;
    if name != "execute" {
        return Some((name, &call["state"]["input"]));
    }
    let inner = call["state"]["metadata"]["toolCalls"].as_array()?;
    let mut running = inner.iter().filter(|one| {
        one["status"] == "running" && (action != "shell" || one["tool"].as_str().is_some_and(shell))
    });
    let one = running.next()?;
    let only = running.next().is_none();
    only.then_some((one["tool"].as_str()?, &one["input"]))
}

/// OpenCode runs a call of "bash" as one of its shell.
fn shell(name: &str) -> bool {
    name.eq_ignore_ascii_case("shell") || name.eq_ignore_ascii_case("bash")
}

/// The command of a call of the shell, and the folder that it runs in where that isn't the
/// session's. `works` is where the conversation works.
pub fn command(name: &str, input: &Value, works: &str, folder: &str) -> Option<String> {
    let command = input["command"].as_str().filter(|_| shell(name))?;
    let at = input["workdir"].as_str().map(|at| resolved(at, works));
    let at = at.as_deref().unwrap_or(works);
    Some(match at == folder || at.is_empty() {
        true => command.to_owned(),
        false => format!("{command}\nin {at}"),
    })
}

/// The file or folder that a call names, in full.
pub fn path(input: &Value, works: &str) -> Option<String> {
    input["path"].as_str().map(|path| resolved(path, works))
}

/// What a call does, in words, for a permission that is about one side of it, such as the folder
/// that it goes into.
pub fn does(name: &str, input: &Value, works: &str, folder: &str) -> String {
    let field = |key: &str| input[key].as_str();
    let at = || path(input, works);
    let said = match name {
        _ if shell(name) => {
            command(name, input, works, folder).map(|command| format!("to run: {command}"))
        }
        "read" => at().map(|path| format!("to read {path}")),
        "write" | "edit" => at().map(|path| format!("to change {path}")),
        "glob" | "grep" => field("pattern").map(|pattern| {
            format!("to look for {pattern} in {}", at().unwrap_or_else(|| works.to_owned()))
        }),
        "webfetch" => field("url").map(str::to_owned),
        "websearch" => field("query").map(str::to_owned),
        "subagent" | "task" => field("prompt")
            .map(|prompt| format!("{}: {prompt}", field("agent").unwrap_or_default())),
        _ => None,
    };
    // A tool that isn't known, or one without what it is known by: all that it is given.
    said.unwrap_or_else(|| format!("for {name} {input}"))
}

/// A call that writes files: their names go into `files`, and what it puts there comes back as the
/// lines of a change. Where OpenCode may change files without asking, its question about the folder
/// is the only one there is for a write outside the project.
pub fn writes(name: &str, input: &Value, works: &str, files: &mut Files) -> Option<String> {
    let lines = match name {
        "write" => {
            files.paths = vec![path(input, works)?];
            files.whole = Some("file".to_owned());
            changed_lines("", input["content"].as_str()?)
        }
        "edit" => {
            let path = path(input, works)?;
            let (old, new) = (input["oldString"].as_str()?, input["newString"].as_str()?);
            files.every_place = input["replaceAll"] == true;
            // Whole lines: a piece of one can hide what the rest of it turns into.
            let lines = match change::whole_lines(&path, old, new, files.every_place) {
                Some((old, new, same)) => {
                    files.unshown = !same;
                    changed_lines(&old, &new)
                }
                None => {
                    files.unshown = !old.is_empty();
                    changed_lines(old, new)
                }
            };
            files.paths = vec![path];
            lines
        }
        "patch" => {
            const NAMES: [&str; 4] =
                ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "];
            let mut lines = String::new();
            for line in input["patchText"].as_str()?.lines() {
                if let Some(name) = NAMES.iter().find_map(|head| line.strip_prefix(head)) {
                    files.paths.push(resolved(name.trim(), works));
                    files.deleted += usize::from(line.starts_with("*** Delete"));
                } else if line.starts_with(['+', '-']) {
                    lines.push_str(line);
                    lines.push('\n');
                }
            }
            files.paths.sort();
            files.paths.dedup();
            lines
        }
        _ => return None,
    };
    // One that doesn't name its file can't be placed.
    files.more = files.paths.is_empty();
    Some(lines)
}

/// The files that a patch moves: from where, and to where.
pub fn moves<'a>(name: &str, input: &'a Value) -> Vec<(&'a str, &'a str)> {
    let patch = input["patchText"].as_str().filter(|_| name == "patch").unwrap_or_default();
    let mut from = None;
    let mut moved = Vec::new();
    for line in patch.lines() {
        if let Some(path) = line.strip_prefix("*** Update File: ") {
            from = Some(path.trim());
        } else if let (Some(to), Some(from)) = (line.strip_prefix("*** Move to: "), from) {
            moved.push((from, to.trim()));
        }
    }
    moved
}
