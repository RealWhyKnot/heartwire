use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from)
}

#[cfg(target_os = "macos")]
fn entry() -> PathBuf {
    home().join("Library/LaunchAgents/dev.whyknot.heartwire.plist")
}

#[cfg(not(target_os = "macos"))]
fn entry() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map_or_else(|| home().join(".config"), PathBuf::from)
        .join("autostart/heartwire.desktop")
}

#[cfg(target_os = "macos")]
fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(target_os = "macos")]
fn render(command: &str) -> String {
    let exe = super::launch_command()
        .map(|c| escape_xml(&c.0.display().to_string()))
        .unwrap_or_default();
    let flag = escape_xml(super::MINIMIZED_FLAG);
    let _ = command;
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>dev.whyknot.heartwire</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{exe}</string>\n    <string>{flag}</string>\n  </array>\n  <key>RunAtLoad</key>\n  <true/>\n</dict>\n</plist>\n",
    )
}

#[cfg(not(target_os = "macos"))]
fn escape_desktop_arg(arg: &str) -> String {
    let mut escaped = String::with_capacity(arg.len() + 2);
    escaped.push('"');
    for ch in arg.chars() {
        match ch {
            '\\' | '"' | '$' | '`' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            '%' => escaped.push_str("%%"),
            _ => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

#[cfg(not(target_os = "macos"))]
fn render(command: &str) -> String {
    let exec = super::launch_command().map_or_else(
        || command.to_owned(),
        |(exe, _)| {
            format!(
                "{} {}",
                escape_desktop_arg(&exe.display().to_string()),
                super::MINIMIZED_FLAG
            )
        },
    );
    format!(
        "[Desktop Entry]\nType=Application\nName=Heartwire\nExec={exec}\nX-GNOME-Autostart-enabled=true\n"
    )
}

pub(crate) fn autostart_value() -> Option<String> {
    let text = std::fs::read_to_string(entry()).ok()?;
    let current = super::launch_command()?.1;
    Some(if text == render(&current) {
        current
    } else {
        text
    })
}

pub(crate) fn set_autostart(command: Option<&str>) -> Result<(), String> {
    let path = entry();
    match command {
        Some(command) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| {
                    format!(
                        "create autostart folder {}: {e}. Check that the folder is writable.",
                        dir.display()
                    )
                })?;
            }
            crate::atomic_fs::write(&path, render(command).as_bytes()).map_err(|e| {
                format!(
                    "write autostart entry {}: {e}. Check that the folder is writable.",
                    path.display()
                )
            })
        }
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!(
                "remove autostart entry {}: {e}. Check that the folder is writable.",
                path.display()
            )),
            _ => Ok(()),
        },
    }
}

pub(crate) fn claim_app_id() {}

pub(crate) fn serial_ports_key() -> Option<Vec<u16>> {
    None
}

pub(crate) fn open_url(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener).arg(url).spawn();
}

pub(crate) fn focus_existing(_title: &str) -> bool {
    false
}

pub(crate) fn serial_port_exists(port: &str) -> bool {
    std::path::Path::new(port).exists()
}

#[cfg(target_os = "linux")]
pub(crate) fn find_port_holders(port: &str) -> Vec<super::serial_port::PortHolder> {
    let Ok(target) = std::fs::canonicalize(port) else {
        return Vec::new();
    };
    let current_pid = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut holders = Vec::new();
    for entry in entries.flatten() {
        let Some(process_id) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if process_id == current_pid {
            continue;
        }
        let proc_dir = entry.path();
        let Ok(descriptors) = std::fs::read_dir(proc_dir.join("fd")) else {
            continue;
        };
        let holds_port = descriptors
            .flatten()
            .any(|descriptor| std::fs::read_link(descriptor.path()).ok().as_ref() == Some(&target));
        if holds_port {
            let raw_name = std::fs::read_to_string(proc_dir.join("comm")).unwrap_or_default();
            let cleaned = super::serial_port::display_process_name(&raw_name);
            let process_name = if cleaned.is_empty() {
                format!("PID {process_id}")
            } else {
                cleaned
            };
            holders.push(super::serial_port::PortHolder {
                process_id,
                process_name,
            });
        }
    }
    super::serial_port::dedup_holders(holders)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn find_port_holders(_port: &str) -> Vec<super::serial_port::PortHolder> {
    Vec::new()
}
