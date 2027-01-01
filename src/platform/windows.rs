use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegDeleteKeyValueW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::Shell::{SetCurrentProcessExplicitAppUserModelID, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "Heartwire";
const APP_ID: &str = "WhyKnot.Heartwire";

pub(super) fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(Some(0)).collect()
}

pub(super) fn autostart_value() -> Option<String> {
    let key = wide(RUN_KEY);
    let name = wide(VALUE);
    let mut bytes: u32 = 0;
    // SAFETY: key and name are terminated UTF-16; bytes is a writable size output.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut bytes,
        )
    };
    if status != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    let mut buf = registry_buffer(bytes);
    // SAFETY: the terminated names and buffer remain live for the requested byte count.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&unit| unit == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn registry_buffer(bytes: u32) -> Vec<u16> {
    vec![
        0;
        usize::try_from(bytes)
            .expect("Windows pointer widths are at least 32 bits")
            .div_ceil(2)
    ]
}

pub(super) fn set_autostart(command: Option<&str>) -> Result<(), String> {
    let key = wide(RUN_KEY);
    let name = wide(VALUE);
    let status = match command {
        Some(command) => {
            let data = wide(command);
            // SAFETY: key, name and the terminated data buffer remain live throughout the call.
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    data.as_ptr().cast(),
                    u32::try_from(data.len() * 2).expect("registry text fits a DWORD byte count"),
                )
            }
        }
        // SAFETY: both registry names are terminated UTF-16 buffers live for the call.
        None => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) },
    };
    if status == ERROR_SUCCESS || (command.is_none() && status == 2) {
        Ok(())
    } else {
        Err(format!("registry error {status}"))
    }
}

fn same_name(exe: &[u16], name: &str) -> bool {
    let end = exe.iter().position(|&unit| unit == 0).unwrap_or(exe.len());
    let lower = |unit: u16| match u8::try_from(unit) {
        Ok(byte) => u16::from(byte.to_ascii_lowercase()),
        Err(_) => unit,
    };
    exe[..end]
        .iter()
        .copied()
        .map(lower)
        .eq(name.encode_utf16().map(lower))
}

pub(crate) fn process_running(name: &str) -> bool {
    // SAFETY: entry has the SDK layout and size; the successful snapshot is closed after enumeration.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = u32::try_from(std::mem::size_of::<PROCESSENTRY32W>())
            .expect("PROCESSENTRY32W has a fixed DWORD size");
        let mut found = false;
        let mut more = Process32FirstW(snapshot, &raw mut entry) != 0;
        while more && !found {
            found = same_name(&entry.szExeFile, name);
            more = Process32NextW(snapshot, &raw mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

pub(crate) fn claim_app_id() {
    let id = wide(APP_ID);
    // SAFETY: id is a terminated UTF-16 buffer live until the function returns.
    unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
}

pub(crate) fn serial_ports_key() -> Option<Vec<u16>> {
    let path = wide(r"HARDWARE\DEVICEMAP\SERIALCOMM");
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: path is terminated UTF-16 and key is a writable handle output.
    let status =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &raw mut key) };
    if status == ERROR_FILE_NOT_FOUND {
        return Some(Vec::new());
    }
    if status != ERROR_SUCCESS {
        return None;
    }
    let mut out = Vec::new();
    let mut name = [0u16; 256];
    let mut data = [0u16; 128];
    let mut index = 0;
    let complete = loop {
        let mut name_len = u32::try_from(name.len()).expect("the name buffer has 256 code units");
        let mut data_len =
            u32::try_from(data.len() * 2).expect("registry text fits a DWORD byte count");
        // SAFETY: key is open and both writable buffers have the supplied capacities.
        let status = unsafe {
            RegEnumValueW(
                key,
                index,
                name.as_mut_ptr(),
                &raw mut name_len,
                std::ptr::null(),
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &raw mut data_len,
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break true;
        }
        if status != ERROR_SUCCESS {
            break false;
        }
        out.extend_from_slice(
            &name[..usize::try_from(name_len).expect("the name length fits the supplied buffer")],
        );
        out.push(0);
        out.extend_from_slice(
            &data[..usize::try_from(data_len).expect("the byte length fits the supplied buffer")
                / 2],
        );
        out.push(0);
        index += 1;
    };
    // SAFETY: key was opened successfully and is not used after this close.
    unsafe { RegCloseKey(key) };
    complete.then_some(out)
}

pub(crate) fn open_url(url: &str) {
    let verb = wide("open");
    let target = wide(url);
    // SAFETY: verb and target are terminated UTF-16; optional pointer arguments are null.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

pub(crate) fn focus_existing(title: &str) -> bool {
    let title = wide(title);
    // SAFETY: title is terminated UTF-16 and the returned nonnull window handle is passed back to Win32.
    unsafe {
        let window = FindWindowW(null(), title.as_ptr());
        if window.is_null() {
            return false;
        }
        ShowWindow(window, SW_RESTORE);
        SetForegroundWindow(window);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_buffers_hold_odd_byte_counts_without_overrunning() {
        for bytes in 0..1024 {
            assert!(registry_buffer(bytes).len() * 2 >= usize::try_from(bytes).unwrap());
        }
    }

    #[test]
    fn process_names_compare_without_case() {
        let mut exe = [0u16; 260];
        for (slot, unit) in exe.iter_mut().zip("VRServer.exe".encode_utf16()) {
            *slot = unit;
        }
        assert!(same_name(&exe, "vrserver.exe"));
        assert!(!same_name(&exe, "vrserver.ex"));
        assert!(!same_name(&exe, "vrserver.exe2"));
        assert!(!same_name(&[0u16; 4], "a"));
    }

    #[test]
    fn this_test_process_is_found() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap();
        assert!(process_running(name));
        assert!(!process_running("no-such-process-heartwire.exe"));
    }

    #[test]
    fn the_app_id_is_claimed() {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::GetCurrentProcessExplicitAppUserModelID;
        claim_app_id();
        let mut id = std::ptr::null_mut();
        // SAFETY: id is a writable output for the allocated application identifier.
        let result = unsafe { GetCurrentProcessExplicitAppUserModelID(&raw mut id) };
        assert_eq!(result, 0);
        // SAFETY: the successful call returned terminated UTF-16 allocated for CoTaskMemFree.
        let text = unsafe {
            let mut len = 0;
            while *id.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(id, len));
            CoTaskMemFree(id.cast());
            text
        };
        assert_eq!(text, APP_ID);
    }
}
