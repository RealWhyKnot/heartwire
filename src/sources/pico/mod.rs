mod firmware;
mod lines;
mod link;
mod watch;

use std::time::Duration;

use serialport::{SerialPort, SerialPortInfo, SerialPortType};

use super::Context;
use crate::config::PortReclaim;
use crate::platform;
#[cfg(any(windows, test))]
use crate::platform::serial_port::ReclaimOutcome;
use crate::platform::serial_port::{PortHolder, format_holders};

pub(crate) use firmware::{FIRMWARE_MAIN, install, write_file_script};
pub(crate) use lines::{LineBuffer, PicoLine, note_text, parse_pico_line};
pub(crate) use watch::PortWatch;

pub(crate) const RP2_VID: u16 = 0x2E8A;

pub(crate) const MICROPYTHON_PID: u16 = 0x0005;

const BAUD: u32 = 115_200;

const RETRY: Duration = Duration::from_secs(3);

#[cfg(any(windows, test))]
const RECLAIM_RETRY_WAIT: Duration = Duration::from_millis(50);

#[cfg(any(windows, test))]
const RECLAIM_OPEN_ATTEMPTS: usize = 5;

const TIMING: link::Timing = link::Timing {
    quiet: Duration::from_secs(12),
    backlog: Duration::from_millis(300),
};

#[derive(Debug)]
pub(super) struct OpenedPort<Port> {
    pub port: Port,
    pub reclaimed_from: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct OpenFailure {
    pub log: String,
    pub status: String,
}

#[cfg(any(windows, test))]
struct RecoveryOps<OpenFn, ExistsFn, HoldersFn, ReclaimFn, WaitFn> {
    try_open: OpenFn,
    port_exists: ExistsFn,
    find_holders: HoldersFn,
    reclaim: ReclaimFn,
    wait_step: WaitFn,
    reclaim_supported: bool,
}

pub(crate) fn pick(ports: &[SerialPortInfo]) -> Option<String> {
    let usb = |info: &&SerialPortInfo| match &info.port_type {
        SerialPortType::UsbPort(usb_info) => Some((usb_info.vid, usb_info.pid)),
        _ => None,
    };
    ports
        .iter()
        .find(|info| usb(info) == Some((RP2_VID, MICROPYTHON_PID)))
        .or_else(|| {
            ports
                .iter()
                .find(|info| usb(info).is_some_and(|(vid, _)| vid == RP2_VID))
        })
        .map(|info| info.port_name.clone())
}

pub(crate) fn find_port() -> Option<String> {
    pick(&serialport::available_ports().ok()?)
}

pub(crate) fn run(ctx: &Context, reclaim: PortReclaim) {
    let mut watch = PortWatch::default();
    while !ctx.stopped() {
        if let Some(port) = watch.find() {
            session(ctx, &port, reclaim);
            watch.forget();
        } else {
            ctx.status("Waiting for a Pico");
            ctx.sleep(RETRY);
        }
    }
}

pub(super) fn open(port: &str) -> serialport::Result<Box<dyn SerialPort>> {
    let mut serial = serialport::new(port, BAUD)
        .timeout(Duration::from_secs(1))
        .open()?;
    serial.write_data_terminal_ready(true)?;
    Ok(serial)
}

#[cfg(windows)]
pub(super) fn open_port(
    port: &str,
    reclaim: PortReclaim,
    wait_step: impl FnMut(Duration) -> bool,
) -> Result<OpenedPort<Box<dyn SerialPort>>, OpenFailure> {
    let mut ops = RecoveryOps {
        try_open: || open(port),
        port_exists: || platform::serial_port_exists(port),
        find_holders: || platform::find_port_holders(port),
        reclaim: || platform::reclaim_port_holders(port),
        wait_step,
        reclaim_supported: platform::serial_port::RECLAIM_SUPPORTED,
    };
    open_with_recovery(port, reclaim, &mut ops)
}

#[cfg(not(windows))]
pub(super) fn open_port(
    port: &str,
    _reclaim: PortReclaim,
    _wait_step: impl FnMut(Duration) -> bool,
) -> Result<OpenedPort<Box<dyn SerialPort>>, OpenFailure> {
    open_without_reclaim(
        port,
        || open(port),
        || platform::serial_port_exists(port),
        || platform::find_port_holders(port),
    )
}

#[cfg(any(not(windows), test))]
fn open_without_reclaim<Port>(
    port: &str,
    mut try_open: impl FnMut() -> serialport::Result<Port>,
    mut port_exists: impl FnMut() -> bool,
    mut find_holders: impl FnMut() -> Vec<PortHolder>,
) -> Result<OpenedPort<Port>, OpenFailure> {
    let initial_error = match try_open() {
        Ok(serial) => {
            return Ok(OpenedPort {
                port: serial,
                reclaimed_from: None,
            });
        }
        Err(error) => error,
    };
    if !port_exists() {
        return Err(missing_failure(port, &initial_error));
    }
    if !is_busy_open_error(&initial_error) {
        return Err(other_open_failure(port, &initial_error));
    }
    Err(report_busy_holders(
        port,
        &initial_error,
        &mut port_exists,
        &mut find_holders,
    ))
}

#[cfg(any(windows, test))]
fn open_with_recovery<Port, OpenFn, ExistsFn, HoldersFn, ReclaimFn, WaitFn>(
    port: &str,
    reclaim: PortReclaim,
    ops: &mut RecoveryOps<OpenFn, ExistsFn, HoldersFn, ReclaimFn, WaitFn>,
) -> Result<OpenedPort<Port>, OpenFailure>
where
    OpenFn: FnMut() -> serialport::Result<Port>,
    ExistsFn: FnMut() -> bool,
    HoldersFn: FnMut() -> Vec<PortHolder>,
    ReclaimFn: FnMut() -> ReclaimOutcome,
    WaitFn: FnMut(Duration) -> bool,
{
    let initial_error = match (ops.try_open)() {
        Ok(serial) => {
            return Ok(OpenedPort {
                port: serial,
                reclaimed_from: None,
            });
        }
        Err(error) => error,
    };
    if !(ops.port_exists)() {
        return Err(missing_failure(port, &initial_error));
    }
    if !is_busy_open_error(&initial_error) {
        return Err(other_open_failure(port, &initial_error));
    }
    if reclaim == PortReclaim::Enabled && ops.reclaim_supported {
        return reclaim_and_open(port, &initial_error, ops);
    }
    Err(report_busy_holders(
        port,
        &initial_error,
        &mut ops.port_exists,
        &mut ops.find_holders,
    ))
}

fn report_busy_holders(
    port: &str,
    initial_error: &serialport::Error,
    port_exists: &mut impl FnMut() -> bool,
    find_holders: &mut impl FnMut() -> Vec<PortHolder>,
) -> OpenFailure {
    let holders = find_holders();
    if holders.is_empty() {
        if !port_exists() {
            return missing_failure(port, initial_error);
        }
        return OpenFailure {
            log: format!("pico open {port}: {initial_error}"),
            status: format!("{port} is in use by another program"),
        };
    }
    let names = format_holders(&holders);
    OpenFailure {
        log: format!("pico {port} is in use by {names}"),
        status: busy_status(port, &names),
    }
}

#[cfg(any(windows, test))]
fn reclaim_and_open<Port, OpenFn, ExistsFn, HoldersFn, ReclaimFn, WaitFn>(
    port: &str,
    initial_error: &serialport::Error,
    ops: &mut RecoveryOps<OpenFn, ExistsFn, HoldersFn, ReclaimFn, WaitFn>,
) -> Result<OpenedPort<Port>, OpenFailure>
where
    OpenFn: FnMut() -> serialport::Result<Port>,
    ExistsFn: FnMut() -> bool,
    HoldersFn: FnMut() -> Vec<PortHolder>,
    ReclaimFn: FnMut() -> ReclaimOutcome,
    WaitFn: FnMut(Duration) -> bool,
{
    match (ops.reclaim)() {
        ReclaimOutcome::Reclaimed(holders) => {
            let names = format_holders(&holders);
            let mut last_error = None;
            for attempt in 0..RECLAIM_OPEN_ATTEMPTS {
                match (ops.try_open)() {
                    Ok(serial) => {
                        return Ok(OpenedPort {
                            port: serial,
                            reclaimed_from: Some(names),
                        });
                    }
                    Err(error) => {
                        let busy = is_busy_open_error(&error);
                        last_error = Some(error);
                        if !busy {
                            break;
                        }
                        if attempt + 1 < RECLAIM_OPEN_ATTEMPTS
                            && !(ops.wait_step)(RECLAIM_RETRY_WAIT)
                        {
                            break;
                        }
                    }
                }
            }
            let error = last_error.as_ref().unwrap_or(initial_error);
            if !(ops.port_exists)() {
                return Err(missing_failure(port, error));
            }
            if !is_busy_open_error(error) {
                return Err(other_open_failure(port, error));
            }
            Err(OpenFailure {
                log: format!("pico open {port}: {error}"),
                status: busy_status(port, &names),
            })
        }
        ReclaimOutcome::SkippedProtected(holders) => {
            let names = format_holders(&holders);
            Err(OpenFailure {
                log: format!("pico {port} is in use by {names} (kept open)"),
                status: busy_status(port, &names),
            })
        }
        ReclaimOutcome::Failed(holders) => {
            if let Ok(serial) = (ops.try_open)() {
                return Ok(OpenedPort {
                    port: serial,
                    reclaimed_from: None,
                });
            }
            if !(ops.port_exists)() {
                return Err(missing_failure(port, initial_error));
            }
            let names = format_holders(&holders);
            Err(OpenFailure {
                log: format!("pico {port} is in use by {names} (reclaim failed)"),
                status: busy_status(port, &names),
            })
        }
        ReclaimOutcome::NotFound => {
            if let Ok(serial) = (ops.try_open)() {
                return Ok(OpenedPort {
                    port: serial,
                    reclaimed_from: None,
                });
            }
            if !(ops.port_exists)() {
                return Err(missing_failure(port, initial_error));
            }
            Err(OpenFailure {
                log: format!("pico open {port}: {initial_error}"),
                status: format!("{port} is in use by another program"),
            })
        }
    }
}

fn is_busy_open_error(error: &serialport::Error) -> bool {
    error.kind() == serialport::ErrorKind::NoDevice
}

fn other_open_failure(port: &str, error: &serialport::Error) -> OpenFailure {
    OpenFailure {
        log: format!("pico open {port}: {error}"),
        status: format!("{port}: {error}"),
    }
}

fn missing_failure(port: &str, error: &serialport::Error) -> OpenFailure {
    OpenFailure {
        log: format!("pico open {port}: {error}"),
        status: "Pico unplugged, waiting".into(),
    }
}

fn busy_status(port: &str, holder_names: &str) -> String {
    if holder_names.is_empty() {
        format!("{port} is in use by another program")
    } else {
        format!("{port} is in use by {holder_names}")
    }
}

pub(crate) fn session(ctx: &Context, port: &str, reclaim: PortReclaim) {
    let opened = match open_port(port, reclaim, |delay| {
        ctx.sleep(delay);
        !ctx.stopped()
    }) {
        Ok(opened) => opened,
        Err(failure) => {
            let _ = crate::log::write_changed(&failure.log);
            ctx.status(failure.status);
            ctx.sleep(RETRY);
            return;
        }
    };
    if let Some(names) = opened.reclaimed_from {
        let _ = crate::log::write_changed(&format!("pico reclaimed {port} from {names}"));
    }
    let mut serial = opened.port;
    let _ = crate::log::write_changed(&format!("pico opened {port}"));
    ctx.status(format!("Pico on {port}"));
    if let Err(error) = link::pump(ctx, port, &mut *serial, TIMING) {
        tracing::warn!(error = %error, port = %port, "pico {port} lost: {error}");
        ctx.status("Pico unplugged, waiting");
        ctx.sleep(RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serialport::UsbPortInfo;
    use std::cell::Cell;

    fn usb(name: &str, vid: u16, pid: u16) -> SerialPortInfo {
        SerialPortInfo {
            port_name: name.into(),
            port_type: SerialPortType::UsbPort(UsbPortInfo {
                vid,
                pid,
                serial_number: None,
                manufacturer: None,
                product: None,
            }),
        }
    }

    fn denied() -> serialport::Error {
        serialport::Error::new(serialport::ErrorKind::NoDevice, "Access is denied.")
    }

    fn holder(process_id: u32, process_name: &str) -> PortHolder {
        PortHolder {
            process_id,
            process_name: process_name.into(),
        }
    }

    #[test]
    fn prefers_a_micropython_board() {
        let ports = vec![
            usb("COM3", 0x1234, 0x0001),
            usb("COM4", RP2_VID, 0x000a),
            usb("COM5", RP2_VID, MICROPYTHON_PID),
        ];
        assert_eq!(pick(&ports).as_deref(), Some("COM5"));
        assert_eq!(pick(&ports[..2]).as_deref(), Some("COM4"));
        assert_eq!(pick(&ports[..1]), None);
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn unplugged_port_is_reported_as_unplugged_not_busy() {
        let reclaim_calls = Cell::new(0);
        let holder_calls = Cell::new(0);
        let mut ops = RecoveryOps {
            try_open: || Err::<(), _>(denied()),
            port_exists: || false,
            find_holders: || {
                holder_calls.set(holder_calls.get() + 1);
                Vec::new()
            },
            reclaim: || {
                reclaim_calls.set(reclaim_calls.get() + 1);
                ReclaimOutcome::NotFound
            },
            wait_step: |_| true,
            reclaim_supported: true,
        };
        let failure = open_with_recovery("COM5", PortReclaim::Enabled, &mut ops).unwrap_err();
        assert_eq!(failure.status, "Pico unplugged, waiting");
        assert_eq!(reclaim_calls.get(), 0);
        assert_eq!(holder_calls.get(), 0);
    }

    #[test]
    fn reclaim_enabled_closes_holder_and_retries_until_open_succeeds() {
        let open_attempts = Cell::new(0);
        let wait_calls = Cell::new(0);
        let mut ops = RecoveryOps {
            try_open: || {
                let count = open_attempts.get() + 1;
                open_attempts.set(count);
                if count >= 3 {
                    Ok("serial")
                } else {
                    Err(denied())
                }
            },
            port_exists: || true,
            find_holders: Vec::new,
            reclaim: || ReclaimOutcome::Reclaimed(vec![holder(101, "PeripheralHub.exe")]),
            wait_step: |_| {
                wait_calls.set(wait_calls.get() + 1);
                true
            },
            reclaim_supported: true,
        };
        let opened = open_with_recovery("COM5", PortReclaim::Enabled, &mut ops)
            .expect("port opens after reclaim");
        assert_eq!(opened.port, "serial");
        assert_eq!(opened.reclaimed_from.as_deref(), Some("PeripheralHub"));
        assert_eq!(open_attempts.get(), 3);
        assert_eq!(wait_calls.get(), 1);
    }

    #[test]
    fn protected_tool_is_never_reclaimed_and_its_name_is_shown() {
        let mut ops = RecoveryOps {
            try_open: || Err::<(), _>(denied()),
            port_exists: || true,
            find_holders: Vec::new,
            reclaim: || ReclaimOutcome::SkippedProtected(vec![holder(202, "thonny.exe")]),
            wait_step: |_| true,
            reclaim_supported: true,
        };
        let failure = open_with_recovery("COM5", PortReclaim::Enabled, &mut ops).unwrap_err();
        assert_eq!(failure.status, "COM5 is in use by thonny");
        assert!(failure.log.contains("kept open"));
    }

    #[test]
    fn reclaim_disabled_reports_holder_without_reclaiming() {
        let reclaim_calls = Cell::new(0);
        let mut ops = RecoveryOps {
            try_open: || Err::<(), _>(denied()),
            port_exists: || true,
            find_holders: || vec![holder(303, "SerialScanner.exe")],
            reclaim: || {
                reclaim_calls.set(reclaim_calls.get() + 1);
                ReclaimOutcome::NotFound
            },
            wait_step: |_| true,
            reclaim_supported: true,
        };
        let failure = open_with_recovery("COM5", PortReclaim::Disabled, &mut ops).unwrap_err();
        assert_eq!(failure.status, "COM5 is in use by SerialScanner");
        assert_eq!(reclaim_calls.get(), 0);
    }

    #[test]
    fn transient_lock_that_clears_during_scan_opens_on_second_attempt() {
        let open_attempts = Cell::new(0);
        let mut ops = RecoveryOps {
            try_open: || {
                let count = open_attempts.get() + 1;
                open_attempts.set(count);
                if count == 2 {
                    Ok("serial")
                } else {
                    Err(denied())
                }
            },
            port_exists: || true,
            find_holders: Vec::new,
            reclaim: || ReclaimOutcome::NotFound,
            wait_step: |_| true,
            reclaim_supported: true,
        };
        let opened = open_with_recovery("COM5", PortReclaim::Enabled, &mut ops)
            .expect("second open succeeds once lock clears");
        assert_eq!(opened.reclaimed_from, None);
        assert_eq!(open_attempts.get(), 2);
    }

    #[test]
    fn stop_signal_cancels_post_reclaim_retry_loop() {
        let open_attempts = Cell::new(0);
        let mut ops = RecoveryOps {
            try_open: || {
                open_attempts.set(open_attempts.get() + 1);
                Err::<(), _>(denied())
            },
            port_exists: || true,
            find_holders: Vec::new,
            reclaim: || ReclaimOutcome::Reclaimed(vec![holder(404, "BusyApp.exe")]),
            wait_step: |_| false,
            reclaim_supported: true,
        };
        let failure = open_with_recovery("COM5", PortReclaim::Enabled, &mut ops).unwrap_err();
        assert_eq!(open_attempts.get(), 2);
        assert_eq!(failure.status, "COM5 is in use by BusyApp");
    }

    #[test]
    fn failed_reclaim_opens_immediately_if_holder_already_released_port() {
        let open_attempts = Cell::new(0);
        let mut ops = RecoveryOps {
            try_open: || {
                let count = open_attempts.get() + 1;
                open_attempts.set(count);
                if count == 2 {
                    Ok("serial")
                } else {
                    Err(denied())
                }
            },
            port_exists: || true,
            find_holders: Vec::new,
            reclaim: || ReclaimOutcome::Failed(vec![holder(505, "TransientApp.exe")]),
            wait_step: |_| true,
            reclaim_supported: true,
        };
        let opened = open_with_recovery("COM5", PortReclaim::Enabled, &mut ops)
            .expect("port opens when holder closed right before reclaim");
        assert_eq!(opened.port, "serial");
        assert_eq!(opened.reclaimed_from, None);
    }

    #[test]
    fn non_busy_open_errors_are_not_mislabeled_as_in_use() {
        let reclaim_calls = Cell::new(0);
        let holder_calls = Cell::new(0);
        let mut ops = RecoveryOps {
            try_open: || {
                Err::<(), _>(serialport::Error::new(
                    serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied),
                    "Permission denied",
                ))
            },
            port_exists: || true,
            find_holders: || {
                holder_calls.set(holder_calls.get() + 1);
                Vec::new()
            },
            reclaim: || {
                reclaim_calls.set(reclaim_calls.get() + 1);
                ReclaimOutcome::NotFound
            },
            wait_step: |_| true,
            reclaim_supported: true,
        };
        let failure =
            open_with_recovery("/dev/ttyACM0", PortReclaim::Enabled, &mut ops).unwrap_err();
        assert_eq!(failure.status, "/dev/ttyACM0: Permission denied");
        assert_eq!(reclaim_calls.get(), 0);
        assert_eq!(holder_calls.get(), 0);
    }

    #[test]
    fn non_windows_open_path_reports_holder_and_preserves_permission_denied() {
        let busy = open_without_reclaim(
            "/dev/ttyACM0",
            || Err::<(), _>(denied()),
            || true,
            || vec![holder(606, "minicom")],
        )
        .unwrap_err();
        assert_eq!(busy.status, "/dev/ttyACM0 is in use by minicom");

        let denied_perm = open_without_reclaim(
            "/dev/ttyACM0",
            || {
                Err::<(), _>(serialport::Error::new(
                    serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied),
                    "Permission denied",
                ))
            },
            || true,
            Vec::new,
        )
        .unwrap_err();
        assert_eq!(denied_perm.status, "/dev/ttyACM0: Permission denied");
    }
}
