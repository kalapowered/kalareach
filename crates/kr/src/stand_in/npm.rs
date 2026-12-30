// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What npm's script for a program runs. On Windows npm puts a program in place as a `.cmd`. `cmd`
//! takes no argument with a line break in it, and asks "Terminate batch job (Y/N)?" after Ctrl+C,
//! so we run what the script would.

use std::path::{Path, PathBuf};

/// The file behind the script, as the `package.json` of the package that it belongs to names it.
/// `packages`: those that the program comes in.
pub fn behind(script: &Path, packages: &[String]) -> Option<PathBuf> {
    let command = script.file_stem()?.to_str()?;
    let modules = script.parent()?.join("node_modules");
    packages.iter().find_map(|package| {
        let folder = modules.join(package);
        let about = std::fs::read(folder.join("package.json")).ok()?;
        let about: serde_json::Value = serde_json::from_slice(&about).ok()?;
        // A package with one program may name only its file.
        let bin = about["bin"][command].as_str().or(about["bin"].as_str())?;
        // It is written "./bin/x", which the program would show as its own path.
        let file: PathBuf = folder.join(bin).components().collect();
        file.is_file().then_some(file)
    })
}

#[cfg(test)]
mod tests {
    use super::behind;

    #[test]
    fn finds_what_a_script_runs() {
        let folder = std::env::temp_dir().join(format!("kr-npm-{}", std::process::id()));
        let package = |name: &str, about: &str| {
            let package = folder.join("node_modules").join(name);
            std::fs::create_dir_all(package.join("bin")).unwrap();
            std::fs::write(package.join("package.json"), about).unwrap();
            std::fs::write(package.join("bin").join("run.js"), "").unwrap();
            package.join("bin").join("run.js")
        };
        let two = package("@one/two", r#"{"bin":{"two":"./bin/run.js","gone":"bin/gone.js"}}"#);
        let three = package("three", r#"{"bin":"bin/run.js"}"#);
        let found = |script: &str| {
            behind(&folder.join(script), &["@not/there".to_owned(), "@one/two".to_owned()])
        };
        assert_eq!(found("two.cmd"), Some(two));
        assert_eq!(found("gone.cmd"), None);
        assert_eq!(found("other.cmd"), None);
        assert_eq!(behind(&folder.join("three.cmd"), &["three".to_owned()]), Some(three));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
