mod bridge;
pub(crate) mod devices;
mod instance;
mod settings;
mod state;
pub(crate) mod taskbar;
mod updates;
mod welcome;
mod window;

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use slint::ComponentHandle;

use crate::config::{self, Config, Store};
use crate::engine::{self, Event};
use crate::ui::{AppWindow, Navigation};
use crate::version::{self, Channel};
use crate::{log, platform, steamvr, update};

pub(crate) const TITLE: &str = "Heartwire";

fn has_flag(flag: &str) -> bool {
    std::env::args().any(|arg| arg == flag)
}

fn select_backend(minimized: bool) {
    let selected = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(move |attributes| attributes.with_active(!minimized))
        .select();
    if let Err(error) = selected {
        tracing::error!(error = %error, "backend: {error}");
    }
}

fn start_steamvr(config: &Config, dir: &Path, launched: bool) -> steamvr::Handle {
    #[cfg(not(any(windows, test)))]
    let _ = (config, launched);
    #[cfg(not(windows))]
    let _ = dir;
    steamvr::start(
        steamvr::Options {
            #[cfg(any(windows, test))]
            enabled: config.steamvr_autostart,
            #[cfg(any(windows, test))]
            registered: config.steamvr_registered,
            #[cfg(windows)]
            data_dir: dir.to_path_buf(),
            #[cfg(any(windows, test))]
            launched,
        },
        state::remember_steamvr_registration,
        || {
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
        },
    )
}

fn show(window: &AppWindow, minimized: bool) -> bool {
    if let Err(error) = window.show() {
        tracing::error!(error = %error, "show window: {error}");
        return false;
    }
    if minimized {
        let weak = window.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(window) = weak.upgrade() {
                window.window().set_minimized(true);
            }
        });
    }
    true
}

pub fn run() {
    if let Some(destination) = crate::perf::requested() {
        if let Err(error) = crate::perf::main(destination) {
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "{error}");
        }
        return;
    }
    let dir = config::data_dir();
    let register = has_flag(steamvr::REGISTER_FLAG);
    if register || has_flag(steamvr::UNREGISTER_FLAG) {
        if dir.is_dir() {
            log::init(&dir);
            log::catch_panics();
        }
        std::process::exit(steamvr::setup_command(register, &dir));
    }
    let launched_by_steamvr = has_flag(steamvr::LAUNCH_FLAG);
    let minimized = launched_by_steamvr || has_flag(platform::MINIMIZED_FLAG);
    let Some(instance) = instance::acquire(&dir) else {
        if !launched_by_steamvr {
            platform::focus_existing(TITLE);
        }
        return;
    };
    log::init(&dir);
    log::catch_panics();
    platform::claim_app_id();
    tracing::info!(
        "Heartwire {} ({}) {} starting",
        version::VERSION,
        Channel::current().name(),
        update::rid()
    );
    platform::refresh_autostart();
    select_backend(minimized);

    let store = Store::new(&dir);
    let loaded = store.load();
    let config = loaded.config;
    let window = match AppWindow::new() {
        Ok(window) => window,
        Err(error) => {
            tracing::error!(error = %error, "window: {error}");
            return;
        }
    };
    settings::load(&window, &config);
    taskbar::install(&window);
    window::track_on_screen(&window);

    let (tx, rx) = mpsc::channel();
    let vr = start_steamvr(&config, &dir, launched_by_steamvr);
    let app = state::App::install(config.clone(), store, tx.clone());
    let bridge = bridge::Bridge::new(&window, vr.sender());
    let engine_tx = tx.clone();
    let engine_config = config.clone();
    let engine = std::thread::Builder::new()
        .name("engine".into())
        .stack_size(256 * 1024)
        .spawn(move || engine::run(engine_config, &rx, engine_tx, bridge))
        .expect("the OS has room for one more thread");

    settings::bind(&window, &app, vr.sender());
    updates::bind(&window, &app, &dir, &config);
    welcome::offer(&window, &app, loaded.hr_osc);
    window
        .global::<Navigation>()
        .on_open_link(|url| platform::open_url(&url));

    if show(&window, minimized)
        && let Err(error) = slint::run_event_loop()
    {
        tracing::error!(error = %error, "event loop: {error}");
    }
    let _ = window.hide();
    app.flush();
    let _ = tx.send(Event::Quit);
    let _ = engine.join();
    #[cfg(windows)]
    drop(vr);
    tracing::info!("stopped");
    drop(instance);
}
