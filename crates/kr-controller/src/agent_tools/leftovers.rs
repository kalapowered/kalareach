//! A removal gives up each claim before undoing it. These observations of
//! the current layout can warn the owner but can never restore a claim.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use super::{
    AgentToolsParams, FileIdentity, InstallationRecord, Installer, Layout, display, files, hooks,
    json, names_path,
};

impl Installer {
    pub(super) fn unclaimed_changes(
        &self,
        params: &AgentToolsParams,
        layout: &Layout,
        record: &InstallationRecord,
    ) -> Vec<String> {
        let mut notes = Vec::new();
        let mut inspect = |path: &Path, question: &dyn Fn(&[u8]) -> Option<&'static str>| {
            if record
                .manifest
                .operations
                .iter()
                .chain(&record.pending)
                .any(|op| names_path(op.path(), path))
            {
                return;
            }
            let note = match read(&self.home, path) {
                Ok(bytes) => question(&bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(_) => Some(UNKNOWN),
            };
            if let Some(note) = note {
                notes.push(format!("{note} Check {} by hand.", display(path)));
            }
        };
        for (name, contents) in files() {
            inspect(&layout.skills.join(name), &|bytes| {
                Some(if bytes == contents.as_bytes() {
                    "A matching skill file remains."
                } else {
                    "A different file occupies the skill path."
                })
            });
        }
        if let Some(config) = &layout.configuration {
            inspect(&config.path, &|bytes| {
                let Ok(text) = std::str::from_utf8(bytes) else {
                    return Some(UNKNOWN);
                };
                if self.check_container(config, text).is_err() {
                    return Some(UNKNOWN);
                }
                match Self::entry_digest(&config.path, config.format.key(), Some(text)) {
                    Ok(None) => None,
                    Ok(Some(digest))
                        if digest == self.planned_entry_digest(config, params.agent) =>
                    {
                        Some("A matching tool server entry remains.")
                    }
                    Ok(Some(_)) => Some("A different tool server entry uses the same name."),
                    Err(_) => Some(UNKNOWN),
                }
            });
        }
        if let Some(document) = hooks::document_for(&self.home, params.agent, params.scope) {
            inspect(&document.path, &|bytes| match hook_present(bytes) {
                Some(true) => Some("A hook may still run `kr agent hook`."),
                Some(false) => None,
                None => Some(UNKNOWN),
            });
        }
        notes
    }
}

const UNKNOWN: &str = "Could not verify removal.";

fn hook_present(bytes: &[u8]) -> Option<bool> {
    let text = std::str::from_utf8(bytes).ok()?;
    let document = json::Document::read(text).ok()?;
    let Some(raw) = document.value_at(text, &["hooks"]).ok()? else {
        return Some(false);
    };
    let hooks: serde_json::Value = serde_json::from_str(raw).ok()?;
    for group in hooks.as_object()?.values() {
        for element in group.as_array()? {
            if hooks::element_runs_agent_hook(element) {
                return Some(true);
            }
            let item = element.as_object()?;
            if let Some(command) = item.get("command") {
                command.as_str()?;
            }
            if let Some(nested) = item.get("hooks") {
                for hook in nested.as_array()? {
                    if let Some(command) = hook.as_object()?.get("command") {
                        command.as_str()?;
                    }
                }
            }
        }
    }
    Some(false)
}

fn read(home: &Path, path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let relative = path
        .strip_prefix(home)
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let file = open(home, relative)?;
    let before = FileIdentity::of_file(&file)?;
    if before.size > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    (&file).take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != before.size
        || FileIdentity::of_file(&file)? != before
        || open(home, relative)
            .and_then(|named| FileIdentity::of_file(&named))
            .ok()
            != Some(before)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

// Open one component at a time. A replacement link cannot redirect the next read.
#[cfg(unix)]
fn open(home: &Path, relative: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::unix::fs::MetadataExt as _;

    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut parent = rustix::fs::open(home, flags | OFlags::DIRECTORY, Mode::empty())?;
    for part in relative.parent().ok_or(io::ErrorKind::InvalidInput)? {
        parent = openat(&parent, part, flags | OFlags::DIRECTORY, Mode::empty())?;
    }
    let name = relative.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let file = File::from(openat(parent, name, flags, Mode::empty())?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

// Keep each directory open without delete sharing until the leaf is open.
#[cfg(windows)]
fn open(home: &Path, relative: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_READ_WRITE: u32 = 3;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let mut held = Vec::new();
    let mut path = home.to_path_buf();
    for part in relative.parent().ok_or(io::ErrorKind::InvalidInput)? {
        path.push(part);
        let dir = File::options()
            .access_mode(READ_ATTRIBUTES)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(&path)?;
        let metadata = dir.metadata()?;
        if !metadata.is_dir() || super::directory_link(&metadata) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        held.push(dir);
    }
    kr_ipc::install::open_regular_file(&home.join(relative))
}
