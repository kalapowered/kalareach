//! The anchored walk: how the broker reaches an object under a directory it holds.
//!
//! Nothing here acts on a path string. A walk starts from a directory that is already open and has
//! been checked, lists its children with their identifiers, and opens each child by the name it was listed under,
//! relative to the held directory, without following a reparse point (an object opened by its
//! identifier is not held against a rename, so the name is how the handle is bound). Before it
//! hands a child to its
//! caller it reads the child back from the open handle: the identifier is the one listed, the
//! child's final path is the directory's own path plus exactly one component, and its link count
//! and attributes are known. A child that fails any of these is a lost containment proof: the
//! caller changes nothing on it and reports it. Every directory from the start to the current one
//! stays open, without delete sharing, until the walk of its subtree ends, so no ancestor can be
//! renamed or removed while a descendant is acted on. A caller of [`walk_handing_over`] takes each
//! directory when its subtree ends and may keep it open.
//!
//! The volume's kind is checked once, on the first directory: NTFS on a local fixed volume only.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::ptr::null;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_COMPLETE_IF_OPLOCKED, FILE_CREATE, FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FileFsDeviceInformation, NtCreateFile,
    NtQueryVolumeInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND, GetLastError, HANDLE,
    RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ExtendedFileIdType, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_128,
    FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO,
    FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileAttributeTagInfo,
    FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, FileIdInfo, FileStandardInfo,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
    OPEN_EXISTING, OpenFileById, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, VOLUME_NAME_NT,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};

use super::ffi::{Handle, Result, error, last, wide_path};
use crate::filekey::FileKey;
use crate::reparse::{MOUNT_POINT_TAG, is_volume_mount};

const READ_CONTROL: u32 = 0x0002_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_DEVICE_DISK: u32 = 7;
const FILE_REMOTE_DEVICE: u32 = 0x10;
const FILE_REMOVABLE_MEDIA: u32 = 0x01;
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
/// The most bytes of reparse data the platform has for one object.
const MAX_REPARSE_BYTES: usize = 16 * 1024;

/// The access every object of a walk is opened with at the least: its attributes and identity.
pub const INSPECT: u32 = FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;
/// The access a directory needs to be listed.
pub const LIST: u32 = INSPECT | FILE_LIST_DIRECTORY;

/// How far a walk goes before it refuses a tree as too large.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// The most objects a walk visits.
    pub objects: usize,
    /// The deepest directory level below the start.
    pub depth: usize,
}

/// The bounds of the private root's removal and of every other walk until a part sets its own.
pub const ROOT_BOUNDS: Bounds = Bounds {
    objects: 100_000,
    depth: 64,
};

/// Why a volume is not accepted, in words for the person.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VolumeRefusal {
    /// The file system is not NTFS.
    // text: walk-1
    #[error("the volume uses {0}, and only NTFS volumes are supported")]
    NotNtfs(String),
    /// The volume is reached over the network.
    // text: walk-2
    #[error("{}", crate::remedy::REMOTE_VOLUME)]
    Remote,
    /// The volume is on removable media.
    // text: walk-3
    #[error("the volume is on removable media, and only fixed volumes are supported")]
    Removable,
    /// The device is not an ordinary disk.
    // text: walk-4
    #[error("the volume is not on an ordinary disk (device type {0})")]
    NotADisk(u32),
}

/// Checks that the object behind the handle is on an NTFS volume that is local and fixed, and
/// gives the volume's serial number.
///
/// # Errors
///
/// Returns an error when the platform cannot say what the volume is; an unreadable answer refuses.
pub fn check_volume(handle: &Handle) -> Result<std::result::Result<u64, VolumeRefusal>> {
    let mut serial = 0_u32;
    let mut name = [0_u16; 64];
    // SAFETY: the handle is open; every out-parameter is local and the name buffer length is given.
    let read = unsafe {
        GetVolumeInformationByHandleW(
            handle.raw(),
            std::ptr::null_mut(),
            0,
            &raw mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if read == 0 {
        // text: walk_check_volume-1
        return Err(last("reading the volume's file system"));
    }
    let length = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    let file_system = String::from_utf16_lossy(&name[..length]);
    if file_system != "NTFS" {
        return Ok(Err(VolumeRefusal::NotNtfs(file_system)));
    }
    #[repr(C)]
    struct DeviceInformation {
        device_type: u32,
        characteristics: u32,
    }
    let mut device = DeviceInformation {
        device_type: 0,
        characteristics: 0,
    };
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: the handle is open and the buffer is the size of the structure the class returns.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            handle.raw(),
            &raw mut status_block,
            (&raw mut device).cast::<c_void>(),
            size_of::<DeviceInformation>() as u32,
            FileFsDeviceInformation,
        )
    };
    if status < 0 {
        // SAFETY: converts a status code to a Windows error number; it reads nothing else.
        let code = unsafe { RtlNtStatusToDosError(status) };
        // text: walk_check_volume-2
        return Err(error(code, "reading the volume's device"));
    }
    if device.characteristics & FILE_REMOTE_DEVICE != 0 {
        return Ok(Err(VolumeRefusal::Remote));
    }
    if device.characteristics & FILE_REMOVABLE_MEDIA != 0 {
        return Ok(Err(VolumeRefusal::Removable));
    }
    if device.device_type != FILE_DEVICE_DISK {
        return Ok(Err(VolumeRefusal::NotADisk(device.device_type)));
    }
    Ok(Ok(volume_serial_of(handle)?))
}

/// The volume serial number the identifier calls carry, which is 64 bits wide.
fn volume_serial_of(handle: &Handle) -> Result<u64> {
    let info: FILE_ID_INFO = query(handle, FileIdInfo, "reading the volume's serial number")?;
    Ok(info.VolumeSerialNumber)
}

/// What an open that was refused says: the platform's error number, or, for the number 0, that the
/// name is too long for the platform and no call was made.
fn refused_words(code: u32) -> String {
    if code == 0 {
        "the name is too long for the platform".to_owned()
    } else {
        format!("Windows error {code}")
    }
}

/// Why a child could not be shown to be where the listing said it was.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Lost {
    /// The listing named an object that is no longer there.
    #[error("the object is gone")]
    Gone,
    /// The identifier now names another object, or one on another volume.
    // text: walk-5
    #[error("the identifier names another object")]
    IdentityChanged,
    /// The object is no longer directly beneath its directory.
    // text: walk-6
    #[error("the object is no longer directly beneath its directory")]
    MovedOut,
    /// The platform refused the open, with this error number; the number 0 is the check of the
    /// name's length, which no call answered.
    // text: walk-7
    #[error("the object could not be opened ({})", refused_words(*.0))]
    Refused(u32),
}

/// Why a name that a client spelled could not be opened as a folder beneath a held one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotFolder {
    /// There is no such name, or it names an object that is not a folder.
    Gone,
    /// The name is a reparse point of this tag; `volume_mount` is true when it leads to a volume
    /// that is mounted in the folder, and false for a junction or a link of any other kind.
    Link {
        /// The reparse tag the platform reported.
        tag: u32,
        /// Whether the folder carries a volume mounted in it.
        volume_mount: bool,
    },
    /// The folder's final path is not its parent's path and one name.
    MovedOut,
    /// The platform refused the open, with this error number.
    Refused(u32),
}

/// What kind of object a child is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A file.
    File,
    /// A directory that is not a reparse point.
    Directory,
    /// A reparse point of any kind, a directory junction and a symbolic link among them. It is
    /// never entered or followed.
    ReparsePoint,
}

/// One child as a directory's listing names it.
#[derive(Clone, Debug)]
pub struct Child {
    /// The name as stored, in UTF-16 units.
    pub name: Vec<u16>,
    /// The identifier the listing gave.
    pub key: FileKey,
    /// The attributes the listing gave.
    pub attributes: u32,
}

impl Child {
    /// The name for a message.
    #[must_use]
    pub fn display(&self) -> String {
        String::from_utf16_lossy(&self.name)
    }
}

/// A child that was opened by its identifier and read back.
#[derive(Debug)]
pub struct Opened {
    /// The open handle. It is not open for delete sharing.
    pub handle: Handle,
    /// The object's identity.
    pub key: FileKey,
    /// What kind of object it is.
    pub kind: Kind,
    /// The attributes read from the handle.
    pub attributes: u32,
    /// The number of names the object has.
    pub links: u32,
}

/// A directory that is open, checked and held.
#[derive(Debug)]
pub struct DirHandle {
    handle: Handle,
    key: FileKey,
    path: Vec<u16>,
}

/// A step of a walk that failed.
#[derive(Debug, thiserror::Error)]
pub enum WalkError {
    /// The platform refused a call.
    #[error("{0}")]
    Os(#[from] super::ffi::Error),
    /// The tree has more objects than a walk may visit.
    #[error("the tree has more than {0} objects")]
    TooLarge(usize),
    /// The tree is nested deeper than a walk may go.
    #[error("the tree is nested more than {0} levels deep")]
    TooDeep(usize),
}

/// A child the walk could not show to be where it was listed.
#[derive(Debug)]
pub struct Problem {
    /// The child's name.
    pub name: String,
    /// Why.
    pub lost: Lost,
}

/// What a walk saw.
#[derive(Debug, Default)]
pub struct Report {
    /// How many children were passed to the visitor or descended into.
    pub visited: usize,
    /// The children whose place could not be shown. Nothing was done to them.
    pub problems: Vec<Problem>,
}

/// What the visitor wants done with a directory it was shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Go into the directory.
    Descend,
    /// Do not go into the directory.
    Skip,
}

pub(super) fn query<T: Default>(
    handle: &Handle,
    class: FILE_INFO_BY_HANDLE_CLASS,
    what: &str,
) -> Result<T> {
    let mut value = T::default();
    // SAFETY: the handle is open and the buffer is the structure the class fills, of the size given.
    let read = unsafe {
        GetFileInformationByHandleEx(
            handle.raw(),
            class,
            (&raw mut value).cast::<c_void>(),
            size_of::<T>() as u32,
        )
    };
    if read == 0 {
        return Err(last(what));
    }
    Ok(value)
}

/// The identity of the object behind an open handle.
pub(super) fn key_of(handle: &Handle) -> Result<FileKey> {
    let info: FILE_ID_INFO = query(handle, FileIdInfo, "reading an object's identity")?;
    Ok(FileKey {
        volume_serial: info.VolumeSerialNumber,
        file_id: info.FileId.Identifier,
    })
}

/// The object's final path in the system's own form, as UTF-16 units.
pub(super) fn final_path(handle: &Handle) -> Result<Vec<u16>> {
    let mut buffer = vec![0_u16; 512];
    loop {
        // SAFETY: the handle is open and the buffer length is passed.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                handle.raw(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_NT,
            )
        };
        if length == 0 {
            // text: walk_final_path-1
            return Err(last("reading an object's final path"));
        }
        if (length as usize) < buffer.len() {
            buffer.truncate(length as usize);
            return Ok(buffer);
        }
        buffer.resize(length as usize + 1, 0);
    }
}

/// The reparse data of an open object that was opened as itself, at most the platform's largest.
fn reparse_data(handle: &Handle) -> Result<Vec<u8>> {
    let mut buffer = vec![0_u8; MAX_REPARSE_BYTES];
    let mut returned = 0_u32;
    // SAFETY: the handle is open, the output buffer and its length are passed, and the call keeps
    // neither the buffer nor the count.
    let read = unsafe {
        DeviceIoControl(
            handle.raw(),
            FSCTL_GET_REPARSE_POINT,
            null(),
            0,
            buffer.as_mut_ptr().cast::<c_void>(),
            buffer.len() as u32,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if read == 0 {
        // text: walk_reparse_data-1
        return Err(last("reading where a link leads"));
    }
    buffer.truncate((returned as usize).min(MAX_REPARSE_BYTES));
    Ok(buffer)
}

/// Opens an object on the volume of `hint` by its identifier, without following a reparse point.
fn open_by_key(hint: &Handle, key: &FileKey, access: u32, share: u32) -> Result<Handle> {
    let descriptor = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: ExtendedFileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 {
            ExtendedFileId: FILE_ID_128 {
                Identifier: key.file_id,
            },
        },
    };
    // SAFETY: the hint is open on the volume, the descriptor is complete and the call keeps neither.
    let raw = unsafe {
        OpenFileById(
            hint.raw(),
            &raw const descriptor,
            access,
            share,
            null(),
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    // text: walk_open_by_key-1
    Handle::new(raw as HANDLE, "opening an object by its identifier")
}

impl DirHandle {
    /// Opens the anchor of a walk by its path: the one place a path is used. The anchor is a
    /// directory that only administrators can change. It must be a directory, not a reparse point,
    /// and on a volume that [`check_volume`] accepts.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a step. The inner error says why the anchor is
    /// not accepted when it is a volume or an object of the wrong kind.
    pub fn open_anchor(path: &Path) -> Result<std::result::Result<DirHandle, AnchorRefusal>> {
        DirHandle::open_anchor_with(path, LIST)
    }

    /// As [`DirHandle::open_anchor`], with the access the caller needs. The access must include a
    /// data right, such as [`LIST`], so that the held directory is not renamed or removed while it
    /// is used.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a step.
    pub fn open_anchor_with(
        path: &Path,
        access: u32,
    ) -> Result<std::result::Result<DirHandle, AnchorRefusal>> {
        let wide = wide_path(path);
        // SAFETY: the path is NUL-terminated; the call keeps nothing of it.
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                // The quality of service asks for identification only: if the path leads to a
                // server, the server learns who asks and can act as nobody.
                FILE_FLAG_BACKUP_SEMANTICS
                    | FILE_FLAG_OPEN_REPARSE_POINT
                    | SECURITY_SQOS_PRESENT
                    | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        // text: walk_open_anchor_with-1
        let handle = Handle::new(raw, "opening the directory a walk starts from")?;
        DirHandle::checked(handle)
    }

    /// Opens a directory by the identifier a journal row recorded, from any open object on the
    /// same volume.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a step.
    pub fn open_by_key(
        hint: &Handle,
        key: &FileKey,
    ) -> Result<std::result::Result<DirHandle, AnchorRefusal>> {
        let handle = open_by_key(hint, key, LIST, FILE_SHARE_READ | FILE_SHARE_WRITE)?;
        DirHandle::checked(handle)
    }

    fn checked(handle: Handle) -> Result<std::result::Result<DirHandle, AnchorRefusal>> {
        // The volume first: a remote file system does not answer the attribute query that follows.
        if let Err(refusal) = check_volume(&handle)? {
            return Ok(Err(AnchorRefusal::Volume(refusal)));
        }
        let tag: FILE_ATTRIBUTE_TAG_INFO = query(
            &handle,
            FileAttributeTagInfo,
            "reading the directory's attributes",
        )?;
        if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(Err(AnchorRefusal::ReparsePoint));
        }
        if tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Ok(Err(AnchorRefusal::NotADirectory));
        }
        let key = key_of(&handle)?;
        let path = final_path(&handle)?;
        Ok(Ok(DirHandle { handle, key, path }))
    }

    /// The directory's identity.
    #[must_use]
    pub fn key(&self) -> FileKey {
        self.key
    }

    /// The directory's final path when it was opened, for a message and for the containment check.
    #[must_use]
    pub fn path(&self) -> &[u16] {
        &self.path
    }

    /// The open handle, for a call that takes the directory as its root.
    #[must_use]
    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    /// The open handle, moved out of the directory, for a caller that keeps the handle open. The
    /// directory's key and path are dropped with it, so a caller reads them first.
    #[must_use]
    pub fn into_handle(self) -> Handle {
        self.handle
    }

    /// The children the directory lists now, with their identifiers, and not `.` or `..`.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses the listing.
    pub fn children(&self) -> Result<Vec<Child>> {
        Ok(self.children_up_to(usize::MAX)?.unwrap_or_default())
    }

    /// As [`DirHandle::children`], but reads no further than the one child that shows the
    /// directory holds more than `limit`: the answer is then `None`, and no list of the rest is
    /// ever made.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses the listing.
    pub fn children_up_to(&self, limit: usize) -> Result<Option<Vec<Child>>> {
        // 64 KiB, aligned for the records' 64-bit fields.
        let mut buffer = vec![0_u64; 8192];
        let mut class = FileIdExtdDirectoryRestartInfo;
        let mut children = Vec::new();
        loop {
            // SAFETY: the handle is open for listing and the buffer length is passed.
            let read = unsafe {
                GetFileInformationByHandleEx(
                    self.handle.raw(),
                    class,
                    buffer.as_mut_ptr().cast::<c_void>(),
                    (buffer.len() * size_of::<u64>()) as u32,
                )
            };
            class = FileIdExtdDirectoryInfo;
            if read == 0 {
                // SAFETY: reads the calling thread's last error.
                let code = unsafe { GetLastError() };
                if code == ERROR_NO_MORE_FILES {
                    return Ok(Some(children));
                }
                // text: walk_children-1
                return Err(error(code, "listing a directory"));
            }
            let base = buffer.as_ptr().cast::<u8>();
            let mut offset = 0_usize;
            loop {
                // SAFETY: the platform filled records of this layout one after another, each
                // 8-byte aligned, and `offset` only moves by the length each record states.
                let record = unsafe { &*base.add(offset).cast::<FILE_ID_EXTD_DIR_INFO>() };
                let units = record.FileNameLength as usize / 2;
                // SAFETY: the name's units follow the fixed fields and lie inside the record.
                let name = unsafe {
                    std::slice::from_raw_parts(
                        std::ptr::addr_of!(record.FileName).cast::<u16>(),
                        units,
                    )
                };
                let dots = name == [u16::from(b'.')] || name == [u16::from(b'.'), u16::from(b'.')];
                if !dots {
                    if children.len() >= limit {
                        return Ok(None);
                    }
                    children.push(Child {
                        name: name.to_vec(),
                        key: FileKey {
                            volume_serial: self.key.volume_serial,
                            file_id: record.FileId.Identifier,
                        },
                        attributes: record.FileAttributes,
                    });
                }
                if record.NextEntryOffset == 0 {
                    break;
                }
                offset += record.NextEntryOffset as usize;
            }
        }
    }

    /// Opens one listed child by its name, relative to this directory's handle, for the access given
    /// plus the right to read its attributes, checks that it is the object the listing named, and
    /// reads it back.
    ///
    /// The child is opened by name, and not by identifier, because the platform lets an object
    /// that was opened by identifier be renamed or deleted whatever the handle's sharing says, and
    /// holds one that was opened through its name. The handle is not open for delete sharing, so
    /// while it is held the child cannot be renamed or removed by anyone else. A directory, or a
    /// file with one name, must have a final path that is this directory's plus exactly the listed
    /// name. A file with more than one name may show any of them as its final path, so its place is
    /// not shown that way and the caller reads `links` and decides.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a call that is not a loss of the child.
    pub fn open_child(
        &self,
        child: &Child,
        access: u32,
    ) -> Result<std::result::Result<Opened, Lost>> {
        self.open_child_shared(child, access, FILE_SHARE_READ | FILE_SHARE_WRITE)
    }

    /// As [`DirHandle::open_child`], with the sharing mode given whole: what another open of the
    /// child may ask for while the returned handle is open.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a call that is not a loss of the child.
    pub fn open_child_shared(
        &self,
        child: &Child,
        access: u32,
        share: u32,
    ) -> Result<std::result::Result<Opened, Lost>> {
        let handle = match DirHandle::open_beneath_shared(
            &self.handle,
            &child.name,
            access,
            share,
            FILE_OPEN,
        ) {
            Ok(handle) => handle,
            Err(failure)
                if failure.code == ERROR_FILE_NOT_FOUND || failure.code == ERROR_PATH_NOT_FOUND =>
            {
                return Ok(Err(Lost::Gone));
            }
            Err(failure) => return Ok(Err(Lost::Refused(failure.code))),
        };
        self.read_child(handle, child)
    }

    /// Reads back an opened child: that it is the listed object, what kind it is, how many names it
    /// has, and that its place is this directory's plus the listed name.
    fn read_child(
        &self,
        handle: Handle,
        child: &Child,
    ) -> Result<std::result::Result<Opened, Lost>> {
        if key_of(&handle)? != child.key {
            return Ok(Err(Lost::IdentityChanged));
        }
        let tag: FILE_ATTRIBUTE_TAG_INFO = query(
            &handle,
            FileAttributeTagInfo,
            "reading an object's attributes",
        )?;
        let standard: FILE_STANDARD_INFO =
            query(&handle, FileStandardInfo, "reading an object's link count")?;
        let kind = if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            Kind::ReparsePoint
        } else if standard.Directory {
            Kind::Directory
        } else {
            Kind::File
        };
        let several_names = kind == Kind::File && standard.NumberOfLinks > 1;
        if !several_names {
            let path = final_path(&handle)?;
            let beneath = path.len() == self.path.len() + 1 + child.name.len()
                && path.starts_with(&self.path)
                && path[self.path.len()] == u16::from(b'\\')
                && path[self.path.len() + 1..] == child.name[..];
            if !beneath {
                return Ok(Err(Lost::MovedOut));
            }
        }
        Ok(Ok(Opened {
            handle,
            key: child.key,
            kind,
            attributes: tag.FileAttributes,
            links: standard.NumberOfLinks,
        }))
    }

    /// Turns a directory that was opened as a child, with listing access, into a held directory.
    pub(super) fn from_opened(opened: Opened) -> Result<DirHandle> {
        let path = final_path(&opened.handle)?;
        Ok(DirHandle {
            handle: opened.handle,
            key: opened.key,
            path,
        })
    }
}

/// Why an anchor is not accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnchorRefusal {
    /// The object is a reparse point.
    #[error("the directory is a reparse point")]
    ReparsePoint,
    /// The object is not a directory.
    // text: walk-8
    #[error("the object is not a directory")]
    NotADirectory,
    /// The volume is not accepted.
    // text: walk-9
    #[error("{0}")]
    Volume(VolumeRefusal),
}

/// One child shown to the visitor, with the directory that holds it.
pub struct Entry<'a> {
    /// The held directory the child was listed from.
    pub dir: &'a DirHandle,
    /// The child as listed.
    pub child: &'a Child,
    /// The level below the start, one for the start's own children.
    pub depth: usize,
}

impl Entry<'_> {
    /// Opens the child with the access the action needs, from the held directory, and reads it
    /// back. See [`DirHandle::open_child`].
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a call that is not a loss of the child.
    pub fn open(&self, access: u32) -> Result<std::result::Result<Opened, Lost>> {
        self.dir.open_child(self.child, access)
    }
}

/// Walks the tree below `start`, calling `visit` for every child before it goes into it.
///
/// A directory is entered only when the visitor says so, only when it is a directory and not a
/// reparse point, and only when it opens and reads back as described at [`DirHandle::open_child`];
/// a child that fails that is listed in the report and nothing is done to it. A directory is closed
/// when the walk of its subtree ends; [`walk_handing_over`] gives it to the caller instead.
///
/// # Errors
///
/// Returns an error when the platform refuses a call, the tree is larger than `bounds` or the
/// visitor fails.
pub fn walk(
    start: &DirHandle,
    bounds: Bounds,
    visit: &mut dyn FnMut(&Entry<'_>) -> Result<Verdict>,
) -> std::result::Result<Report, WalkError> {
    walk_handing_over(start, bounds, visit, &mut drop)
}

/// Walks the tree below `start` as [`walk`] does, and gives each directory it entered to `left`
/// when the walk of its subtree has ended, instead of closing it.
///
/// `left` receives the directory open and held, without delete sharing, so it cannot be renamed or
/// removed until the caller drops it. A directory is handed over after the last child below it was
/// shown to the visitor and before the directory that holds it, so a directory comes after every
/// directory below it. An empty directory is handed over too. These are not handed over: `start`,
/// which the caller holds already; a file; a directory that the visitor skipped; and a child that
/// is lost, which the report lists. When the walk fails, the directories already handed over stay
/// with the caller; the directory where it failed and every directory on the way to it from
/// `start` are not handed over, and they close.
///
/// # Errors
///
/// Returns an error when the platform refuses a call, the tree is larger than `bounds` or the
/// visitor fails.
pub fn walk_handing_over(
    start: &DirHandle,
    bounds: Bounds,
    visit: &mut dyn FnMut(&Entry<'_>) -> Result<Verdict>,
    left: &mut dyn FnMut(DirHandle),
) -> std::result::Result<Report, WalkError> {
    let mut report = Report::default();
    walk_directory(start, 1, bounds, visit, left, &mut report)?;
    Ok(report)
}

fn walk_directory(
    dir: &DirHandle,
    depth: usize,
    bounds: Bounds,
    visit: &mut dyn FnMut(&Entry<'_>) -> Result<Verdict>,
    left: &mut dyn FnMut(DirHandle),
    report: &mut Report,
) -> std::result::Result<(), WalkError> {
    // No more children are read than the walk may still visit: a folder of millions of names is
    // refused at the first name over the bound, not listed whole.
    let room = bounds.objects.saturating_sub(report.visited);
    let Some(children) = dir.children_up_to(room)? else {
        return Err(WalkError::TooLarge(bounds.objects));
    };
    for child in children {
        report.visited += 1;
        if report.visited > bounds.objects {
            return Err(WalkError::TooLarge(bounds.objects));
        }
        let verdict = visit(&Entry {
            dir,
            child: &child,
            depth,
        })?;
        let may_enter = child.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
            && child.attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0;
        if verdict == Verdict::Skip || !may_enter {
            continue;
        }
        if depth >= bounds.depth {
            return Err(WalkError::TooDeep(bounds.depth));
        }
        match dir.open_child(&child, LIST)? {
            Ok(opened) if opened.kind == Kind::Directory => {
                let held = DirHandle::from_opened(opened)?;
                walk_directory(&held, depth + 1, bounds, visit, left, report)?;
                left(held);
            }
            Ok(_) => report.problems.push(Problem {
                name: child.display(),
                lost: Lost::IdentityChanged,
            }),
            Err(lost) => report.problems.push(Problem {
                name: child.display(),
                lost,
            }),
        }
    }
    Ok(())
}

/// The platform's own wording for a failed native call.
fn nt_error(status: i32, what: &str) -> super::ffi::Error {
    // SAFETY: converts a status code to a Windows error number; it reads nothing else.
    error(unsafe { RtlNtStatusToDosError(status) }, what)
}

impl DirHandle {
    /// Opens the name `name` directly beneath this directory, relative to its handle and never
    /// through a path, without following a reparse point: a link is opened as itself. The handle
    /// is not open for delete sharing unless `share_delete` says so.
    ///
    /// # Errors
    ///
    /// Returns the platform's error when the name cannot be opened.
    pub fn open_name(&self, name: &[u16], access: u32, share_delete: bool) -> Result<Handle> {
        self.nt_open_name(name, access, share_delete, FILE_OPEN)
    }

    /// Makes a new file named `name` directly beneath this directory, relative to its handle, and
    /// fails when the name exists.
    ///
    /// # Errors
    ///
    /// Returns the platform's error when the file cannot be made.
    pub fn create_file_named(&self, name: &[u16], access: u32) -> Result<Handle> {
        self.nt_open_name(name, access, false, FILE_CREATE)
    }

    fn nt_open_name(
        &self,
        name: &[u16],
        access: u32,
        share_delete: bool,
        disposition: u32,
    ) -> Result<Handle> {
        DirHandle::open_beneath(&self.handle, name, access, share_delete, disposition)
    }

    /// Opens or makes the name `name` directly beneath the directory that `root` holds, relative to
    /// that handle and never through a path, without following a reparse point.
    ///
    /// # Errors
    ///
    /// Returns the platform's error when the name cannot be opened or made.
    pub fn open_beneath(
        root: &Handle,
        name: &[u16],
        access: u32,
        share_delete: bool,
        disposition: u32,
    ) -> Result<Handle> {
        let share =
            FILE_SHARE_READ | FILE_SHARE_WRITE | if share_delete { FILE_SHARE_DELETE } else { 0 };
        DirHandle::open_beneath_shared(root, name, access, share, disposition)
    }

    /// As [`DirHandle::open_beneath`], with the sharing mode given whole: what another open of the
    /// object may ask for while this handle is open.
    ///
    /// # Errors
    ///
    /// Returns the platform's error when the name cannot be opened or made.
    pub fn open_beneath_shared(
        root: &Handle,
        name: &[u16],
        access: u32,
        share: u32,
        disposition: u32,
    ) -> Result<Handle> {
        let bytes = name.len() * 2;
        if bytes > usize::from(u16::MAX) {
            // text: walk-10
            return Err(error(0, "a name too long for the platform"));
        }
        let mut units = name.to_vec();
        let text = UNICODE_STRING {
            Length: bytes as u16,
            MaximumLength: bytes as u16,
            Buffer: units.as_mut_ptr(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: root.raw(),
            ObjectName: &raw const text,
            // Names come from a listing and are matched exactly, so a directory that tells names apart
            // by case never opens the wrong one.
            Attributes: 0,
            SecurityDescriptor: null(),
            SecurityQualityOfService: null(),
        };
        // An open of an existing name asks to complete at once on an opportunistic lock: where the
        // open owes a break to the holder of a lock, the call returns the success status that says
        // so, with the handle, and does not wait for the holder to answer.
        let complete_at_once = if disposition == FILE_OPEN {
            FILE_COMPLETE_IF_OPLOCKED
        } else {
            0
        };
        let mut raw: HANDLE = std::ptr::null_mut();
        let mut status_block = IO_STATUS_BLOCK::default();
        // SAFETY: the name, the attributes and the status block live through the call, the
        // directory handle is open, and the call keeps none of them.
        let status = unsafe {
            NtCreateFile(
                &raw mut raw,
                access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                &raw const attributes,
                &raw mut status_block,
                null(),
                0,
                share,
                disposition,
                FILE_OPEN_REPARSE_POINT
                    | FILE_OPEN_FOR_BACKUP_INTENT
                    | FILE_SYNCHRONOUS_IO_NONALERT
                    | complete_at_once,
                null(),
                0,
            )
        };
        if status < 0 {
            return Err(nt_error(status, "opening a name beneath a held directory"));
        }
        // text: walk_nt_open_name-1
        Handle::new(raw, "opening a name beneath a held directory")
    }
}

impl DirHandle {
    /// Opens the directory named `name` directly beneath this one, relative to its handle, and
    /// holds it: it must be a directory and not a reparse point, and its final path must be this
    /// directory's plus the name (a volume's root is the directory whose path already ends in a
    /// backslash).
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a call that is not a loss of the child.
    pub fn open_directory_named(
        &self,
        name: &[u16],
        access: u32,
    ) -> Result<std::result::Result<DirHandle, Lost>> {
        let handle = match self.open_name(name, access, false) {
            Ok(handle) => handle,
            Err(failure)
                if failure.code == ERROR_FILE_NOT_FOUND || failure.code == ERROR_PATH_NOT_FOUND =>
            {
                return Ok(Err(Lost::Gone));
            }
            Err(failure) => return Ok(Err(Lost::Refused(failure.code))),
        };
        let tag: FILE_ATTRIBUTE_TAG_INFO = query(
            &handle,
            FileAttributeTagInfo,
            "reading a directory's attributes",
        )?;
        if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        {
            return Ok(Err(Lost::IdentityChanged));
        }
        let path = final_path(&handle)?;
        // A volume's root already ends in a backslash; every other directory's path does not.
        let prefix = if self.path.last() == Some(&u16::from(b'\\')) {
            self.path.len()
        } else {
            self.path.len() + 1
        };
        let beneath = path.len() == prefix + name.len()
            && path.starts_with(&self.path)
            && path[prefix - 1] == u16::from(b'\\')
            && path[prefix..] == *name;
        if !beneath {
            return Ok(Err(Lost::MovedOut));
        }
        let key = key_of(&handle)?;
        Ok(Ok(DirHandle { handle, key, path }))
    }

    /// Opens the folder that a client spelled beneath this one, relative to its handle, and holds
    /// it. The platform finds the name by its own rules (a short name and any case of a name
    /// find the folder), and the folder's final path must be this folder's path and exactly one
    /// name. A reparse point is never entered: it is refused with its tag, and a mount point is
    /// told from a junction by its data.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform refuses a call that is not a refusal of the name.
    pub fn open_folder_spelled(
        &self,
        name: &[u16],
        access: u32,
    ) -> Result<std::result::Result<DirHandle, NotFolder>> {
        let handle = match self.open_name(name, access, false) {
            Ok(handle) => handle,
            Err(failure)
                if failure.code == ERROR_FILE_NOT_FOUND || failure.code == ERROR_PATH_NOT_FOUND =>
            {
                return Ok(Err(NotFolder::Gone));
            }
            Err(failure) => return Ok(Err(NotFolder::Refused(failure.code))),
        };
        let tag: FILE_ATTRIBUTE_TAG_INFO = query(
            &handle,
            FileAttributeTagInfo,
            "reading a directory's attributes",
        )?;
        if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            let volume_mount =
                tag.ReparseTag == MOUNT_POINT_TAG && is_volume_mount(&reparse_data(&handle)?);
            return Ok(Err(NotFolder::Link {
                tag: tag.ReparseTag,
                volume_mount,
            }));
        }
        if tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Ok(Err(NotFolder::Gone));
        }
        let path = final_path(&handle)?;
        // A volume's root already ends in a backslash; every other directory's path does not.
        let prefix = if self.path.last() == Some(&u16::from(b'\\')) {
            self.path.len()
        } else {
            self.path.len() + 1
        };
        let beneath = path.len() > prefix
            && path.starts_with(&self.path)
            && path[prefix - 1] == u16::from(b'\\')
            && !path[prefix..].contains(&u16::from(b'\\'));
        if !beneath {
            return Ok(Err(NotFolder::MovedOut));
        }
        let key = key_of(&handle)?;
        Ok(Ok(DirHandle { handle, key, path }))
    }
}
