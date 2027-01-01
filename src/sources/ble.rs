use std::future::Future;
use std::time::{Duration, Instant};

use btleplug::api::bleuuid::uuid_from_u16;
use btleplug::api::{BDAddr, Central, CentralEvent, Manager as _, Peripheral as _, ScanFilter};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures::StreamExt;
use uuid::Uuid;

use super::{Context, Device};
use crate::heart_rate;

const HR_SERVICE: Uuid = uuid_from_u16(0x180D);
const HR_MEASUREMENT: Uuid = uuid_from_u16(0x2A37);
const STEP: Duration = Duration::from_secs(1);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const SILENCE_CHECK: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    NoAdapter,
    Stopped,
    Interrupted,
}

pub(crate) fn run(ctx: &Context, wanted: &str, interrupt: &mut dyn FnMut() -> bool) -> Outcome {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::warn!(error = %error, "bluetooth runtime: {error}");
            return Outcome::NoAdapter;
        }
    };
    runtime.block_on(session(ctx, wanted, interrupt))
}

async fn session(ctx: &Context, wanted: &str, interrupt: &mut dyn FnMut() -> bool) -> Outcome {
    let adapter = match Manager::new().await {
        Ok(manager) => match manager.adapters().await {
            Ok(list) => list.into_iter().next(),
            Err(error) => {
                tracing::warn!(error = %error, "bluetooth adapters: {error}");
                None
            }
        },
        Err(error) => {
            tracing::warn!(error = %error, "bluetooth manager: {error}");
            None
        }
    };
    let Some(adapter) = adapter else {
        return Outcome::NoAdapter;
    };
    loop {
        match find(ctx, &adapter, wanted, interrupt).await {
            Ok(Some((peripheral, label))) => stream(ctx, &adapter, peripheral, &label).await,
            Ok(None) if ctx.stopped() => return Outcome::Stopped,
            Ok(None) => return Outcome::Interrupted,
            Err(error) => {
                let _ = crate::log::write_changed(&format!("bluetooth scan: {error}"));
                ctx.status("Bluetooth is off or unavailable");
                if pause(ctx, Duration::from_secs(5)).await {
                    return Outcome::Stopped;
                }
                if interrupt() {
                    return Outcome::Interrupted;
                }
            }
        }
        if ctx.stopped() {
            return Outcome::Stopped;
        }
    }
}

fn identity(address: BDAddr, id: impl std::fmt::Display) -> String {
    if address == BDAddr::default() {
        id.to_string()
    } else {
        address.to_string()
    }
}

pub(crate) fn matches(device: &Device, wanted: &str) -> bool {
    let wanted = wanted.trim();
    wanted.is_empty()
        || device.address.eq_ignore_ascii_case(wanted)
        || device.name.to_lowercase().contains(&wanted.to_lowercase())
}

fn should_include_candidate(device: &Device, has_hr_service: bool, wanted: &str) -> bool {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return has_hr_service;
    }
    has_hr_service
        || device.address.eq_ignore_ascii_case(wanted)
        || (!device.name.is_empty() && matches(device, wanted))
}

async fn find(
    ctx: &Context,
    adapter: &Adapter,
    wanted: &str,
    interrupt: &mut dyn FnMut() -> bool,
) -> btleplug::Result<Option<(Peripheral, String)>> {
    ctx.status("Searching for a heart rate device");
    let filter = if wanted.is_empty() {
        ScanFilter {
            services: vec![HR_SERVICE],
        }
    } else {
        ScanFilter::default()
    };
    adapter.start_scan(filter).await?;
    let mut shown: Vec<Device> = Vec::new();
    let found = loop {
        if pause(ctx, STEP).await || interrupt() {
            break None;
        }
        let mut seen = Vec::new();
        let mut best: Option<(Peripheral, Device, i16)> = None;
        for peripheral in adapter.peripherals().await? {
            let Ok(Some(props)) = peripheral.properties().await else {
                continue;
            };
            let device = Device {
                name: props.local_name.unwrap_or_default(),
                address: identity(props.address, peripheral.id()),
            };
            let has_hr_service = props.services.contains(&HR_SERVICE);
            if !should_include_candidate(&device, has_hr_service, wanted) {
                continue;
            }
            seen.push(device.clone());
            let rssi = props.rssi.unwrap_or(i16::MIN);
            if matches(&device, wanted) && best.as_ref().is_none_or(|entry| rssi > entry.2) {
                best = Some((peripheral, device, rssi));
            }
        }
        seen.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then(left.address.cmp(&right.address))
        });
        if seen != shown {
            ctx.devices(seen.clone());
            shown = seen;
        }
        if let Some((peripheral, device, _)) = best {
            let label = if device.name.is_empty() {
                device.address
            } else {
                device.name
            };
            break Some((peripheral, label));
        }
    };
    let _ = adapter.stop_scan().await;
    Ok(found)
}

async fn stream(ctx: &Context, adapter: &Adapter, peripheral: Peripheral, label: &str) {
    ctx.status(format!("Connecting to {label}"));
    tracing::info!(label = %label, "bluetooth connecting to {label}");
    match subscribe(ctx, &peripheral).await {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            tracing::warn!(error = %error, label = %label, "bluetooth {label}: {error}");
            ctx.status(format!("Could not connect to {label}"));
            let _ = peripheral.disconnect().await;
            pause(ctx, Duration::from_secs(3)).await;
            return;
        }
        None => {
            let _ = peripheral.disconnect().await;
            return;
        }
    }
    let (Ok(mut notes), Ok(mut events)) =
        (peripheral.notifications().await, adapter.events().await)
    else {
        let _ = peripheral.disconnect().await;
        return;
    };
    ctx.status(format!("Bluetooth: {label}"));
    tracing::info!(label = %label, "bluetooth streaming from {label}");
    let id = peripheral.id();
    let mut last = Instant::now();
    let mut no_contact = false;
    loop {
        let check = tokio::time::Instant::from_std(last + SILENCE_CHECK);
        tokio::select! {
            note = notes.next() => match note {
                Some(note) if note.uuid == HR_MEASUREMENT => {
                    last = Instant::now();
                    let Some(measurement) = heart_rate::parse_measurement(&note.value) else {
                        continue;
                    };
                    match heart_rate::usable(measurement) {
                        Some(bpm) => {
                            if no_contact {
                                ctx.status(format!("Bluetooth: {label}"));
                                no_contact = false;
                            }
                            ctx.reading(bpm);
                        }
                        None if measurement.contact == Some(false) && !no_contact => {
                            ctx.status(format!("{label}: no skin contact"));
                            no_contact = true;
                        }
                        None => {}
                    }
                }
                Some(_) => {}
                None => break,
            },
            event = events.next() => match event {
                Some(CentralEvent::DeviceDisconnected(gone)) if gone == id => break,
                None => break,
                _ => {}
            },
            () = ctx.stop_signal() => {
                let _ = peripheral.disconnect().await;
                return;
            }
            () = tokio::time::sleep_until(check) => {
                if !peripheral.is_connected().await.unwrap_or(false) {
                    break;
                }
                last = Instant::now();
            }
        }
    }
    tracing::info!(label = %label, "bluetooth lost {label}");
    ctx.status(format!("Lost {label}, reconnecting"));
    let _ = peripheral.disconnect().await;
    pause(ctx, Duration::from_secs(2)).await;
}

async fn subscribe(ctx: &Context, peripheral: &Peripheral) -> Option<btleplug::Result<()>> {
    let work = async {
        peripheral.connect().await?;
        peripheral.discover_services().await?;
        let characteristic = peripheral
            .characteristics()
            .into_iter()
            .find(|char_| char_.uuid == HR_MEASUREMENT)
            .ok_or_else(|| btleplug::Error::Other("no heart rate characteristic".into()))?;
        peripheral.subscribe(&characteristic).await
    };
    match guarded(ctx, tokio::time::timeout(CONNECT_TIMEOUT, work)).await? {
        Ok(result) => Some(result),
        Err(_) => Some(Err(btleplug::Error::TimedOut(CONNECT_TIMEOUT))),
    }
}

async fn guarded<Work: Future>(ctx: &Context, work: Work) -> Option<Work::Output> {
    tokio::select! {
        out = work => Some(out),
        () = ctx.stop_signal() => None,
    }
}

async fn pause(ctx: &Context, duration: Duration) -> bool {
    tokio::select! {
        () = tokio::time::sleep(duration) => ctx.stopped(),
        () = ctx.stop_signal() => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, address: &str) -> Device {
        Device {
            name: name.into(),
            address: address.into(),
        }
    }

    #[test]
    fn matching_by_name_or_address() {
        let strap = device("COOSPO HW807", "C0:FF:EE:00:11:22");
        assert!(matches(&strap, ""));
        assert!(matches(&strap, "coospo"));
        assert!(matches(&strap, "c0:ff:ee:00:11:22"));
        assert!(!matches(&strap, "polar"));
        assert!(!matches(&strap, "C0:FF:EE:00:11:23"));
    }

    #[test]
    fn pinned_address_is_included_without_name_or_service_advertisement() {
        let unnamed = device("", "C0:FF:EE:00:11:22");
        assert!(should_include_candidate(
            &unnamed,
            false,
            "c0:ff:ee:00:11:22"
        ));
        assert!(!should_include_candidate(&unnamed, false, "polar"));
        assert!(!should_include_candidate(&unnamed, false, ""));
        assert!(should_include_candidate(&unnamed, true, ""));
    }

    #[test]
    fn a_real_address_is_the_identity() {
        let address = BDAddr::from([0xC0, 0xFF, 0xEE, 0x00, 0x11, 0x22]);
        assert_eq!(identity(address, "C0:FF:EE:00:11:22"), "C0:FF:EE:00:11:22");
        assert_eq!(
            identity(address, "/org/bluez/hci0/dev_C0_FF_EE_00_11_22"),
            "C0:FF:EE:00:11:22"
        );
    }

    #[test]
    fn a_hidden_address_falls_back_to_the_peripheral_id() {
        let polar = Uuid::from_u128(0x5a1d_0e3c_8b7f_4c21_9e6a_0d4b_3f2e_1c10);
        let coospo = Uuid::from_u128(0x77e2_19ab_04cd_4f8e_a1b2_c3d4_e5f6_0718);
        let polar = device("Polar H10", &identity(BDAddr::default(), polar));
        let coospo = device("COOSPO HW807", &identity(BDAddr::default(), coospo));
        assert_eq!(polar.address, "5a1d0e3c-8b7f-4c21-9e6a-0d4b3f2e1c10");
        assert_ne!(polar.address, coospo.address);
        assert!(matches(&polar, "5A1D0E3C-8B7F-4C21-9E6A-0D4B3F2E1C10"));
        assert!(!matches(&coospo, &polar.address));
        assert!(!matches(&coospo, "00:00:00:00:00:00"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_runs_its_full_length_without_a_stop() {
        let (ctx, _rx, _stop) = Context::test();
        let start = tokio::time::Instant::now();
        assert!(!pause(&ctx, Duration::from_millis(60)).await);
        assert_eq!(start.elapsed(), Duration::from_millis(60));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_a_pause_and_guarded_work_at_once() {
        let (ctx, _rx, stop) = Context::test();
        let start = tokio::time::Instant::now();
        let mut paused = std::pin::pin!(pause(&ctx, Duration::from_secs(30)));
        let mut task = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(paused.as_mut().poll(&mut task).is_pending());
        stop.stop();
        assert!(paused.await);
        assert!(guarded(&ctx, std::future::pending::<()>()).await.is_none());
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[test]
    fn uuids_are_the_standard_ones() {
        assert_eq!(
            HR_SERVICE.to_string(),
            "0000180d-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(
            HR_MEASUREMENT.to_string(),
            "00002a37-0000-1000-8000-00805f9b34fb"
        );
    }
}
