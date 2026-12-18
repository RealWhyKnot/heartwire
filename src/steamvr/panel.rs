use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, PlatformError};

use crate::steamvr::PanelView;
use crate::ui::{HeartRate, VrPanel};

pub(crate) const SCALE: f32 = 2.0;
pub(crate) const WIDTH: u32 = 650;
pub(crate) const HEIGHT: u32 = 500;

struct PanelPlatform {
    window: Rc<MinimalSoftwareWindow>,
    started: Instant,
}

impl Platform for PanelPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(Rc::<MinimalSoftwareWindow>::clone(&self.window))
    }

    fn duration_since_start(&self) -> Duration {
        self.started.elapsed()
    }
}

thread_local! {
    static WINDOW: Rc<MinimalSoftwareWindow> = {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let _ = slint::platform::set_platform(Box::new(PanelPlatform {
            window: std::rc::Rc::clone(&window),
            started: Instant::now(),
        }));
        window
    };
}

pub(crate) struct Panel {
    window: Rc<MinimalSoftwareWindow>,
    ui: VrPanel,
    pixels: Vec<PremultipliedRgbaColor>,
    drawn: bool,
}

impl Panel {
    pub(crate) fn new() -> Result<Panel, String> {
        let window = WINDOW.with(Rc::clone);
        let ui = VrPanel::new().map_err(|err| format!("create the SteamVR panel: {err}"))?;
        window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: SCALE,
        });
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        ui.show()
            .map_err(|err| format!("show the SteamVR panel: {err}"))?;
        Ok(Panel {
            window,
            ui,
            pixels: vec![
                PremultipliedRgbaColor::default();
                usize::try_from(WIDTH * HEIGHT).expect("the frame dimensions fit usize")
            ],
            drawn: false,
        })
    }

    #[cfg(windows)]
    pub(crate) fn drawn(&self) -> bool {
        self.drawn
    }

    pub(crate) fn render(&mut self, view: &PanelView) -> (&[u8], u32, u32) {
        let heart_rate = self.ui.global::<HeartRate>();
        heart_rate.set_connected(view.connected);
        heart_rate.set_bpm(i32::from(view.bpm));
        heart_rate.set_percent_text(view.percent.as_str().into());
        heart_rate.set_status(view.status.as_str().into());
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let pixels = &mut self.pixels;
        let repaint = if self.drawn {
            RepaintBufferType::ReusedBuffer
        } else {
            RepaintBufferType::NewBuffer
        };
        self.window.draw_if_needed(|renderer| {
            renderer.set_repaint_buffer_type(repaint);
            renderer.render(
                pixels,
                usize::try_from(WIDTH).expect("the window width fits usize"),
            );
        });
        self.drawn = true;
        (bytemuck::cast_slice(&self.pixels), WIDTH, HEIGHT)
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        let _ = self.ui.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_renders_the_heart_rate_at_double_resolution() {
        let handle = std::thread::spawn(|| {
            let mut panel = Panel::new().unwrap();
            let view = PanelView {
                connected: true,
                bpm: 72,
                percent: "0.36".into(),
                status: "Pico on COM5".into(),
            };
            let (bytes, width, height) = panel.render(&view);
            assert_eq!((width, height), (WIDTH, HEIGHT));
            assert_eq!(
                bytes.len(),
                usize::try_from(WIDTH * HEIGHT * 4).expect("the RGBA frame size fits usize")
            );
            let at = |col: u32, row: u32| {
                let offset = usize::try_from((row * WIDTH + col) * 4)
                    .expect("the pixel offset fits the frame");
                [
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]
            };
            assert_eq!(at(2, 2), [0x11, 0x18, 0x27, 255], "background");
            assert_eq!(
                at(WIDTH / 2, 87 * 2),
                [0xf8, 0x71, 0x71, 255],
                "red heart while connected"
            );
            let red_rows = (0..HEIGHT)
                .filter(|&row| (0..WIDTH).any(|col| at(col, row) == [0xf8, 0x71, 0x71, 255]))
                .count();
            assert!(red_rows > 100, "heart and bpm cover {red_rows} rows");
            assert!(
                bytes.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255),
                "the overlay is opaque"
            );
            if let Some(dir) = std::env::var_os("HEARTWIRE_UI_DUMP") {
                let file =
                    std::fs::File::create(std::path::Path::new(&dir).join("vr-panel.png")).unwrap();
                let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), WIDTH, HEIGHT);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(bytes)
                    .unwrap();
            }
        });
        handle.join().unwrap();
    }

    #[test]
    fn a_partial_repaint_matches_a_full_one() {
        let view = |bpm: u16, connected: bool| PanelView {
            connected,
            bpm,
            percent: format!("{:.2}", f32::from(bpm) / 200.0),
            status: "Pico: COOSPO HW807".into(),
        };
        std::thread::spawn(move || {
            let mut panel = Panel::new().unwrap();
            panel.render(&view(72, true));
            panel.render(&view(131, true));
            let partial = panel.render(&view(64, false)).0.to_vec();
            drop(panel);
            let mut fresh = Panel::new().unwrap();
            let full = fresh.render(&view(64, false)).0.to_vec();
            assert!(
                partial == full,
                "the reused buffer drifted from a full repaint"
            );
            assert!(full.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
        })
        .join()
        .unwrap();
    }
}
