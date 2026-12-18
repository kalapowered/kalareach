//! Konsole: a profile is a plain file in its data directory, and Konsole reads the directory as
//! it changes.

use std::path::{Path, PathBuf};

use super::words;
use super::{ProfileError, ProfileHome, ProfileTerminal};

/// The file name of the profile.
const FILE_NAME: &str = "KalaReach.profile";

/// Konsole's directory of profiles in the data home.
#[must_use]
pub(super) fn watched(home: &ProfileHome) -> PathBuf {
    home.data_home.join("konsole")
}

/// Where the profile is written.
#[must_use]
pub(super) fn profile_path(home: &ProfileHome) -> PathBuf {
    watched(home).join(FILE_NAME)
}

/// Whether Konsole is installed: its program is on the search path.
#[must_use]
pub(super) fn present(home: &ProfileHome) -> bool {
    home.has_program("konsole")
}

/// The profile file's text.
///
/// # Errors
///
/// Returns a refusal when the command holds something Konsole would expand before it ran, which
/// the profile has no way to say is literal.
pub(super) fn profile_text(command: &[String]) -> Result<String, ProfileError> {
    if let Some(word) = command
        .iter()
        .find(|word| words::konsole_would_expand(word))
    {
        return Err(ProfileError::KonsoleExpands {
            word: PathBuf::from(word),
        });
    }
    Ok(format!(
        "[General]\nCommand={}\nName={}\nParent=FALLBACK/\n",
        kconfig_value(&words::shell_words(command)),
        super::PROFILE_NAME,
    ))
}

/// A value as a KDE configuration file keeps it: a backslash, a line break and a tab are escaped,
/// and so is a space at either end.
fn kconfig_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    let characters: Vec<char> = value.chars().collect();
    for (index, character) in characters.iter().enumerate() {
        match character {
            '\\' => escaped.push_str(r"\\"),
            '\n' => escaped.push_str(r"\n"),
            '\r' => escaped.push_str(r"\r"),
            '\t' => escaped.push_str(r"\t"),
            ' ' if index == 0 || index + 1 == characters.len() => escaped.push_str(r"\s"),
            other => escaped.push(*other),
        }
    }
    escaped
}

/// Whether Konsole's default profile is `KalaReach`.
///
/// # Errors
///
/// Returns [`ProfileError::DefaultUnknown`] when `konsolerc` is there and does not read: that is
/// not an answer that this profile is not the default.
pub(super) fn is_default(home: &ProfileHome) -> Result<bool, ProfileError> {
    let settings = home.config_home.join("konsolerc");
    match std::fs::read_to_string(&settings) {
        Ok(text) => Ok(default_in(&text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ProfileError::DefaultUnknown {
            terminal: ProfileTerminal::Konsole,
            place: settings,
        }),
    }
}

/// The section of `konsolerc` that holds the default profile, and its key.
pub(super) const DEFAULT_SECTION: &str = "Desktop Entry";
pub(super) const DEFAULT_KEY: &str = "DefaultProfile";

/// The file name of this profile, which is what the default key holds when it names it.
pub(super) const OWN_FILE: &str = FILE_NAME;

/// Where Konsole keeps the key that names its default profile.
#[must_use]
pub(super) fn settings_path(home: &ProfileHome) -> PathBuf {
    home.config_home.join("konsolerc")
}

/// The default profile a `konsolerc` text names: the first `DefaultProfile` of its section.
#[must_use]
pub(super) fn default_value(text: &str) -> Option<String> {
    let mut section = "";
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = name;
        } else if section == DEFAULT_SECTION
            && let Some(value) = line.strip_prefix("DefaultProfile=")
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

/// The default profile a `konsolerc` text names, compared with this profile's file name.
fn default_in(text: &str) -> bool {
    default_value(text).is_some_and(|value| value == FILE_NAME)
}

/// The lines of `text` and the span of the default's section: the header's index and the index
/// after the section's last line.
fn lines_and_section(text: &str) -> (Vec<String>, Option<(usize, usize)>) {
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let is_header = |line: &str| line.trim().starts_with('[') && line.trim().ends_with(']');
    let start = lines
        .iter()
        .position(|line| line.trim() == format!("[{DEFAULT_SECTION}]"));
    let span = start.map(|start| {
        let end = lines[start + 1..]
            .iter()
            .position(|line| is_header(line))
            .map_or(lines.len(), |offset| start + 1 + offset);
        (start, end)
    });
    (lines, span)
}

/// The text with the section's `DefaultProfile` set to `value`, every other line as it was. A
/// text with no such section gets one at its end.
#[must_use]
pub(super) fn with_default_profile(text: &str, value: &str) -> String {
    let (mut lines, span) = lines_and_section(text);
    let entry = format!("{DEFAULT_KEY}={value}");
    match span {
        Some((start, end)) => {
            let existing =
                (start + 1..end).find(|index| lines[*index].trim().starts_with("DefaultProfile="));
            if let Some(index) = existing {
                lines[index] = entry;
            } else {
                let mut at = end;
                while at > start + 1 && lines[at - 1].trim().is_empty() {
                    at -= 1;
                }
                lines.insert(at, entry);
            }
        }
        None => {
            if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{DEFAULT_SECTION}]"));
            lines.push(entry);
        }
    }
    lines.join("\n") + "\n"
}

/// The text without the section's `DefaultProfile`, every other line as it was.
#[must_use]
pub(super) fn without_default(text: &str) -> String {
    let (lines, span) = lines_and_section(text);
    let kept: Vec<&String> = lines
        .iter()
        .enumerate()
        .filter(|(index, line)| {
            !span.is_some_and(|(start, end)| *index > start && *index < end)
                || !line.trim().starts_with("DefaultProfile=")
        })
        .map(|(_, line)| line)
        .collect();
    kept.iter()
        .map(|line| line.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// Whether a profile file starts a command of its own: a `Command` in its `General` section.
#[must_use]
pub(super) fn starts_command(profile: &str) -> bool {
    let mut section = "";
    for line in profile.lines() {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = name;
        } else if section == "General"
            && let Some(value) = line.strip_prefix("Command=")
        {
            return !value.trim().is_empty();
        }
    }
    false
}

/// This profile's file text with the earlier default profile's file as its parent, so that it looks
/// as that profile does. `None` where the text names the fallback no longer.
#[must_use]
pub(super) fn with_parent(text: &str, parent: &str) -> Option<String> {
    text.contains("Parent=FALLBACK/\n")
        .then(|| text.replace("Parent=FALLBACK/\n", &format!("Parent={parent}\n")))
}

/// The parent profile this profile's file text names, where it is not the fallback: the look a
/// make gave it.
#[must_use]
pub(super) fn parent_in(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("Parent="))
        .filter(|parent| *parent != "FALLBACK/")
        .map(str::to_owned)
}

/// The directory a removal stages a file in: the parent of the directory Konsole watches.
#[must_use]
pub(super) fn staging(destination: &Path) -> Option<PathBuf> {
    destination.parent()?.parent().map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The profile file, with the command quoted for Konsole's parse of it and a path with a
    /// space, a quote and a backslash escaped for the file's own syntax.
    #[test]
    fn the_profile_file_holds_the_command_quoted_for_both_layers() {
        let command = |kr: &str| {
            [kr, "new", "--attach", "--or-shell"]
                .map(str::to_owned)
                .to_vec()
        };
        assert_eq!(
            profile_text(&command("/opt/kr/current/bin/kr")).expect("a profile"),
            "[General]\nCommand=/opt/kr/current/bin/kr new --attach --or-shell\n\
             Name=KalaReach\nParent=FALLBACK/\n"
        );
        assert_eq!(
            profile_text(&command(r"/home/a b/o'c\d/kr")).expect("a profile"),
            "[General]\nCommand='/home/a b/o'\\\\''c\\\\d/kr' new --attach --or-shell\n\
             Name=KalaReach\nParent=FALLBACK/\n"
        );
    }

    /// A command Konsole would expand is not written.
    #[test]
    fn a_command_konsole_would_expand_is_refused() {
        for kr in ["/opt/$HOME/kr", "~/kr"] {
            let command = [kr, "new"].map(str::to_owned).to_vec();
            assert!(profile_text(&command).is_err(), "{kr}");
        }
    }

    /// The default profile is read from the `konsolerc` section Konsole keeps it in.
    #[test]
    fn the_default_profile_is_read_from_konsolerc() {
        assert!(default_in(
            "[Desktop Entry]\nDefaultProfile=KalaReach.profile\n"
        ));
        assert!(!default_in(
            "[Desktop Entry]\nDefaultProfile=Shell.profile\n"
        ));
        assert!(!default_in("[Other]\nDefaultProfile=KalaReach.profile\n"));
        assert!(!default_in(""));
    }

    /// The default is set in place, added to its section, or given a section; every other line
    /// stays as it was.
    #[test]
    fn the_default_is_set_in_its_section_and_nothing_else_moves() {
        let text = "[Desktop Entry]\nDefaultProfile=Mine.profile\n\n[Other]\nKey=Value\n";
        assert_eq!(
            with_default_profile(text, "KalaReach.profile"),
            "[Desktop Entry]\nDefaultProfile=KalaReach.profile\n\n[Other]\nKey=Value\n"
        );
        assert_eq!(
            with_default_profile(
                "[Desktop Entry]\nA=1\n\n[Other]\nB=2\n",
                "KalaReach.profile"
            ),
            "[Desktop Entry]\nA=1\nDefaultProfile=KalaReach.profile\n\n[Other]\nB=2\n"
        );
        assert_eq!(
            with_default_profile("[General]\nX=1\n", "KalaReach.profile"),
            "[General]\nX=1\n\n[Desktop Entry]\nDefaultProfile=KalaReach.profile\n"
        );
        assert_eq!(
            with_default_profile("", "KalaReach.profile"),
            "[Desktop Entry]\nDefaultProfile=KalaReach.profile\n"
        );
        // A key of the same name in another section is not the default.
        assert_eq!(
            with_default_profile("[Other]\nDefaultProfile=Z\n", "K"),
            "[Other]\nDefaultProfile=Z\n\n[Desktop Entry]\nDefaultProfile=K\n"
        );
    }

    /// The default is taken out of its section alone.
    #[test]
    fn the_default_is_taken_out_of_its_section_alone() {
        let text = "[Desktop Entry]\nDefaultProfile=Mine.profile\nA=1\n[Other]\nDefaultProfile=Z\n";
        assert_eq!(
            without_default(text),
            "[Desktop Entry]\nA=1\n[Other]\nDefaultProfile=Z\n"
        );
        assert_eq!(default_value(&without_default(text)), None);
        assert_eq!(
            default_value("[Desktop Entry]\nDefaultProfile=Mine.profile\n"),
            Some("Mine.profile".to_owned())
        );
    }

    /// A profile file starts a command only where its `General` section has a `Command`.
    #[test]
    fn a_profile_starts_a_command_only_with_a_command_in_general() {
        assert!(starts_command("[General]\nCommand=/opt/tools/run\n"));
        assert!(!starts_command("[General]\nName=Mine\n"));
        assert!(!starts_command("[General]\nCommand=\n"));
        assert!(!starts_command("[Other]\nCommand=/opt/tools/run\n"));
    }

    /// The profile takes the earlier default's file as its parent, once.
    #[test]
    fn the_profile_names_the_earlier_default_as_its_parent() {
        let command = ["/opt/kr/current/bin/kr", "new", "--attach", "--or-shell"]
            .map(str::to_owned)
            .to_vec();
        let text = profile_text(&command).expect("a profile");
        let with = with_parent(&text, "Mine.profile").expect("a parent");
        assert!(with.contains("Parent=Mine.profile\n"));
        assert!(!with.contains("FALLBACK"));
        assert_eq!(with_parent(&with, "Third.profile"), None);
    }
}
