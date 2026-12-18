//! iTerm2: a profile is a Dynamic Profiles file, which iTerm2 reads from its own folder and
//! reloads while it runs. The person's profiles are in iTerm2's own database and are not touched.

use std::path::{Path, PathBuf};

use super::words;
use super::{PROFILE_NAME, ProfileError, ProfileHome, ProfileTerminal};

/// The file name of the profile.
const FILE_NAME: &str = "KalaReach.json";

/// The folder iTerm2 watches.
#[must_use]
pub(super) fn watched(home: &ProfileHome) -> PathBuf {
    home.application_support
        .join("iTerm2")
        .join("DynamicProfiles")
}

/// Where the profile is written.
#[must_use]
pub(super) fn profile_path(home: &ProfileHome) -> PathBuf {
    watched(home).join(FILE_NAME)
}

/// Whether iTerm2 is installed: its application is in one of the folders applications are in.
#[must_use]
pub(super) fn present(home: &ProfileHome) -> bool {
    home.has_application("iTerm.app")
}

/// A new identifier for the profile.
#[must_use]
pub(super) fn new_guid() -> String {
    kr_ipc::new_uuid().to_string().to_uppercase()
}

/// The identifier a profile file of ours already holds, so that a profile written again is the
/// same profile to iTerm2.
#[must_use]
pub(super) fn guid_in(text: &str) -> Option<String> {
    let document: serde_json::Value = serde_json::from_str(text).ok()?;
    document
        .get("Profiles")?
        .as_array()?
        .iter()
        .find(|profile| {
            profile.get("Name").and_then(serde_json::Value::as_str) == Some(PROFILE_NAME)
        })?
        .get("Guid")?
        .as_str()
        .map(str::to_owned)
}

/// The profile file's text. No parent is named, so the profile is the person's default profile
/// with a command of its own.
#[must_use]
pub(super) fn profile_text(command: &[String], guid: &str) -> String {
    let document = serde_json::json!({
        "Profiles": [{
            "Name": PROFILE_NAME,
            "Guid": guid,
            "Custom Command": "Yes",
            "Command": words::shell_words(command),
        }]
    });
    let mut text = serde_json::to_string_pretty(&document).unwrap_or_default();
    text.push('\n');
    text
}

/// Whether iTerm2's default profile is this one: its preference names the profile's identifier.
///
/// # Errors
///
/// Returns [`ProfileError::DefaultUnknown`] when the preference cannot be read: that is not an
/// answer that this profile is not the default.
pub(super) fn is_default(home: &ProfileHome, guid: &str) -> Result<bool, ProfileError> {
    super::preferences::read_string(&home.iterm_preferences, "Default Bookmark Guid")
        .map(|default| default.is_some_and(|default| default == guid))
        .map_err(|_| ProfileError::DefaultUnknown {
            terminal: ProfileTerminal::Iterm2,
            place: PathBuf::from(&home.iterm_preferences),
        })
}

/// The profile iTerm2 opens windows with, as far as the default needs to know it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EarlierProfile {
    /// The profile's name.
    pub name: String,
    /// Whether it runs a command of its own: `Custom Command` is anything but `No`, which takes in
    /// the `Yes` of a command and the `Custom Shell` of a shell of its own.
    pub starts_command: bool,
}

/// The profile of the list that has this identifier, or the first of the list where the default
/// names none: iTerm2 opens its first profile then.
fn profile_in(list: &[serde_json::Value], guid: Option<&str>) -> Option<EarlierProfile> {
    let profile = match guid {
        Some(guid) => list.iter().find(|profile| {
            profile.get("Guid").and_then(serde_json::Value::as_str) == Some(guid)
        })?,
        None => list.first()?,
    };
    let name = profile.get("Name").and_then(serde_json::Value::as_str)?;
    let custom = profile
        .get("Custom Command")
        .and_then(serde_json::Value::as_str);
    Some(EarlierProfile {
        name: name.to_owned(),
        starts_command: custom.is_some_and(|custom| custom != "No"),
    })
}

/// The profile with this identifier in iTerm2's own list of profiles. `None` where it is not in
/// that list: a Dynamic Profile of another file, or an identifier that names nothing.
///
/// # Errors
///
/// Returns [`ProfileError::DefaultUnknown`] when the list cannot be read.
pub(super) fn earlier_default(
    home: &ProfileHome,
    guid: Option<&str>,
) -> Result<Option<EarlierProfile>, ProfileError> {
    let list =
        super::preferences::read_json(&home.iterm_preferences, "New Bookmarks").map_err(|_| {
            ProfileError::DefaultUnknown {
                terminal: ProfileTerminal::Iterm2,
                place: PathBuf::from(&home.iterm_preferences),
            }
        })?;
    Ok(list
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .and_then(|list| profile_in(list, guid)))
}

/// The parent profile the profile file's text names: the look a make gave it. `None` where it names
/// none or the text is not a profile file of ours.
#[must_use]
pub(super) fn parent_in(text: &str) -> Option<String> {
    let document: serde_json::Value = serde_json::from_str(text).ok()?;
    document
        .get("Profiles")?
        .as_array()?
        .iter()
        .find(|profile| {
            profile.get("Name").and_then(serde_json::Value::as_str) == Some(PROFILE_NAME)
        })?
        .get("Dynamic Profile Parent Name")?
        .as_str()
        .map(str::to_owned)
}

/// The profile file's text with the profile naming `parent`, so that it looks as that profile
/// does. `None` where the text is not a profile file of ours.
#[must_use]
pub(super) fn with_parent(text: &str, parent: &str) -> Option<String> {
    let mut document: serde_json::Value = serde_json::from_str(text).ok()?;
    let ours = document
        .get_mut("Profiles")?
        .as_array_mut()?
        .iter_mut()
        .find(|profile| {
            profile.get("Name").and_then(serde_json::Value::as_str) == Some(PROFILE_NAME)
        })?;
    ours.as_object_mut()?.insert(
        "Dynamic Profile Parent Name".to_owned(),
        serde_json::Value::String(parent.to_owned()),
    );
    let mut text = serde_json::to_string_pretty(&document).ok()?;
    text.push('\n');
    Some(text)
}

/// The directory a removal stages a file in: the folder above the one iTerm2 watches.
#[must_use]
pub(super) fn staging(destination: &Path) -> Option<PathBuf> {
    destination.parent()?.parent().map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The earlier default is found by its identifier, or is the first profile where none is named;
    /// any `Custom Command` but `No` is a command of its own.
    #[test]
    fn the_earlier_default_is_found_and_its_command_read() {
        let list: Vec<serde_json::Value> = serde_json::from_str(
            r#"[
                {"Name": "First", "Guid": "A", "Custom Command": "No"},
                {"Name": "Second", "Guid": "B", "Custom Command": "Yes"},
                {"Name": "Third", "Guid": "C", "Custom Command": "Custom Shell"},
                {"Name": "Fourth", "Guid": "D"}
            ]"#,
        )
        .expect("JSON");
        let found = |guid: Option<&str>| profile_in(&list, guid);
        assert_eq!(
            found(Some("A")),
            Some(EarlierProfile {
                name: "First".to_owned(),
                starts_command: false
            })
        );
        assert!(found(Some("B")).expect("found").starts_command);
        assert!(found(Some("C")).expect("found").starts_command);
        assert!(!found(Some("D")).expect("found").starts_command);
        assert_eq!(found(None).expect("the first").name, "First");
        assert_eq!(found(Some("Z")), None);
    }

    /// The profile names the earlier default as its parent and keeps everything else.
    #[test]
    fn the_profile_names_the_earlier_default_as_its_parent() {
        let command = ["/opt/kr/current/bin/kr", "new", "--attach", "--or-shell"]
            .map(str::to_owned)
            .to_vec();
        let text = profile_text(&command, "11111111-2222-4333-8444-555555555555");
        let with = with_parent(&text, "My Profile").expect("a parent");
        let document: serde_json::Value = serde_json::from_str(&with).expect("JSON");
        assert_eq!(
            document["Profiles"][0]["Dynamic Profile Parent Name"],
            "My Profile"
        );
        assert_eq!(document["Profiles"][0]["Name"], "KalaReach");
        assert_eq!(
            document["Profiles"][0]["Guid"],
            "11111111-2222-4333-8444-555555555555"
        );
        assert_eq!(with_parent("not json", "x"), None);
        // The parent that was given is the parent that is read back, and a profile with none, or a
        // text that is not a profile file, names none.
        assert_eq!(parent_in(&with).as_deref(), Some("My Profile"));
        assert_eq!(parent_in(&text), None);
        assert_eq!(parent_in("not json"), None);
    }

    /// The profile file: a Dynamic Profiles document with one profile, a custom command quoted for
    /// iTerm2's parse of it, and the file's own JSON escaping for a path with a quote and a
    /// backslash in it.
    #[test]
    fn the_profile_file_is_a_dynamic_profile_with_the_command_quoted() {
        let command = |kr: &str| {
            [kr, "new", "--attach", "--or-shell"]
                .map(str::to_owned)
                .to_vec()
        };
        let text = profile_text(
            &command("/opt/a b/Library/Application Support/kr/current/bin/kr"),
            "11111111-2222-4333-8444-555555555555",
        );
        let document: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(document["Profiles"][0]["Name"], "KalaReach");
        assert_eq!(
            document["Profiles"][0]["Guid"],
            "11111111-2222-4333-8444-555555555555"
        );
        assert_eq!(document["Profiles"][0]["Custom Command"], "Yes");
        assert_eq!(
            document["Profiles"][0]["Command"],
            "'/opt/a b/Library/Application Support/kr/current/bin/kr' new --attach --or-shell"
        );
        let hard = profile_text(&command(r#"/a"b\c/kr"#), "G");
        let hard: serde_json::Value = serde_json::from_str(&hard).expect("JSON");
        assert_eq!(
            hard["Profiles"][0]["Command"], r#"'/a"b\c/kr' new --attach --or-shell"#,
            "both layers: the file's JSON escapes decode to the shell's single quotes"
        );
    }
}
