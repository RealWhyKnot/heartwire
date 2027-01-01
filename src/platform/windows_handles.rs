use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DuplicateHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use super::serial_port::display_process_name;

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
pub(super) struct SystemHandleTableEntryInfoEx {
    pub(super) object: *mut c_void,
    pub(super) unique_process_id: usize,
    pub(super) handle_value: usize,
    pub(super) granted_access: u32,
    pub(super) creator_back_trace_index: u16,
    pub(super) object_type_index: u16,
    pub(super) handle_attributes: u32,
    pub(super) reserved: u32,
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

pub(super) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    pub(super) fn from_raw(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub(super) fn raw(&self) -> HANDLE {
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

pub(super) struct NameQueryWorker {
    request_tx: Option<SyncSender<SendHandle>>,
    response_rx: Option<Receiver<Option<Vec<u16>>>>,
    thread: Option<JoinHandle<()>>,
    timeouts: usize,
}

impl NameQueryWorker {
    pub(super) fn new() -> Self {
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

    pub(super) fn query(&mut self, handle: OwnedHandle) -> Option<Vec<u16>> {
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

pub(super) fn query_extended_handles() -> Option<Vec<usize>> {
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

pub(super) fn handle_entries(buffer: &[usize]) -> &[SystemHandleTableEntryInfoEx] {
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

pub(super) fn open_process_for_inspection(process_id: u32) -> Option<OwnedHandle> {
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

pub(super) fn duplicate_for_inspection(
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

pub(super) fn close_remote_handle(source_process: HANDLE, source_handle_value: usize) -> bool {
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

pub(super) fn query_process_name(process_handle: HANDLE) -> Option<String> {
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
