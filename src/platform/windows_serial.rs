use std::collections::HashMap;
use std::fs::File;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType, QueryDosDeviceW};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};

use super::serial_port::{PortHolder, ReclaimOutcome, dedup_holders, should_skip_reclaim};
use super::windows::wide;
use super::windows_handles::{
    NameQueryWorker, OwnedHandle, close_remote_handle, duplicate_for_inspection, handle_entries,
    open_process_for_inspection, query_extended_handles, query_process_name,
};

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
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle for this process.
    let current_process = unsafe { GetCurrentProcess() };
    let mut worker = NameQueryWorker::new();
    let mut all_closed = true;
    for matched in &matches {
        let Some(Some(process_handle)) = processes.get(&matched.process_id) else {
            all_closed = false;
            continue;
        };
        if !verify_and_close_remote_handle(
            process_handle.raw(),
            matched.remote_handle,
            current_process,
            &target_device,
            &mut worker,
        ) {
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
        if matches_target_device(
            process_handle.raw(),
            entry.handle_value,
            current_process,
            target_device,
            &mut worker,
        ) {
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

fn matches_target_device(
    source_process: HANDLE,
    source_handle_value: usize,
    current_process: HANDLE,
    target_device: &[u16],
    worker: &mut NameQueryWorker,
) -> bool {
    let Some(duplicated) =
        duplicate_for_inspection(source_process, source_handle_value, current_process)
    else {
        return false;
    };
    // SAFETY: duplicated owns a valid handle in this process.
    if unsafe { GetFileType(duplicated.raw()) } != FILE_TYPE_CHAR {
        return false;
    }
    let Some(device_name) = worker.query(duplicated) else {
        return false;
    };
    wide_eq_ignore_ascii_case(&device_name, target_device)
}

fn verify_and_close_remote_handle(
    source_process: HANDLE,
    source_handle_value: usize,
    current_process: HANDLE,
    target_device: &[u16],
    worker: &mut NameQueryWorker,
) -> bool {
    matches_target_device(
        source_process,
        source_handle_value,
        current_process,
        target_device,
        worker,
    ) && close_remote_handle(source_process, source_handle_value)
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

    #[test]
    fn verify_and_close_refuses_mismatched_target_device() {
        use std::os::windows::io::IntoRawHandle;

        let nul_target = resolve_nt_device_name_wide("NUL").expect("NUL resolves to an NT device");
        let wrong_target = wide(r"\Device\HeartwireWrongDevice");
        let probe = open_nul_device().expect("opening NUL succeeds");
        let probe_addr = probe.as_raw_handle().addr();
        // SAFETY: GetCurrentProcess returns a valid pseudo-handle for this process.
        let current_process = unsafe { GetCurrentProcess() };
        let mut worker = NameQueryWorker::new();

        assert!(!verify_and_close_remote_handle(
            current_process,
            probe_addr,
            current_process,
            &wrong_target,
            &mut worker,
        ));
        // SAFETY: probe is still open and owns a valid Win32 handle.
        let file_type = unsafe { GetFileType(probe.as_raw_handle()) };
        assert_eq!(file_type, FILE_TYPE_CHAR);

        let detached = probe.into_raw_handle();
        assert!(verify_and_close_remote_handle(
            current_process,
            probe_addr,
            current_process,
            &nul_target,
            &mut worker,
        ));
        // SAFETY: querying file type on a closed handle safely returns FILE_TYPE_UNKNOWN without UB.
        assert_eq!(unsafe { GetFileType(detached) }, 0);
    }
}
