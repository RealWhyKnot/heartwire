use std::time::{Duration, Instant};

use super::{Context, ble, pico};
use crate::config::PortReclaim;

pub(super) fn run(ctx: &Context, device: &str, reclaim: PortReclaim) {
    let mut bluetooth_retry = Instant::now();
    let mut watch = pico::PortWatch::default();
    while !ctx.stopped() {
        if let Some(port) = watch.find() {
            pico::session(ctx, &port, reclaim);
            watch.forget();
            continue;
        }
        if Instant::now() >= bluetooth_retry {
            let mut ticks = 0u32;
            let outcome = ble::run(ctx, device, &mut || {
                ticks += 1;
                ticks.is_multiple_of(5) && watch.find().is_some()
            });
            if outcome == ble::Outcome::NoAdapter {
                bluetooth_retry = Instant::now() + Duration::from_secs(60);
            }
            continue;
        }
        ctx.status("Waiting for a Pico or a Bluetooth adapter");
        ctx.sleep(Duration::from_secs(3));
    }
}
