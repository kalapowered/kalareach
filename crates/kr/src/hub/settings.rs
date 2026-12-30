// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The few settings of this machine.

use crate::{paths, system};
use serde::{Deserialize, Serialize};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// A name that a phone gave this machine.
    pub name: Option<String>,
    pub awake_on_battery: bool,
}

pub fn load() -> Settings {
    read(&paths::settings()).unwrap_or_else(|error| {
        tracing::warn!("couldn't read the settings: {error}");
        Settings::default()
    })
}

/// Those that make no sense are put aside before the next change takes their place, so that somebody
/// can still look.
fn read(file: &Path) -> io::Result<Settings> {
    let json = match std::fs::read(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Settings::default()),
        json => json?,
    };
    Ok(serde_json::from_slice(&json).unwrap_or_else(|error| {
        tracing::warn!("the settings are damaged, so they are the usual ones again: {error}");
        let _ = std::fs::rename(file, file.with_extension("bad"));
        Settings::default()
    }))
}

pub fn change(change: impl FnOnce(&mut Settings)) -> io::Result<()> {
    // Two phones may change two things at once, and each writes the whole file.
    static CHANGING: Mutex<()> = Mutex::new(());
    let _one = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    changed(&paths::settings(), change)
}

fn changed(file: &Path, change: impl FnOnce(&mut Settings)) -> io::Result<()> {
    // What can't be read now is not written over.
    let mut settings = read(file)?;
    change(&mut settings);
    system::write_whole(file, &serde_json::to_vec_pretty(&settings)?)
}

#[cfg(test)]
mod tests {
    use super::{changed, read};

    #[test]
    fn damaged_settings_are_put_aside_and_what_cannot_be_read_stays() {
        let folder = std::env::temp_dir().join(format!("kr-settings-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let file = folder.join("settings.json");
        changed(&file, |settings| settings.name = Some("Desk".to_owned())).expect("written");
        assert_eq!(read(&file).expect("read").name.as_deref(), Some("Desk"));

        // A power cut can leave as much as this.
        std::fs::write(&file, "{ \"name\": \"De").expect("damaged");
        changed(&file, |settings| settings.awake_on_battery = true).expect("written");
        assert!(read(&file).expect("read").awake_on_battery);
        let aside = std::fs::read_to_string(folder.join("settings.bad")).expect("put aside");
        assert_eq!(aside, "{ \"name\": \"De");

        // A folder can't be read as a file, like one that belongs to somebody else.
        let folder_there = folder.join("other.json");
        std::fs::create_dir(&folder_there).expect("a folder");
        assert!(changed(&folder_there, |_| {}).is_err());
        assert!(folder_there.is_dir());
        std::fs::remove_dir_all(&folder).expect("removed");
    }
}
