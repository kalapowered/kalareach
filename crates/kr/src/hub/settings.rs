// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The few settings of this machine.

use crate::{paths, system};
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// A name that a phone gave this machine.
    pub name: Option<String>,
    pub awake_on_battery: bool,
}

pub fn load() -> Settings {
    std::fs::read(paths::settings())
        .ok()
        .and_then(|json| serde_json::from_slice(&json).ok())
        .unwrap_or_default()
}

pub fn change(change: impl FnOnce(&mut Settings)) -> std::io::Result<()> {
    let mut settings = load();
    change(&mut settings);
    let file = paths::settings();
    let new = file.with_extension("new");
    std::fs::write(&new, serde_json::to_vec_pretty(&settings)?)?;
    system::make_private(&new)?;
    std::fs::rename(new, file)
}
