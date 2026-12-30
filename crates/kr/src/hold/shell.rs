// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a holder has to be told about the shell that it starts. It knows none by name.

use super::Start;
use crate::system;

pub fn describe(start: &mut Start) {
    start.shells = system::SHELLS.iter().map(|&name| name.to_owned()).collect();
    #[cfg(windows)]
    windows::describe(start);
}

#[cfg(windows)]
mod windows {
    use super::Start;
    use std::ffi::{OsStr, OsString};

    pub fn describe(start: &mut Start) {
        let name = start.shell.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let title = match name.to_lowercase().as_str() {
            "pwsh" | "powershell" => {
                // It would greet the person again in the same window.
                start.args = vec!["-NoLogo".into()];
                "PowerShell"
            }
            // Git Bash, whose windows are login shells. Its profile would go to the home folder.
            "bash" if start.login => {
                start.env.push(("CHERE_INVOKING".into(), "1".into()));
                start.args = vec!["--login".into(), "-i".into()];
                &name
            }
            "cmd" => {
                mark_prompts(&mut start.env, &start.session);
                "Command Prompt"
            }
            _ => &name,
        };
        start.title = Some(title.to_owned());
    }

    /// cmd draws its prompt from `PROMPT`, so that says where a prompt starts and ends (OSC 133 A
    /// and B), around what the person has there. cmd can't say when a command starts.
    fn mark_prompts(env: &mut Vec<(OsString, OsString)>, session: &str) {
        const MARK: &str = "$E]133;A;aid=";
        const END: &str = "$E]133;B;aid=";
        let at = env.iter().position(|(name, _)| name.eq_ignore_ascii_case("PROMPT"));
        let own = at.map(|at| env.remove(at).1);
        let own = own.as_deref().and_then(OsStr::to_str).unwrap_or("$P$G");
        // Inherited from a session, the marks of that one are around it.
        let marked = own.strip_prefix(MARK).and_then(|rest| rest.split_once(r"$E\"));
        let own =
            marked.map_or(own, |(_, rest)| rest.rsplit_once(END).map_or(rest, |(own, _)| own));
        let marked = format!(r"{MARK}{session}$E\{own}{END}{session};said=no$E\");
        env.push(("PROMPT".into(), marked.into()));
    }
}
