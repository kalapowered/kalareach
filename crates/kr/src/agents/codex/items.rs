// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Codex's items as items of a conversation.

use crate::really::away;
use kr_wire::{FileRef, RunState, What};
use serde_json::Value;
use std::path::Path;

/// How much of a command's output an item carries. The rest is one tap away.
const LINES: usize = 40;
const BYTES: usize = 6000;
const DIFF: usize = 60_000;
/// The longest title of a command's row, in characters.
const TITLE: usize = 120;

/// What a person's answer to a question of Codex's looks like in the conversation on the wire.
const REPLY: &str = "<send_user_message_question_reply>";

/// The items that show one of Codex's. Nothing for those that a person needn't see.
pub fn shown(item: &Value, done: bool, folder: &str) -> Vec<(String, What)> {
    let Some(id) = item["id"].as_str() else { return Vec::new() };
    let text = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
    let what = match item["type"].as_str().unwrap_or_default() {
        "userMessage" => said(item),
        "agentMessage" => {
            let text = text("text");
            (!text.trim().is_empty()).then_some(What::Wrote { text, writing: !done })
        }
        "reasoning" => {
            let text = strings(&item["summary"]).join("\n\n");
            (!text.trim().is_empty()).then_some(What::Thought { text })
        }
        "plan" => Some(What::Plan { text: text("text") }),
        "commandExecution" => Some(command(item, folder)),
        "fileChange" => return changes(id, item, folder),
        "mcpToolCall" => {
            let title = format!("{}: {}", text("server"), text("tool"));
            let detail = brief(&item["arguments"]);
            let output = item["error"]["message"].as_str().map_or_else(
                || {
                    let parts = item["result"]["content"].as_array();
                    let parts = parts.into_iter().flatten();
                    parts.filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n")
                },
                str::to_owned,
            );
            Some(tool(title, detail, state(&item["status"]), &output, item))
        }
        "dynamicToolCall" => {
            Some(tool(text("tool"), brief(&item["arguments"]), state(&item["status"]), "", item))
        }
        "webSearch" => {
            let query = item["query"].as_str().filter(|query| !query.is_empty());
            let title = query.map_or_else(
                || "Search the web".to_owned(),
                |query| format!("Search the web: {query}"),
            );
            let state = if done { RunState::Good } else { RunState::Running };
            Some(tool(title, String::new(), state, "", item))
        }
        "imageView" => Some(What::File { file: file(&text("path")) }),
        "imageGeneration" => item["savedPath"].as_str().map(|path| What::File { file: file(path) }),
        "subAgentActivity" => {
            let name = text("agentPath");
            let name = name.rsplit('/').next().unwrap_or_default();
            let kind = text("kind");
            let state = match kind.as_str() {
                "interrupted" => RunState::Stopped,
                _ => RunState::Good,
            };
            Some(tool(format!("Helper {name}: {kind}"), String::new(), state, "", item))
        }
        "collabAgentToolCall" => {
            let title = match text("tool").as_str() {
                "spawnAgent" => "Start a helper",
                "sendInput" => "Tell a helper something",
                "wait" => "Wait for helpers",
                "closeAgent" => "Close a helper",
                _ => "Work with a helper",
            };
            let detail = text("prompt");
            Some(tool(title.to_owned(), detail, state(&item["status"]), "", item))
        }
        "contextCompaction" => done.then(|| What::Note {
            text: "Codex summarised the conversation to make room.".into(),
            bad: false,
        }),
        "enteredReviewMode" => {
            Some(What::Note { text: format!("Review: {}", text("review")), bad: false })
        }
        _ => None,
    };
    what.map(|what| (id.to_owned(), what)).into_iter().collect()
}

fn strings(list: &Value) -> Vec<String> {
    let list = list.as_array().into_iter().flatten();
    list.filter_map(|entry| entry.as_str().map(str::to_owned)).collect()
}

fn said(item: &Value) -> Option<What> {
    let mut words = Vec::new();
    let mut files = Vec::new();
    for part in item["content"].as_array().into_iter().flatten() {
        match part["type"].as_str().unwrap_or_default() {
            "text" => words.push(part["text"].as_str().unwrap_or_default().to_owned()),
            "localImage" => files.extend(part["path"].as_str().map(file)),
            "skill" => words.extend(part["name"].as_str().map(|name| format!("${name}"))),
            _ => {}
        }
    }
    let mut text = words.join("\n");
    if let Some(replies) = text.strip_prefix(REPLY) {
        let replies = replies.trim().trim_end_matches("</send_user_message_question_reply>");
        if let Ok(replies) = serde_json::from_str::<Vec<Value>>(replies.trim()) {
            let answers = replies.iter().filter_map(|reply| reply["answer"].as_str());
            text = answers.collect::<Vec<_>>().join("\n");
        }
    }
    (!text.is_empty() || !files.is_empty()).then_some(What::Said {
        text,
        files,
        queued: false,
        held: false,
    })
}

fn state(status: &Value) -> RunState {
    match status.as_str().unwrap_or_default() {
        "inProgress" => RunState::Running,
        "completed" => RunState::Good,
        "failed" => RunState::Failed,
        "declined" | "interrupted" => RunState::Stopped,
        _ => RunState::Unknown,
    }
}

fn tool(title: String, detail: String, state: RunState, output: &str, item: &Value) -> What {
    let (output, more) = tail(output);
    What::Ran {
        title,
        detail,
        state,
        output,
        more,
        exit: None,
        took: item["durationMs"].as_u64(),
        folder: None,
        icon: String::new(),
    }
}

/// The arguments of a tool on one short line.
fn brief(arguments: &Value) -> String {
    let text = match arguments {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    match text.char_indices().nth(200) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

fn command(item: &Value, folder: &str) -> What {
    let line = item["command"].as_str().unwrap_or_default();
    let line = unwrapped(line);
    let exit = item["exitCode"].as_i64().map(|exit| exit as i32);
    let state = match (state(&item["status"]), exit) {
        (RunState::Good, Some(exit)) if exit != 0 => RunState::Failed,
        (state, _) => state,
    };
    let (output, more) = tail(&settled(item["aggregatedOutput"].as_str().unwrap_or_default()));
    let (title, detail) = match explored(&item["commandActions"]) {
        Some(explored) => (explored, line),
        None => headline(&line),
    };
    let cwd = item["cwd"].as_str().filter(|cwd| *cwd != folder);
    What::Ran {
        title,
        detail,
        state,
        output,
        more,
        exit,
        took: item["durationMs"].as_u64(),
        folder: cwd.map(str::to_owned),
        icon: String::new(),
    }
}

/// The first line of a command, which titles its row, and what the opened row shows: the lines
/// after it, or all of them where the first had to be cut. A script in the title would fill the line
/// under the session's name, too.
pub fn headline(command: &str) -> (String, String) {
    let command = command.trim();
    let (first, rest) = command.split_once('\n').unwrap_or((command, ""));
    match first.char_indices().nth(TITLE) {
        Some((end, _)) => (format!("{}…", &first[..end]), command.to_owned()),
        None => (first.trim_end().to_owned(), rest.to_owned()),
    }
}

/// "Read a.rs, b.rs" for a command that only looks around.
fn explored(actions: &Value) -> Option<String> {
    let actions = actions.as_array().filter(|actions| !actions.is_empty())?;
    let mut read = Vec::new();
    let mut other = Vec::new();
    for action in actions {
        let path = action["path"].as_str();
        match action["type"].as_str()? {
            "read" => read.push(action["name"].as_str()?.to_owned()),
            "listFiles" => {
                other.push(path.map_or("List files".to_owned(), |path| format!("List {path}")))
            }
            "search" => {
                let query = action["query"].as_str()?;
                other.push(match path {
                    Some(path) => format!("Search {path} for {query}"),
                    None => format!("Search for {query}"),
                });
            }
            _ => return None,
        }
    }
    if !read.is_empty() {
        read.dedup();
        other.insert(0, format!("Read {}", read.join(", ")));
    }
    Some(other.join(", "))
}

/// The command inside `/bin/zsh -lc '...'`, or on Windows `pwsh.exe -Command '...'`.
pub fn unwrapped(line: &str) -> String {
    // Codex writes the words of the command as a POSIX shell would read them.
    let words = shlex::split(line).unwrap_or_default();
    if let [shell, between @ .., flag, script] = words.as_slice() {
        let posix_name = shell.rsplit('/').next().unwrap_or_default();
        let name = shell.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
        let posix = matches!(posix_name, "sh" | "bash" | "zsh" | "fish")
            && between.is_empty()
            && matches!(flag.as_str(), "-c" | "-lc");
        // Only flags that change nothing about the script: any other stays in view.
        let power = matches!(name.as_str(), "pwsh.exe" | "powershell.exe")
            && flag.eq_ignore_ascii_case("-command")
            && between.iter().all(|flag| {
                flag.eq_ignore_ascii_case("-nologo") || flag.eq_ignore_ascii_case("-noprofile")
            });
        if posix || power {
            return script.clone();
        }
    }
    line.to_owned()
}

fn settled(raw: &str) -> String {
    // Codex takes output from pipes, where a new line doesn't go back to the left as in a terminal.
    crate::term::settle(raw.replace('\n', "\r\n").as_bytes(), 500)
}

/// The last lines of an output, and whether there is more before them.
pub fn tail(output: &str) -> (String, bool) {
    let output = output.trim_end();
    let mut start = output.len().saturating_sub(BYTES);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    let lines = output[start..].lines().count();
    let kept = &output[start..];
    let kept = match lines.checked_sub(LINES) {
        Some(drop) if drop > 0 => kept.splitn(drop + 1, '\n').last().unwrap_or_default(),
        _ => kept,
    };
    (kept.to_owned(), kept.len() < output.len())
}

fn changes(id: &str, item: &Value, folder: &str) -> Vec<(String, What)> {
    let status = state(&item["status"]);
    let changes = item["changes"].as_array().into_iter().flatten().enumerate();
    changes
        .filter_map(|(number, change)| {
            let path = change["path"].as_str()?;
            let id = format!("{id}/{number}");
            let what = if status == RunState::Good {
                let kind = change["kind"]["type"].as_str().unwrap_or_default();
                let (diff, added, removed) = unified(kind, change["diff"].as_str()?);
                let created = kind == "add";
                What::Edited { file: file(path), created, added, removed, diff }
            } else {
                let name = path.strip_prefix(folder).map_or(path, |p| p.trim_start_matches('/'));
                tool(format!("Edit {name}"), String::new(), status, "", item)
            };
            Some((id, what))
        })
        .collect()
}

/// A change as a unified diff. For a new or deleted file Codex gives its whole text.
pub fn diff(kind: &str, text: &str) -> String {
    match kind {
        "add" | "delete" => {
            let mark = if kind == "add" { '+' } else { '-' };
            let lines = text.lines().count();
            let range = if kind == "add" {
                format!("@@ -0,0 +1,{lines} @@")
            } else {
                format!("@@ -1,{lines} +0,0 @@")
            };
            std::iter::once(range)
                .chain(text.lines().map(|line| format!("{mark}{line}")))
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => text.to_owned(),
    }
}

/// The diff of a change as a conversation carries it, and how many lines it adds and removes.
pub fn unified(kind: &str, text: &str) -> (String, u32, u32) {
    let diff = diff(kind, text);
    let count = |mark: char, header: &str| {
        diff.lines().filter(|line| line.starts_with(mark) && !line.starts_with(header)).count()
            as u32
    };
    let (added, removed) = (count('+', "+++ "), count('-', "--- "));
    let diff = if diff.len() > DIFF {
        let mut end = DIFF;
        while !diff.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n...", &diff[..end])
    } else {
        diff
    };
    (diff, added, removed)
}

pub fn file(path: &str) -> FileRef {
    let local = Path::new(path);
    let name = local.file_name().map_or(path.into(), |name| name.to_string_lossy());
    let kind = local.extension().and_then(|end| end.to_str()).unwrap_or_default();
    let mime = match kind.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "md" => "text/markdown",
        "html" => "text/html",
        "txt" | "rs" | "ts" | "tsx" | "js" | "py" | "go" | "json" | "toml" => "text/plain",
        _ => "",
    };
    let found = (!away(local)).then(|| local.metadata());
    let size = found.and_then(Result::ok).map_or(0, |found| found.len());
    FileRef { path: path.to_owned(), name: name.into_owned(), size, mime: mime.into() }
}

/// Addresses of web apps on this machine that a text names: the port and the address.
pub fn links(text: &str) -> Vec<(u16, String)> {
    let mut found = Vec::new();
    for (start, _) in text.match_indices("http") {
        let rest = &text[start..];
        let end = rest.find(|c: char| c.is_whitespace() || "\"'`<>)]}\x1b".contains(c));
        let address = rest[..end.unwrap_or(rest.len())].trim_end_matches(['.', ',', ':', ';']);
        let Some(host) = address.split_once("://").map(|(_, host)| host) else { continue };
        let host = host.split(['/', '?', '#']).next().unwrap_or_default();
        let Some((name, port)) = host.rsplit_once(':') else { continue };
        let local = matches!(name, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]" | "[::]");
        if let (true, Ok(port)) = (local, port.parse())
            && !found.iter().any(|(old, _)| *old == port)
        {
            found
                .push((port, address.replace("0.0.0.0", "localhost").replace("[::]", "localhost")));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn takes_the_shell_off_a_command() {
        assert_eq!(unwrapped("/bin/zsh -lc 'cargo test'"), "cargo test");
        assert_eq!(unwrapped("/bin/bash -lc 'echo '\\''a'\\'''"), "echo 'a'");
        assert_eq!(unwrapped("zsh -c ls"), "ls");
        assert_eq!(unwrapped("git log -c"), "git log -c");
        let windows = r#""C:\\Program Files\\PowerShell\\7\\pwsh.exe" -Command 'New-Item a.txt'"#;
        assert_eq!(unwrapped(windows), "New-Item a.txt");
        assert_eq!(unwrapped("powershell.exe -NoProfile -Command ls"), "ls");
        let hidden = "powershell.exe -WindowStyle Hidden -Command ls";
        assert_eq!(unwrapped(hidden), hidden);
        // Quotes of both kinds and several lines, quoted in pieces.
        let script = "cat > e.html <<'EOF'\n<p class=\"a\">it's $HOME \\ # here</p>\nEOF";
        let line = shlex::try_join(["/bin/zsh", "-lc", script]).expect("a line");
        assert_eq!(unwrapped(&line), script);
        // As Codex's own release of shlex writes it: one word quoted in two ways.
        let line = r#"/bin/zsh -lc "python3 - <<'PY'
Path(\"tides.html\").write_text(\"\"\"<"'!doctype html>
<p class="a">
""")
PY'"#;
        let script = r#"python3 - <<'PY'
Path("tides.html").write_text("""<!doctype html>
<p class="a">
""")
PY"#;
        assert_eq!(unwrapped(line), script);
    }

    #[test]
    fn titles_a_command_by_its_first_line() {
        assert_eq!(headline("cargo test"), ("cargo test".into(), String::new()));
        let script = "cat > a <<'EOF'\none\nEOF\n";
        assert_eq!(headline(script), ("cat > a <<'EOF'".into(), "one\nEOF".into()));
        let long = "x".repeat(200);
        assert_eq!(headline(&long), (format!("{}…", "x".repeat(TITLE)), long));
    }

    #[test]
    fn keeps_the_end_of_a_long_output() {
        let output: String = (1..=100).map(|line| format!("{line}\n")).collect();
        let (kept, more) = tail(&output);
        assert!(more);
        assert_eq!(kept.lines().count(), LINES);
        assert!(kept.ends_with("100"));
        assert_eq!(tail("a\nb\n"), ("a\nb".into(), false));
    }

    #[test]
    fn counts_the_lines_of_a_change() {
        let (diff, added, removed) = unified("add", "a\nb\n");
        assert_eq!((diff.as_str(), added, removed), ("@@ -0,0 +1,2 @@\n+a\n+b", 2, 0));
        assert_eq!(unified("update", "@@ -1 +1 @@\n-a\n+b\n").1, 1);
    }

    #[test]
    fn reads_output_as_a_person_saw_it() {
        assert_eq!(settled("one\ntwo\n10%\r100%\n"), "one\ntwo\n100%");
    }

    #[test]
    fn finds_web_apps() {
        let found = links("Ready on http://0.0.0.0:5173/app. See https://example.com:443/x");
        assert_eq!(found, [(5173, "http://localhost:5173/app".to_owned())]);
    }

    #[test]
    fn shows_a_tool_as_one_line() {
        let item = json!({
            "id": "c1", "type": "commandExecution", "status": "completed", "exitCode": 2,
            "command": "/bin/zsh -lc 'cat a.rs'", "cwd": "/w",
            "commandActions": [{ "type": "read", "name": "a.rs", "command": "cat a.rs", "path": "/w/a.rs" }],
            "aggregatedOutput": "x\n",
        });
        let shown = shown(&item, true, "/w");
        let [(id, What::Ran { title, detail, state, folder, .. })] = &shown[..] else {
            panic!("{shown:?}");
        };
        assert_eq!((id.as_str(), title.as_str(), detail.as_str()), ("c1", "Read a.rs", "cat a.rs"));
        assert_eq!((*state, folder), (RunState::Failed, &None));
    }

    #[test]
    fn reads_an_answer_to_a_question_as_words() {
        let text = format!(
            "{REPLY}\n[{{\"answer\":\"Pear\",\"question\":\"Which?\"}}]\n</send_user_message_question_reply>"
        );
        let item = json!({ "id": "u", "type": "userMessage", "content": [{ "type": "text", "text": text }] });
        assert_eq!(
            shown(&item, true, "/")[0].1,
            What::Said { text: "Pear".into(), files: Vec::new(), queued: false, held: false }
        );
    }
}
