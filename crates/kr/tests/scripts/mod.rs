// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The scripts of the shells, for a test that sets up a shell by itself. Apart from `machine`, which
//! `release/test/compat.sh` also builds in the tree of an older release.

/// A script that a shell's plugin brings: "marks.zsh".
pub fn script(shell: &str, name: &str) -> &'static str {
    let mut files = kr_plugins::files(shell).iter();
    files.find(|(file, _)| file.rsplit('/').next() == Some(name)).expect("the plugin has it").1
}
