// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! An OpenCode that we can't follow: which version it is, and what brings one that we can. npm
//! still installs version 1 under its old name, so many have it.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

/// What a person is to be told, where this is an OpenCode of another version than 2.
pub async fn other(opencode: &Path) -> Option<String> {
    let mut command = Command::new(opencode);
    command.arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    let said = timeout(Duration::from_secs(10), command.output()).await.ok()?.ok()?;
    let version = version(&String::from_utf8_lossy(&said.stdout))?.to_owned();
    if version.starts_with("2.") {
        return None;
    }
    // Where it is for real: what a package manager puts in PATH is often a link to it.
    let path = std::fs::canonicalize(opencode).unwrap_or_else(|_| opencode.to_owned());
    let path = path.to_string_lossy().replace('\\', "/");
    Some(words(&version, &path))
}

/// The number in what `--version` prints: "1.19.6", or "opencode v2.7.0".
fn version(said: &str) -> Option<&str> {
    let mut words = said.split_whitespace().map(|word| word.trim_start_matches('v'));
    words.find(|word| word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.'))
}

/// `path`: where the program is, which says how it was installed.
fn words(version: &str, path: &str) -> String {
    let start = format!(
        "KalaReach needs OpenCode 2. This is {version}, so its questions stay in the terminal."
    );
    // As opencode.ai says for each, and the old one first out of the way: both are `opencode`.
    // One a line: to cmd.exe a ";" is no end of a command, and npm would remove what follows it.
    let command = if path.contains("/.bun/") {
        "bun remove -g opencode-ai\nbun install -g --trust @opencode/cli"
    } else if path.contains("pnpm") {
        "pnpm remove -g opencode-ai\npnpm add -g --allow-build=@opencode/cli @opencode/cli"
    } else if path.contains("/Cellar/opencode/") {
        "brew uninstall opencode\nbrew install anomalyco/tap/opencode-v2"
    } else if path.contains("/lib/node_modules/opencode-ai/") || path.ends_with("/npm/opencode.cmd")
    {
        "npm uninstall -g opencode-ai\nnpm install -g @opencode/cli"
    } else if path.contains("/.opencode/bin/") {
        "curl -fsSL https://opencode.ai/v2/install | bash"
    } else {
        return format!("{start} opencode.ai/docs says how to get version 2.");
    };
    format!(
        "{start} To get version 2, run these on the computer, then start OpenCode again:\n{command}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_to_get_the_version_that_we_show() {
        assert_eq!(version("1.19.6\n"), Some("1.19.6"));
        assert_eq!(version("opencode v2.7.0\n"), Some("2.7.0"));
        assert_eq!(version("Usage: opencode"), None);
        for (path, starts) in [
            ("/usr/lib/node_modules/opencode-ai/bin/opencode.exe", "npm uninstall"),
            ("C:/Users/a/AppData/Roaming/npm/opencode.cmd", "npm uninstall"),
            ("/home/a/.bun/install/global/node_modules/opencode-ai/bin/opencode", "bun remove"),
            ("/home/a/.local/share/pnpm/opencode", "pnpm remove"),
            ("/opt/homebrew/Cellar/opencode/1.19.6/bin/opencode", "brew uninstall"),
            ("/home/a/.opencode/bin/opencode", "curl -fsSL https://opencode.ai/v2/install"),
        ] {
            let said = words("1.19.6", path);
            assert!(
                said.lines().nth(1).is_some_and(|command| command.starts_with(starts)),
                "{said}"
            );
        }
        assert!(!words("1.19.6", "/npm/opencode.cmd").contains(';'));
        assert!(words("1.0.0", "/usr/local/bin/opencode").ends_with("to get version 2."));
    }
}
