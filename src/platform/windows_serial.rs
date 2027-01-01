use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DuplicateHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType, QueryDosDeviceW};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use super::serial_port::{
    PortHolder, ReclaimOutcome, dedup_holders, display_process_name, should_skip_reclaim,
};
use super::windows::wide;

const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
const OBJECT_NAME_INFORMATION: u32 = 1;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32.cast_signed();
const INITIAL_HANDLE_BUFFER_WORDS: usize = 0x20_000;
const MAX_HANDLE_BUFFER_WORDS: usize = 0x800_000;
const MAX_HANDLE_QUERY_RETRIES: usize = 8;
const NAME_QUERY_BUFFER_WORDS: usize = 256;
const NAME_QUERY_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_NAME_QUERY_TIMEOUTS: usize = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct SystemHandleTableEntryInfoEx {
    object: *mut c_void,
    unique_process_id: usize,
    handle_value: usize,
    granted_access: u32,
    creator_back_trace_index: u16,
    object_type_index: u16,
    handle_attributes: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        system_information_class: u32,
        system_information: *mut c_void,
        system_information_length: u32,
        return_length: *mut u32,
    ) -> i32;

    fn NtQueryObject(
        handle: HANDLE,
        object_information_class: u32,
        object_information: *mut c_void,
        object_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn from_raw(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: OwnedHandle exclusively owns a valid non-null Win32 handle.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct SendHandle(OwnedHandle);

// SAFETY: A Win32 kernel handle duplicated into this process can be queried and closed from another thread.
unsafe impl Send for SendHandle {}

struct MatchedHandle {
    process_id: u32,
    process_name: Option<String>,
    remote_handle: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanScope {
    OtherProcesses,
    #[cfg(test)]
    CurrentProcessOnly,
}

struct NameQueryWorker {
    request_tx: Option<SyncSender<SendHandle>>,
    response_rx: Option<Receiver<Option<Vec<u16>>>>,
    thread: Option<JoinHandle<()>>,
    timeouts: usize,
}

impl NameQueryWorker {
    fn new() -> Self {
        Self {
            request_tx: None,
            response_rx: None,
            thread: None,
            timeouts: 0,
        }
    }

    fn ensure_started(&mut self) -> bool {
        if self.request_tx.is_some() {
            return true;
        }
        if self.timeouts >= MAX_NAME_QUERY_TIMEOUTS {
            return false;
        }
        let (request_tx, request_rx) = mpsc::sync_channel::<SendHandle>(0);
        let (response_tx, response_rx) = mpsc::sync_channel::<Option<Vec<u16>>>(0);
        let spawned = std::thread::Builder::new()
            .name("serial-handle-query".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                while let Ok(handle) = request_rx.recv() {
                    let name = query_object_name_wide(handle.0.raw());
                    drop(handle);
                    if response_tx.send(name).is_err() {
                        break;
                    }
                }
            });
        match spawned {
            Ok(thread) => {
                self.request_tx = Some(request_tx);
                self.response_rx = Some(response_rx);
                self.thread = Some(thread);
                true
            }
            Err(_) => false,
        }
    }

    fn query(&mut self, handle: OwnedHandle) -> Option<Vec<u16>> {
        if !self.ensure_started() {
            return None;
        }
        let Some(request_tx) = &self.request_tx else {
            return None;
        };
        if request_tx.send(SendHandle(handle)).is_err() {
            self.abandon_worker();
            return None;
        }
        let Some(response_rx) = &self.response_rx else {
            return None;
        };
        match response_rx.recv_timeout(NAME_QUERY_TIMEOUT) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                self.timeouts += 1;
                self.abandon_worker();
                None
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.abandon_worker();
                None
            }
        }
    }

    fn abandon_worker(&mut self) {
        self.request_tx = None;
        self.response_rx = None;
        self.thread = None;
    }
}

impl Drop for NameQueryWorker {
    fn drop(&mut self) {
        self.request_tx = None;
        self.response_rx = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn normalize_dos_device_name(port: &str) -> &str {
    let trimmed = port.trim();
    trimmed
        .strip_prefix(r"\\.\")
        .or_else(|| trimmed.strip_prefix(r"\\?\"))
        .unwrap_or(trimmed)
}

fn resolve_nt_device_name_wide(port: &str) -> Option<Vec<u16>> {
    let name = normalize_dos_device_name(port);
    if name.is_empty() {
        return None;
    }
    let wide_name = wide(name);
    let mut capacity: usize = 256;
    while capacity <= 4096 {
        let mut buffer = vec![0u16; capacity];
        let buffer_len = u32::try_from(buffer.len()).ok()?;
        // SAFETY: wide_name is null-terminated UTF-16 and buffer is writable for buffer_len u16 units.
        let written =
            unsafe { QueryDosDeviceW(wide_name.as_ptr(), buffer.as_mut_ptr(), buffer_len) };
        if written > 0 {
            let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
            if end == 0 {
                return None;
            }
            buffer.truncate(end);
            return Some(buffer);
        }
        // SAFETY: GetLastError has no preconditions and reads this thread's last Win32 error code.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        capacity *= 2;
    }
    None
}

pub(crate) fn serial_port_exists(port: &str) -> bool {
    resolve_nt_device_name_wide(port).is_some()
}

pub(crate) fn find_port_holders(port: &str) -> Vec<PortHolder> {
    let Some(target_device) = resolve_nt_device_name_wide(port) else {
        return Vec::new();
    };
    let (matches, _processes) = scan_device_handles(&target_device, ScanScope::OtherProcesses);
    let holders = matches
        .into_iter()
        .map(|matched| PortHolder {
            process_id: matched.process_id,
            process_name: matched
                .process_name
                .unwrap_or_else(|| format!("PID {}", matched.process_id)),
        })
        .collect();
    dedup_holders(holders)
}

pub(crate) fn reclaim_port_holders(port: &str) -> ReclaimOutcome {
    let Some(target_device) = resolve_nt_device_name_wide(port) else {
        return ReclaimOutcome::NotFound;
    };
    let (matches, processes) = scan_device_handles(&target_device, ScanScope::OtherProcesses);
    if matches.is_empty() {
        return ReclaimOutcome::NotFound;
    }
    let holders = dedup_holders(
        matches
            .iter()
            .map(|matched| PortHolder {
                process_id: matched.process_id,
                process_name: matched
                    .process_name
                    .clone()
                    .unwrap_or_else(|| format!("PID {}", matched.process_id)),
            })
            .collect(),
    );
    let names: Vec<Option<&str>> = matches
        .iter()
        .map(|matched| matched.process_name.as_deref())
        .collect();
    if should_skip_reclaim(&names) {
        return ReclaimOutcome::SkippedProtected(holders);
    }
    let mut all_closed = true;
    for matched in &matches {
        let Some(Some(process_handle)) = processes.get(&matched.process_id) else {
            all_closed = false;
            continue;
        };
        if !close_remote_handle(process_handle.raw(), matched.remote_handle) {
            all_closed = false;
        }
    }
    if all_closed {
        ReclaimOutcome::Reclaimed(holders)
    } else {
        ReclaimOutcome::Failed(holders)
    }
}

fn open_nul_device() -> Option<File> {
    File::open("NUL").ok()
}

fn query_extended_handles() -> Option<Vec<usize>> {
    let mut words = INITIAL_HANDLE_BUFFER_WORDS;
    for _ in 0..MAX_HANDLE_QUERY_RETRIES {
        let mut buffer = vec![0usize; words];
        let Ok(byte_len) = u32::try_from(buffer.len() * std::mem::size_of::<usize>()) else {
            return None;
        };
        let mut needed: u32 = 0;
        // SAFETY: buffer is writable and pointer-aligned for byte_len bytes; needed is a writable u32.
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_EXTENDED_HANDLE_INFORMATION,
                buffer.as_mut_ptr().cast(),
                byte_len,
                &raw mut needed,
            )
        };
        if status == 0 {
            return Some(buffer);
        }
        if status != STATUS_INFO_LENGTH_MISMATCH {
            return None;
        }
        let needed_words = usize::try_from(needed)
            .unwrap_or(0)
            .div_ceil(std::mem::size_of::<usize>())
            .saturating_add(4096);
        let next_words = (words.saturating_mul(2))
            .max(needed_words)
            .min(MAX_HANDLE_BUFFER_WORDS);
        if next_words == words {
            return None;
        }
        words = next_words;
    }
    None
}

fn handle_entries(buffer: &[usize]) -> &[SystemHandleTableEntryInfoEx] {
    if buffer.len() < 2 {
        return &[];
    }
    let reported = buffer[0];
    let entry_size = std::mem::size_of::<SystemHandleTableEntryInfoEx>();
    let available_bytes = (buffer.len() - 2) * std::mem::size_of::<usize>();
    let max_entries = available_bytes / entry_size;
    let count = reported.min(max_entries);
    if count == 0 {
        return &[];
    }
    // SAFETY: buffer has pointer alignment matching SystemHandleTableEntryInfoEx and holds at least count entries after the 2-usize header.
    unsafe {
        let first = buffer
            .as_ptr()
            .add(2)
            .cast::<SystemHandleTableEntryInfoEx>();
        std::slice::from_raw_parts(first, count)
    }
}

fn scan_device_handles(
    target_device: &[u16],
    scope: ScanScope,
) -> (Vec<MatchedHandle>, HashMap<u32, Option<OwnedHandle>>) {
    let mut matches = Vec::new();
    let mut processes: HashMap<u32, Option<OwnedHandle>> = HashMap::new();
    let Some(nul_handle) = open_nul_device() else {
        return (matches, processes);
    };
    let Some(buffer) = query_extended_handles() else {
        return (matches, processes);
    };
    // SAFETY: GetCurrentProcessId has no preconditions and returns the calling process ID.
    let current_pid = unsafe { GetCurrentProcessId() };
    let current_pid_usize = usize::try_from(current_pid).expect("Windows PIDs fit into usize");
    let nul_raw = nul_handle.as_raw_handle().addr();
    let entries = handle_entries(&buffer);
    let Some(file_type_index) = entries
        .iter()
        .find(|entry| entry.unique_process_id == current_pid_usize && entry.handle_value == nul_raw)
        .map(|entry| entry.object_type_index)
    else {
        return (matches, processes);
    };
    drop(nul_handle);

    // SAFETY: GetCurrentProcess returns a valid pseudo-handle for this process.
    let current_process = unsafe { GetCurrentProcess() };
    let mut names: HashMap<u32, Option<String>> = HashMap::new();
    let mut worker = NameQueryWorker::new();

    for entry in entries {
        if entry.object_type_index != file_type_index {
            continue;
        }
        let Ok(process_id) = u32::try_from(entry.unique_process_id) else {
            continue;
        };
        if !pid_in_scope(process_id, current_pid, scope) {
            continue;
        }
        if entry.handle_value == nul_raw && process_id == current_pid {
            continue;
        }
        let process_entry = processes
            .entry(process_id)
            .or_insert_with(|| open_process_for_inspection(process_id));
        let Some(process_handle) = process_entry.as_ref() else {
            continue;
        };
        let Some(duplicated) =
            duplicate_for_inspection(process_handle.raw(), entry.handle_value, current_process)
        else {
            continue;
        };
        // SAFETY: duplicated owns a valid handle in this process.
        if unsafe { GetFileType(duplicated.raw()) } != FILE_TYPE_CHAR {
            continue;
        }
        let Some(device_name) = worker.query(duplicated) else {
            continue;
        };
        if wide_eq_ignore_ascii_case(&device_name, target_device) {
            let process_name = names
                .entry(process_id)
                .or_insert_with(|| query_process_name(process_handle.raw()))
                .clone();
            matches.push(MatchedHandle {
                process_id,
                process_name,
                remote_handle: entry.handle_value,
            });
        }
    }

    (matches, processes)
}

fn pid_in_scope(process_id: u32, current_pid: u32, scope: ScanScope) -> bool {
    match scope {
        ScanScope::OtherProcesses => process_id > 4 && process_id != current_pid,
        #[cfg(test)]
        ScanScope::CurrentProcessOnly => process_id == current_pid,
    }
}

fn open_process_for_inspection(process_id: u32) -> Option<OwnedHandle> {
    // SAFETY: OpenProcess returns null on denial/failure and a valid handle on success.
    let handle = unsafe {
        OpenProcess(
            PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            process_id,
        )
    };
    OwnedHandle::from_raw(handle)
}

fn duplicate_for_inspection(
    source_process: HANDLE,
    source_handle_value: usize,
    current_process: HANDLE,
) -> Option<OwnedHandle> {
    let mut duplicated: HANDLE = null_mut();
    let source_handle = std::ptr::without_provenance_mut::<c_void>(source_handle_value);
    // SAFETY: source_process and current_process are valid handles; duplicated is a writable output pointer.
    let ok = unsafe {
        DuplicateHandle(
            source_process,
            source_handle,
            current_process,
            &raw mut duplicated,
            0,
            0,
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    OwnedHandle::from_raw(duplicated)
}

fn close_remote_handle(source_process: HANDLE, source_handle_value: usize) -> bool {
    let source_handle = std::ptr::without_provenance_mut::<c_void>(source_handle_value);
    // SAFETY: source_process is opened with PROCESS_DUP_HANDLE and DUPLICATE_CLOSE_SOURCE accepts null target pointers.
    unsafe {
        DuplicateHandle(
            source_process,
            source_handle,
            null_mut(),
            null_mut(),
            0,
            0,
            DUPLICATE_CLOSE_SOURCE,
        ) != 0
    }
}

fn query_object_name_wide(handle: HANDLE) -> Option<Vec<u16>> {
    let mut buffer = vec![0usize; NAME_QUERY_BUFFER_WORDS];
    let byte_len = u32::try_from(buffer.len() * std::mem::size_of::<usize>()).ok()?;
    let mut returned: u32 = 0;
    // SAFETY: handle is valid in this process; buffer is pointer-aligned and writable for byte_len bytes.
    let status = unsafe {
        NtQueryObject(
            handle,
            OBJECT_NAME_INFORMATION,
            buffer.as_mut_ptr().cast(),
            byte_len,
            &raw mut returned,
        )
    };
    if status != 0 {
        return None;
    }
    if buffer.len() * std::mem::size_of::<usize>() < std::mem::size_of::<UnicodeString>() {
        return None;
    }
    // SAFETY: buffer is aligned for UnicodeString and large enough to hold the header struct.
    let name = unsafe { *buffer.as_ptr().cast::<UnicodeString>() };
    let text_bytes = usize::from(name.length);
    if text_bytes == 0 || !text_bytes.is_multiple_of(2) || name.buffer.is_null() {
        return None;
    }
    let buffer_bytes = buffer.len() * std::mem::size_of::<usize>();
    let start_addr = buffer.as_ptr().addr();
    let text_addr = name.buffer.addr();
    let byte_offset = text_addr.checked_sub(start_addr)?;
    if byte_offset.checked_add(text_bytes)? > buffer_bytes
        || !byte_offset.is_multiple_of(std::mem::align_of::<u16>())
    {
        return None;
    }
    // SAFETY: byte_offset and text_bytes are even and within buffer, whose usize alignment satisfies u16.
    let units = unsafe {
        let start = buffer.as_ptr().cast::<u16>().add(byte_offset / 2);
        std::slice::from_raw_parts(start, text_bytes / 2)
    };
    Some(units.to_vec())
}

fn query_process_name(process_handle: HANDLE) -> Option<String> {
    let mut capacity: usize = 512;
    while capacity <= 32_768 {
        let mut buffer = vec![0u16; capacity];
        let mut length = u32::try_from(buffer.len()).ok()?;
        // SAFETY: process_handle has PROCESS_QUERY_LIMITED_INFORMATION and buffer is writable for length u16 units.
        let ok = unsafe {
            QueryFullProcessImageNameW(process_handle, 0, buffer.as_mut_ptr(), &raw mut length)
        };
        if ok != 0 {
            if length == 0 {
                return None;
            }
            let used = usize::try_from(length).ok()?.min(buffer.len());
            let raw_path = String::from_utf16_lossy(&buffer[..used]);
            let name = display_process_name(&raw_path);
            return (!name.is_empty()).then_some(name);
        }
        // SAFETY: GetLastError has no preconditions and reads this thread's last Win32 error code.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        capacity *= 2;
    }
    None
}

fn wide_eq_ignore_ascii_case(left: &[u16], right: &[u16]) -> bool {
    let fold = |unit: u16| match u8::try_from(unit) {
        Ok(byte) => u16::from(byte.to_ascii_lowercase()),
        Err(_) => unit,
    };
    left.len() == right.len()
        && left
            .iter()
            .copied()
            .map(fold)
            .eq(right.iter().copied().map(fold))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dos_device_name_strips_win32_device_prefixes() {
        assert_eq!(normalize_dos_device_name("COM5"), "COM5");
        assert_eq!(normalize_dos_device_name(r"\\.\COM12"), "COM12");
        assert_eq!(normalize_dos_device_name(r"\\?\COM9"), "COM9");
        assert_eq!(normalize_dos_device_name("  COM3 "), "COM3");
    }

    #[test]
    fn serial_port_exists_distinguishes_real_and_missing_dos_devices() {
        assert!(serial_port_exists("NUL"));
        assert!(!serial_port_exists("NO_SUCH_HEARTWIRE_PORT_999"));
        assert!(!serial_port_exists(""));
    }

    #[test]
    fn handle_entries_guards_against_short_or_oversized_counts() {
        assert_eq!(handle_entries(&[]).len(), 0);
        assert_eq!(handle_entries(&[10]).len(), 0);
        let short = vec![999_999usize, 0, 0, 0, 0];
        assert_eq!(handle_entries(&short).len(), 0);
    }

    #[test]
    fn finds_and_closes_a_character_device_handle_against_windows() {
        use std::os::windows::io::IntoRawHandle;

        let target = resolve_nt_device_name_wide("NUL").expect("NUL resolves to an NT device");
        let probe = open_nul_device().expect("opening NUL succeeds");
        let probe_raw = probe.as_raw_handle();
        let probe_addr = probe_raw.addr();

        let (matches, processes) = scan_device_handles(&target, ScanScope::CurrentProcessOnly);
        let found = matches
            .iter()
            .find(|matched| matched.remote_handle == probe_addr)
            .expect("the opened NUL handle is discovered by the scanner");
        assert!(
            found
                .process_name
                .as_deref()
                .is_some_and(|name| !name.is_empty())
        );

        let detached = probe.into_raw_handle();
        let process_handle = processes
            .get(&found.process_id)
            .and_then(Option::as_ref)
            .expect("process handle was cached for the matched PID");
        assert!(close_remote_handle(process_handle.raw(), probe_addr));
        // SAFETY: querying file type on a closed handle safely returns FILE_TYPE_UNKNOWN without UB.
        assert_eq!(unsafe { GetFileType(detached) }, 0);
    }
}
