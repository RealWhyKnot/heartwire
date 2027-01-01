use std::fmt::Write as _;

pub(crate) const RECLAIM_SUPPORTED: bool = cfg!(windows);

const MAX_DISPLAY_NAME_CHARS: usize = 64;

#[cfg(any(windows, test))]
const PROTECTED_TOOLS: &[&str] = &[
    "ampy",
    "arduino",
    "arduino-cli",
    "arduino-ide",
    "arduino_debug",
    "avrdude",
    "bossac",
    "coolterm",
    "cu",
    "esptool",
    "grabserial",
    "heartwire",
    "hercules",
    "jlink",
    "kitty",
    "minicom",
    "mobaxterm",
    "mpremote",
    "nrfjprog",
    "openocd",
    "picocom",
    "picotool",
    "pio",
    "platformio",
    "plink",
    "probe-rs",
    "putty",
    "py",
    "pyocd",
    "python",
    "pythonw",
    "realterm",
    "rshell",
    "screen",
    "securecrt",
    "serial-monitor",
    "stm32cubeprogrammer",
    "teraterm",
    "thonny",
    "ttermpro",
    "ttermpro2",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortHolder {
    pub process_id: u32,
    pub process_name: String,
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReclaimOutcome {
    Reclaimed(Vec<PortHolder>),
    SkippedProtected(Vec<PortHolder>),
    NotFound,
    Failed(Vec<PortHolder>),
}

pub(crate) fn display_process_name(raw_name: &str) -> String {
    let base = raw_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(raw_name)
        .trim();
    let stripped = strip_exe_suffix(base);
    let cleaned: String = stripped
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_DISPLAY_NAME_CHARS)
        .collect();
    cleaned.trim().to_owned()
}

#[cfg(any(windows, test))]
pub(crate) fn should_skip_reclaim(process_names: &[Option<&str>]) -> bool {
    process_names.is_empty()
        || process_names
            .iter()
            .any(|name| name.is_none_or(is_protected_process))
}

#[cfg(any(windows, test))]
pub(crate) fn is_protected_process(process_name: &str) -> bool {
    let normalized = display_process_name(process_name).to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    if is_python_binary(&normalized) {
        return true;
    }
    PROTECTED_TOOLS.contains(&normalized.as_str())
}

pub(crate) fn format_holders(holders: &[PortHolder]) -> String {
    let mut names: Vec<String> = Vec::new();
    for holder in holders {
        let name = display_process_name(&holder.process_name);
        let label = if name.is_empty() {
            format!("PID {}", holder.process_id)
        } else {
            name
        };
        if !names
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&label))
        {
            names.push(label);
        }
    }
    let mut out = String::new();
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{name}");
    }
    out
}

#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn dedup_holders(holders: Vec<PortHolder>) -> Vec<PortHolder> {
    let mut unique = Vec::new();
    for holder in holders {
        if !unique
            .iter()
            .any(|existing: &PortHolder| existing.process_id == holder.process_id)
        {
            unique.push(holder);
        }
    }
    unique
}

fn strip_exe_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

#[cfg(any(windows, test))]
fn is_python_binary(normalized: &str) -> bool {
    if let Some(rest) = normalized.strip_prefix("python") {
        let rest = rest.strip_prefix('w').unwrap_or(rest);
        return rest.is_empty()
            || rest
                .chars()
                .all(|character| character.is_ascii_digit() || character == '.');
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_strips_paths_exe_suffix_and_control_characters() {
        assert_eq!(display_process_name(r"C:\Tools\Thonny.exe"), "Thonny");
        assert_eq!(display_process_name("/usr/bin/mpremote"), "mpremote");
        assert_eq!(display_process_name("SerialApp.EXE"), "SerialApp");
        assert_eq!(display_process_name("app\r\nname\t.exe"), "appname");
        assert_eq!(display_process_name(".exe"), ".exe");
    }

    #[test]
    fn display_name_handles_multibyte_utf8_without_panicking() {
        assert_eq!(display_process_name("日本語"), "日本語");
        assert_eq!(display_process_name("café123"), "café123");
        assert_eq!(display_process_name("日本語.exe"), "日本語");
        assert_eq!(display_process_name("café.EXE"), "café");
        assert_eq!(display_process_name("é.exe"), "é");
        for count in 1..=8 {
            let repeated = "日".repeat(count);
            assert_eq!(display_process_name(&repeated), repeated);
            assert_eq!(display_process_name(&format!("{repeated}.exe")), repeated);
        }
    }

    #[test]
    fn reclaim_skips_when_any_holder_name_is_unresolved_or_protected() {
        assert!(should_skip_reclaim(&[]));
        assert!(should_skip_reclaim(&[None]));
        assert!(should_skip_reclaim(&[Some("SerialScanner"), None]));
        assert!(should_skip_reclaim(&[
            Some("SerialScanner"),
            Some("thonny.exe")
        ]));
        assert!(!should_skip_reclaim(&[Some("SerialScanner")]));
    }

    #[test]
    fn display_name_caps_long_process_names() {
        let long = "a".repeat(120);
        assert_eq!(display_process_name(&long).len(), MAX_DISPLAY_NAME_CHARS);
    }

    #[test]
    fn protected_tool_filter_matches_common_serial_and_python_tools() {
        for tool in [
            "thonny.exe",
            "PuTTY.EXE",
            r"C:\Python314\python.exe",
            "python3.12",
            "pythonw.exe",
            "mpremote",
            "arduino-ide.exe",
            "esptool.exe",
            "picotool",
            "heartwire.exe",
        ] {
            assert!(is_protected_process(tool), "{tool} should be protected");
        }
        for app in ["", "serial_scanner.exe", "peripheral_hub", "python_bridge"] {
            assert!(!is_protected_process(app), "{app} should not be protected");
        }
    }

    #[test]
    fn format_holders_deduplicates_names_case_insensitively() {
        let holders = vec![
            PortHolder {
                process_id: 10,
                process_name: "Scanner.exe".into(),
            },
            PortHolder {
                process_id: 11,
                process_name: "scanner.exe".into(),
            },
            PortHolder {
                process_id: 12,
                process_name: "OtherTool.exe".into(),
            },
        ];
        assert_eq!(format_holders(&holders), "Scanner, OtherTool");
    }

    #[test]
    fn format_holders_falls_back_to_pid_when_name_is_empty() {
        let holders = vec![PortHolder {
            process_id: 4242,
            process_name: "\n".into(),
        }];
        assert_eq!(format_holders(&holders), "PID 4242");
    }

    #[test]
    fn dedup_holders_keeps_first_entry_per_pid() {
        let holders = dedup_holders(vec![
            PortHolder {
                process_id: 7,
                process_name: "first".into(),
            },
            PortHolder {
                process_id: 7,
                process_name: "second".into(),
            },
            PortHolder {
                process_id: 8,
                process_name: "third".into(),
            },
        ]);
        assert_eq!(holders.len(), 2);
        assert_eq!(holders[0].process_name, "first");
        assert_eq!(holders[1].process_id, 8);
    }
}
