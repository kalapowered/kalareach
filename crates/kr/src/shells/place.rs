// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Where a shell's program is on Windows, which has no list of the shells that are there and no record
//! of the person's own. The places stand in the files of the plugins.

use crate::plugins;
use crate::system;
use kr_plugin_api::manifest::Kind;
use std::path::PathBuf;

/// The person's own: the first that is there, in the order that the plugins say.
pub fn own() -> PathBuf {
    let all = plugins::all();
    let kinds =
        all.iter().filter_map(|plugin| plugin.shell.as_ref()).flat_map(|shell| &shell.kinds);
    let mut own: Vec<_> = kinds.filter_map(|kind| Some((kind.own?, kind))).collect();
    own.sort_by_key(|(number, _)| *number);
    own.into_iter().find_map(|(_, kind)| find(kind)).unwrap_or_else(system::tools::command_line)
}

pub fn find(kind: &Kind) -> Option<PathBuf> {
    let usual = kind.at.iter().filter_map(|place| filled(place)).find(|file| file.is_file());
    usual.or_else(|| {
        let path = std::env::var_os("PATH")?;
        let mut folders = std::env::split_paths(&path);
        let Some(beside) = &kind.beside else {
            let name = format!("{}.exe", kind.name);
            return folders.map(|folder| folder.join(&name)).find(|file| file.is_file());
        };
        // Not under its own name: the `bash.exe` of Windows starts Linux.
        let program = format!("{}.exe", beside.program);
        let place = beside.path.replace('/', r"\");
        folders.find_map(|folder| {
            // Without the `..` in it.
            let file = std::path::absolute(folder.join(&place)).ok()?;
            (folder.join(&program).is_file() && file.is_file()).then_some(file)
        })
    })
}

/// `{ProgramFiles}/PowerShell/7/pwsh.exe`, with what the variable says.
fn filled(place: &str) -> Option<PathBuf> {
    let (variable, rest) = place.strip_prefix('{')?.split_once("}/")?;
    Some(PathBuf::from(std::env::var_os(variable)?).join(rest.replace('/', r"\")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shells::Shell;

    #[test]
    fn what_every_windows_has_is_found() {
        let shell = Shell::called("powershell.exe").unwrap();
        assert!(shell.program().unwrap().ends_with(r"v1.0\powershell.exe"));
        assert!(own().is_file());
    }

    #[test]
    fn a_program_beside_another_one_is_found_without_dots() {
        let root = std::env::temp_dir().join(format!("kr-place-{}", std::process::id()));
        for folder in ["cmd", "bin"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join(r"cmd\kr-git.exe"), "").unwrap();
        std::fs::write(root.join(r"bin\kr-bash.exe"), "").unwrap();
        let kind = Kind {
            name: "kr-bash".to_owned(),
            at: vec!["{KR_NO_SUCH_VARIABLE}/kr-bash.exe".to_owned()],
            beside: Some(kr_plugin_api::manifest::Beside {
                program: "kr-git".to_owned(),
                path: "../bin/kr-bash.exe".to_owned(),
            }),
            ..Kind::default()
        };
        let path = std::env::var_os("PATH").unwrap_or_default();
        let folders = std::iter::once(root.join("cmd")).chain(std::env::split_paths(&path));
        // SAFETY: the other tests only read it, and find what they did before.
        unsafe { std::env::set_var("PATH", std::env::join_paths(folders).unwrap()) };
        let found = find(&kind);
        unsafe { std::env::set_var("PATH", path) };
        assert_eq!(found, Some(root.join(r"bin\kr-bash.exe")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
