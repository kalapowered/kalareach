// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What is asked of Windows about processes, folders, the person and the machine.

use super::{Program, names};
use crate::paths;
use crate::plugins::apps;
use crate::shells::Shell;
use kr_hold::windows::{console, pipe, sys};
use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::OnceLock;
use tokio::sync::mpsc;
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, GetLastError, LocalFree, NO_ERROR,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, SetFileSecurityW, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_ANY, RegGetValueW};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTSFreeMemory, WTSINFOW,
    WTSQuerySessionInformationW, WTSSessionInfo,
};
use windows_sys::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, INFINITE, OpenEventW, OpenProcess,
    OpenProcessToken, PROCESS_BASIC_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ, QueryFullProcessImageNameW, SetEvent,
    TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

pub(super) fn owned(handle: *mut c_void) -> Option<OwnedHandle> {
    // SAFETY: a handle that a call just made, so nobody else owns it. Null means that it failed.
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// The program in front: the process that the pseudoconsole has in front, or a coding agent among
/// those that it started, so that one that a script or another shell runs is found too.
pub fn program(front: u32) -> Option<Program> {
    let all = console::processes();
    let mut members = vec![front];
    let mut next = 0;
    while let Some(&parent) = members.get(next) {
        next += 1;
        // A child is younger than its parent. An older one has a number that was used before.
        let born = console::started(parent);
        let children: Vec<u32> = all
            .iter()
            .filter(|(id, (by, _))| *by == parent && !members.contains(id))
            .filter(|(id, _)| console::started(**id) >= born)
            .map(|(id, _)| *id)
            .collect();
        members.extend(children);
    }
    // The leader first, then the oldest, so that the same one is found each time.
    members.sort_by_cached_key(|&pid| (pid != front, console::started(pid)));
    let mut first = None;
    for pid in members {
        let Some(program) = process(pid) else { continue };
        if apps::known(&program).is_some_and(|app| app.program.agent) {
            return Some(program);
        }
        first.get_or_insert(program);
    }
    first
}

/// This one process, whatever started it.
pub fn process(pid: u32) -> Option<Program> {
    let path = exe(pid)?;
    let args = Memory::of(pid).and_then(|memory| memory.args()).unwrap_or_default();
    let started = console::started(pid);
    Some(Program { pid, started, name: names::name(&path, &args), path, args })
}

/// Ends a program of the person's own.
pub fn end(program: &Program) -> bool {
    // Its number may be another's by now.
    let there = process(program.pid).as_ref() == Some(program);
    if there {
        kill(program.pid);
    }
    there
}

pub fn exe(pid: u32) -> Option<PathBuf> {
    // SAFETY: no pointers.
    let process = owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    let mut path = vec![0u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the buffer is as long as the call is told.
    let got = unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
    };
    (got != 0).then(|| PathBuf::from(OsString::from_wide(&path[..length as usize])))
}

/// Nothing here has panes that outlive a session.
pub fn same_terminal(_one: u32, _other: u32) -> bool {
    true
}

/// Whether a process still runs.
pub fn alive(pid: u32) -> bool {
    const ACCESS: u32 = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: no pointers.
    let Some(process) = owned(unsafe { OpenProcess(ACCESS, 0, pid) }) else { return false };
    // SAFETY: the handle is ours.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT }
}

/// Every TCP port that is listened on, with its address, and whether one of these processes does it.
pub fn listeners(ours: impl Fn(u32) -> bool) -> Vec<(bool, IpAddr, u16)> {
    // The port stands in the low half, in the order of the network.
    let port = |word: u32| u16::from_be(word as u16);
    let mut all = Vec::new();
    if let Some(table) = listen_table(AF_INET) {
        let table = table.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
        // SAFETY: the call wrote a count and that many rows.
        let rows = unsafe {
            let first = (&raw const (*table).table).cast::<MIB_TCPROW_OWNER_PID>();
            std::slice::from_raw_parts(first, (*table).dwNumEntries as usize)
        };
        all.extend(rows.iter().map(|row| {
            let address = Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes());
            (ours(row.dwOwningPid), address.into(), port(row.dwLocalPort))
        }));
    }
    if let Some(table) = listen_table(AF_INET6) {
        let table = table.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
        // SAFETY: the call wrote a count and that many rows.
        let rows = unsafe {
            let first = (&raw const (*table).table).cast::<MIB_TCP6ROW_OWNER_PID>();
            std::slice::from_raw_parts(first, (*table).dwNumEntries as usize)
        };
        all.extend(rows.iter().map(|row| {
            let address = Ipv6Addr::from(row.ucLocalAddr);
            (ours(row.dwOwningPid), address.into(), port(row.dwLocalPort))
        }));
    }
    all
}

/// The table of listening ports of one family of addresses, as words, which is how it is aligned.
fn listen_table(family: u16) -> Option<Vec<u32>> {
    let mut size = 0;
    // It can grow between being measured and being read.
    for _ in 0..4 {
        let mut table = vec![0u32; (size as usize).div_ceil(4)];
        let buffer = if table.is_empty() { null_mut() } else { table.as_mut_ptr().cast() };
        // SAFETY: a buffer of the size that the call is told, or none and a size of nothing.
        let code = unsafe {
            let class = TCP_TABLE_OWNER_PID_LISTENER;
            GetExtendedTcpTable(buffer, &mut size, 0, u32::from(family), class, 0)
        };
        match code {
            NO_ERROR if !table.is_empty() => return Some(table),
            ERROR_INSUFFICIENT_BUFFER => {}
            _ => return None,
        }
    }
    None
}

/// The folder that a process is in. A shell that keeps its own and doesn't change this one says
/// where it is in its output.
pub fn folder_of(pid: u32) -> Option<PathBuf> {
    let folder = PathBuf::from(Memory::of(pid)?.folder()?);
    // "C:\x\" is written "C:\x", and "C:\" stays.
    Some(folder.components().collect())
}

/// What a process was started with, read from its memory. These places have stayed where they are
/// for as long as there has been 64-bit Windows.
struct Memory {
    process: OwnedHandle,
    parameters: usize,
}

impl Memory {
    fn of(pid: u32) -> Option<Memory> {
        const WHAT: u32 = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ;
        // SAFETY: no pointers.
        let process = owned(unsafe { OpenProcess(WHAT, 0, pid) })?;
        // SAFETY: plain data, and all zeroes is its start.
        let mut basic: PROCESS_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the call fills in as much as it is told there is room for.
        let status = unsafe {
            NtQueryInformationProcess(
                process.as_raw_handle(),
                ProcessBasicInformation,
                (&raw mut basic).cast(),
                size_of_val(&basic) as u32,
                std::ptr::null_mut(),
            )
        };
        if status < 0 {
            return None;
        }
        let mut memory = Memory { process, parameters: 0 };
        let parameters = memory.read(basic.PebBaseAddress as usize + 0x20, 8)?;
        memory.parameters = u64::from_le_bytes(parameters.try_into().ok()?) as usize;
        Some(memory)
    }

    fn read(&self, at: usize, length: usize) -> Option<Vec<u8>> {
        let mut bytes = vec![0u8; length];
        let mut got = 0;
        // SAFETY: the buffer is as long as the call is told. A bad address makes it fail.
        let read = unsafe {
            ReadProcessMemory(
                self.process.as_raw_handle(),
                at as *const c_void,
                bytes.as_mut_ptr().cast(),
                length,
                &mut got,
            )
        };
        (read != 0 && got == length).then_some(bytes)
    }

    /// A text of the parameters: its length in bytes, and where it is.
    fn text(&self, at: usize) -> Option<Vec<u16>> {
        let head = self.read(self.parameters + at, 16)?;
        let length = usize::from(u16::from_le_bytes(head[..2].try_into().ok()?));
        let from = u64::from_le_bytes(head[8..].try_into().ok()?) as usize;
        let bytes = self.read(from, length)?;
        Some(bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect())
    }

    fn folder(&self) -> Option<OsString> {
        Some(OsString::from_wide(&self.text(0x38)?))
    }

    fn args(&self) -> Option<Vec<String>> {
        let mut line = self.text(0x70)?;
        line.push(0);
        let mut count = 0;
        // SAFETY: a text that ends in NUL. The answer is one block that is freed below.
        unsafe {
            let words = CommandLineToArgvW(line.as_ptr(), &mut count);
            if words.is_null() {
                return None;
            }
            let args = (0..count as usize)
                .map(|i| {
                    let word = *words.add(i);
                    let length = (0..).take_while(|&j| *word.add(j) != 0).count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(word, length))
                })
                .collect();
            LocalFree(words.cast());
            Some(args)
        }
    }
}

/// Puts a new file in the place of an old one.
pub fn replace(new: &Path, path: &Path) -> io::Result<()> {
    std::fs::rename(new, path)
}

/// Whether something that this process started runs now.
pub fn has_started(pid: u32) -> bool {
    console::processes().values().any(|&(by, _)| by == pid)
}

/// The shell that started this process, if a shell did.
pub fn parent_shell() -> Option<PathBuf> {
    let all = console::processes();
    let (parent, name) =
        all.get(&std::process::id()).and_then(|(by, _)| Some((*by, &all.get(by)?.1)))?;
    Shell::called(name).and_then(|_| exe(parent))
}

/// The person's own shell.
pub fn login_shell() -> PathBuf {
    crate::shells::own()
}

/// The variables that a new terminal window would have, as the registry has them now.
pub fn environment() -> Vec<(OsString, OsString)> {
    let mut environment = fresh().unwrap_or_else(|| std::env::vars_os().collect());
    environment.retain(|(name, _)| !name.eq_ignore_ascii_case("KR_HOME"));
    // A home of its own for KalaReach has to reach what runs in the session.
    if let Some(home) = std::env::var_os("KR_HOME") {
        environment.push(("KR_HOME".into(), home));
    }
    environment
}

fn fresh() -> Option<Vec<(OsString, OsString)>> {
    let mut token = std::ptr::null_mut();
    // SAFETY: a pointer to the handle that the call fills in.
    let opened =
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token) };
    let token = (opened != 0).then(|| owned(token)).flatten()?;
    let mut block = std::ptr::null_mut();
    // SAFETY: the call allocates a block of texts that ends with an empty one. It is freed below.
    unsafe {
        if CreateEnvironmentBlock(&mut block, token.as_raw_handle(), 0) == 0 {
            return None;
        }
        let mut entry = block as *const u16;
        let mut all = Vec::new();
        while *entry != 0 {
            let length = (0..).take_while(|&i| *entry.add(i) != 0).count();
            let text = std::slice::from_raw_parts(entry, length);
            // Names that start with "=" belong to `cmd`, so the sign is looked for after that.
            if let Some(sign) = text.iter().skip(1).position(|&unit| unit == u16::from(b'=')) {
                let (name, value) = text.split_at(sign + 1);
                all.push((OsString::from_wide(name), OsString::from_wide(&value[1..])));
            }
            entry = entry.add(length + 1);
        }
        DestroyEnvironmentBlock(block);
        Some(all)
    }
}

/// Two names of the same file.
pub fn same_file(one: &Path, other: &Path) -> bool {
    let identity = |path: &Path| {
        let file = std::fs::File::open(path).ok()?;
        // SAFETY: plain data that the call fills in, from a handle that lives.
        unsafe {
            let mut about: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            (GetFileInformationByHandle(file.as_raw_handle(), &mut about) != 0).then_some((
                about.dwVolumeSerialNumber,
                about.nFileIndexHigh,
                about.nFileIndexLow,
            ))
        }
    };
    identity(one).is_some_and(|one| identity(other) == Some(one))
}

/// What still runs in a job of ours stays when its handle goes.
pub fn let_go(job: &OwnedHandle) {
    // SAFETY: plain data, and a handle that lives. A job with no limit outlives its handle.
    unsafe {
        let limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        );
    }
}

/// Puts a process, and all that it starts from now on, into a job that is ended when the returned
/// handle is dropped, or when this process ends.
pub fn end_with_us(process: *mut c_void) -> io::Result<OwnedHandle> {
    // SAFETY: a job with no name. The limits are read during the call.
    unsafe {
        let job = owned(CreateJobObjectW(std::ptr::null(), std::ptr::null()))
            .ok_or_else(io::Error::last_os_error)?;
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        sys::check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        sys::check(AssignProcessToJobObject(job.as_raw_handle(), process))?;
        Ok(job)
    }
}

/// A descriptor made from its written form, freed when done.
struct Descriptor(*mut c_void);

impl Descriptor {
    fn new(text: &str) -> io::Result<Descriptor> {
        let text = sys::wide(text);
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: a text that ends in NUL, and a pointer to what the call allocates.
        sys::check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        })?;
        Ok(Descriptor(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the call in `new`.
        unsafe { LocalFree(self.0) };
    }
}

/// Forgets what was typed and not read yet, so that it can't answer a question that comes now.
pub fn forget_typed() {
    // SAFETY: both take no pointers; on anything but a console they fail and change nothing.
    unsafe {
        use windows_sys::Win32::System::Console;
        Console::FlushConsoleInputBuffer(Console::GetStdHandle(Console::STD_INPUT_HANDLE));
    }
}

/// The old console window shows the codes for colours and places as text unless it is told that
/// they are codes. Only Windows Terminal reads them without that.
pub fn read_codes() {
    use windows_sys::Win32::System::Console;
    for which in [Console::STD_OUTPUT_HANDLE, Console::STD_ERROR_HANDLE] {
        // SAFETY: plain calls with a number to fill in; what isn't a console has no mode and stays
        // as it is.
        unsafe {
            let handle = Console::GetStdHandle(which);
            let mut mode = 0;
            if Console::GetConsoleMode(handle, &mut mode) != 0 {
                let read =
                    Console::ENABLE_PROCESSED_OUTPUT | Console::ENABLE_VIRTUAL_TERMINAL_PROCESSING;
                Console::SetConsoleMode(handle, mode | read);
            }
        }
    }
}

/// What is made in the person's profile is theirs from the first moment, so these two need no more
/// than the folder has. `make_private` narrows it.
pub fn private_folder(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

pub fn append_private(path: &Path) -> io::Result<std::fs::File> {
    std::fs::File::options().create(true).append(true).open(path)
}

/// Only this person, the system and administrators can read or change it, and what is made in it.
pub fn make_private(path: &Path) -> io::Result<()> {
    let sid = sys::user_sid()?;
    let inherit = if path.is_dir() { "OICI" } else { "" };
    let rules: String =
        [sid.as_str(), "SY", "BA"].iter().map(|who| format!("(A;{inherit};FA;;;{who})")).collect();
    let descriptor = Descriptor::new(&format!("D:P{rules}"))?;
    let path = sys::wide(path);
    // SAFETY: a path that ends in NUL and a descriptor that lives through the call.
    sys::check(unsafe { SetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, descriptor.0) })
}

/// Bytes that nobody can guess.
pub fn random<const N: usize>() -> [u8; N] {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes).expect("Windows gives random bytes");
    bytes
}

/// A value of the machine's part of the registry, as bytes.
fn registry(key: &str, name: &str) -> Option<Vec<u8>> {
    let (key, name) = (sys::wide(key), sys::wide(name));
    let mut value = vec![0u8; 512];
    let mut length = value.len() as u32;
    // SAFETY: texts that end in NUL, and a buffer as long as the call is told.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_ANY,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut length,
        )
    };
    value.truncate(length as usize);
    (status == 0).then_some(value)
}

fn registry_text(key: &str, name: &str) -> String {
    let bytes = registry(key, name).unwrap_or_default();
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Changes with every start of the computer. Windows counts its starts.
pub fn boot_id() -> String {
    const KEY: &str =
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters";
    let count = registry(KEY, "BootId").and_then(|bytes| bytes.try_into().ok());
    count.map(|bytes| u32::from_le_bytes(bytes).to_string()).unwrap_or_default()
}

/// The number of our Windows session, and when the person signed in to it. Windows may give the number
/// to a later one again. Nothing for services and for who comes over SSH: session 0 lasts.
pub fn sign_in() -> String {
    // Asked once: it stays the same, and Windows may not answer as the person signs out.
    static KNOWN: OnceLock<String> = OnceLock::new();
    if let Some(known) = KNOWN.get() {
        return known.clone();
    }
    let mut session = 0;
    // SAFETY: a pointer to the number that the call fills in.
    let got = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    if got == 0 || session == 0 {
        return String::new();
    }
    let Some(at) = signed_in_at(session) else { return String::new() };
    KNOWN.get_or_init(|| format!("{session} {at}")).clone()
}

/// A Windows session that isn't there any more, or is somebody else's by now, can't be asked about.
pub fn signed_in(sign_in: &str) -> bool {
    let Some((session, at)) = sign_in.split_once(' ') else { return false };
    session.parse().ok().and_then(signed_in_at).is_some_and(|now| now.to_string() == at)
}

fn signed_in_at(session: u32) -> Option<i64> {
    let (mut about, mut length) = (null_mut(), 0);
    // SAFETY: what the call gives back is ours to free, and it is read only where it is as long as
    // it should be.
    unsafe {
        let here = WTS_CURRENT_SERVER_HANDLE;
        if WTSQuerySessionInformationW(here, session, WTSSessionInfo, &mut about, &mut length) == 0
        {
            return None;
        }
        let whole = length as usize >= size_of::<WTSINFOW>();
        let at = whole.then(|| about.cast::<WTSINFOW>().read_unaligned().LogonTime);
        WTSFreeMemory(about.cast());
        at.filter(|&at| at != 0)
    }
}

pub fn machine_name() -> String {
    let mut name = [0u16; 256];
    let mut length = name.len() as u32;
    // SAFETY: the buffer is as long as the call is told.
    let got = unsafe {
        GetComputerNameExW(ComputerNamePhysicalDnsHostname, name.as_mut_ptr(), &mut length)
    };
    if got == 0 {
        return String::new();
    }
    String::from_utf16_lossy(&name[..length as usize])
}

/// "Windows 11 Pro 24H2".
pub fn system_version() -> String {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut name = registry_text(KEY, "ProductName");
    if name.is_empty() {
        return "Windows".to_owned();
    }
    // Windows 11 still calls itself 10 here. Its builds start at 22000.
    if registry_text(KEY, "CurrentBuildNumber").parse::<u32>().is_ok_and(|build| build >= 22000) {
        name = name.replace("Windows 10", "Windows 11");
    }
    let edition = registry_text(KEY, "DisplayVersion");
    format!("{name} {edition}").trim_end().to_owned()
}

/// The name of the event by which the main process `process` is asked for `what`. It has that
/// process's number in it, so that nobody else can have the name first.
fn event_name(process: u32, what: &str) -> io::Result<Vec<u16>> {
    let number = pipe::number(&paths::main_socket())?;
    Ok(sys::wide(OsStr::new(&format!(r"Global\kalareach-{process}{number}-{what}"))))
}

/// Hears when another program of this person asks this process for `what`. It takes the place of
/// the signals that other systems have.
pub fn asked(what: &str) -> io::Result<mpsc::Receiver<()>> {
    let sid = sys::user_sid()?;
    let descriptor = Descriptor::new(&format!("O:{sid}D:P(A;;GA;;;{sid})"))?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let name = event_name(std::process::id(), what)?;
    // SAFETY: attributes and a name that live through the call.
    let (event, existed) = unsafe {
        let event = CreateEventW(&attributes, 0, 0, name.as_ptr());
        (owned(event), GetLastError() == ERROR_ALREADY_EXISTS)
    };
    // Somebody else's event under our name would let them ask.
    let event = event.filter(|_| !existed).ok_or_else(io::Error::last_os_error)?;
    let (tell, told) = mpsc::channel(1);
    std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        // SAFETY: the event lives as long as this thread.
        while unsafe { WaitForSingleObject(event.as_raw_handle(), INFINITE) } == 0 {
            if tell.blocking_send(()).is_err() {
                break;
            }
        }
    })?;
    Ok(told)
}

/// Ends `process`, which is one of ours and doesn't answer.
pub fn kill(process: u32) {
    // SAFETY: a plain system call.
    if let Some(process) = owned(unsafe { OpenProcess(PROCESS_TERMINATE, 0, process) }) {
        // SAFETY: a handle that lives.
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
    }
}

/// Asks `process`, which is one of ours.
pub fn ask(process: u32, what: &str) {
    let Ok(name) = event_name(process, what) else { return };
    // SAFETY: a name that ends in NUL.
    if let Some(event) = owned(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) }) {
        // SAFETY: a handle that lives.
        unsafe { SetEvent(event.as_raw_handle()) };
    }
}
