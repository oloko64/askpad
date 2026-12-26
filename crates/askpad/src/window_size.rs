//! The size of the window, which is kept between two starts.
//!
//! It is in points of the system. The points of egui also depend on the zoom, but the
//! window is created before the zoom is applied.

use std::time::Duration;

use askpad_core::local::{LocalStore, PREFERENCES_FILE};
use eframe::egui::{Context, Vec2, ViewportBuilder, ViewportCommand};
use serde::{Deserialize, Serialize, de::IgnoredAny};

const DEFAULT: [u32; 2] = [1200, 760];
const SMALLEST: [u32; 2] = [720, 420];
/// eframe also limits the size to the largest screen, if it knows the screens.
const LARGEST: f64 = 16_000.0;

/// How long the window must stay the same. While its edge is dragged it changes all the
/// time, and some systems report the size of a maximized window before its state.
const SETTLED: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Lenient<Saved>")]
pub struct WindowSize {
    /// Without being maximized.
    width: u32,
    height: u32,
    is_maximized: bool,
}

/// A damaged value must not make the other preferences unreadable.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lenient<T> {
    Valid(T),
    Damaged(IgnoredAny),
}

impl<T> Lenient<T> {
    fn valid(self) -> Option<T> {
        match self {
            Self::Valid(value) => Some(value),
            Self::Damaged(_) => None,
        }
    }
}

#[derive(Deserialize)]
struct Saved {
    width: Option<Lenient<f64>>,
    height: Option<Lenient<f64>>,
    is_maximized: Option<Lenient<bool>>,
}

impl From<Lenient<Saved>> for WindowSize {
    fn from(saved: Lenient<Saved>) -> Self {
        let Some(saved) = saved.valid() else {
            return Self::default();
        };
        let width = saved.width.and_then(Lenient::valid);
        let height = saved.height.and_then(Lenient::valid);
        let [width, height] = corrected([
            width.unwrap_or(DEFAULT[0].into()),
            height.unwrap_or(DEFAULT[1].into()),
        ]);
        Self {
            width,
            height,
            is_maximized: saved
                .is_maximized
                .and_then(Lenient::valid)
                .unwrap_or_default(),
        }
    }
}

impl Default for WindowSize {
    fn default() -> Self {
        let [width, height] = DEFAULT;
        Self {
            width,
            height,
            is_maximized: false,
        }
    }
}

impl WindowSize {
    /// Reads only the size, since the window is created before the app.
    pub fn read(local: &LocalStore) -> Self {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Basics {
            window: WindowSize,
        }
        let basics: Option<Basics> = local.load_plain(PREFERENCES_FILE);
        basics.unwrap_or_default().window
    }

    pub fn builder(self) -> ViewportBuilder {
        let points = |[width, height]: [u32; 2]| Vec2::new(width as f32, height as f32);
        let builder = ViewportBuilder::default()
            .with_inner_size(points([self.width, self.height]))
            .with_min_inner_size(points(SMALLEST));
        if self.is_maximized {
            builder.with_maximized(true)
        } else {
            builder
        }
    }
}

fn corrected(size: [f64; 2]) -> [u32; 2] {
    let correct = |value: f64, smallest: u32| {
        let value = value.round().max(smallest.into());
        value.min(LARGEST) as u32
    };
    let [width, height] = size;
    [correct(width, SMALLEST[0]), correct(height, SMALLEST[1])]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Normal([u32; 2]),
    Maximized,
}

/// Follows the window, and takes over what stays.
#[derive(Default)]
pub struct Watcher {
    /// Known better than by egui.
    pub is_maximized: Option<bool>,
    is_running: bool,
    is_changed: bool,
    /// What the window looks like, and since when.
    current: Option<(Shape, f64)>,
}

impl Watcher {
    /// Whether the size is not the one of the start.
    pub fn is_changed(&self) -> bool {
        self.is_changed
    }

    pub fn watch(&mut self, ctx: &Context, size: &mut WindowSize) {
        let zoom = ctx.zoom_factor();
        let (shape, time) = ctx.input(|input| {
            let viewport = input.viewport();
            let is_maximized = self.is_maximized.or(viewport.maximized);
            // Neither is a size to go back to.
            let is_other = viewport.fullscreen == Some(true) || viewport.minimized == Some(true);
            let shape = if is_maximized == Some(true) {
                Shape::Maximized
            } else {
                let points = input.viewport_rect().size() * zoom;
                Shape::Normal(corrected([points.x.into(), points.y.into()]))
            };
            ((!is_other).then_some(shape), input.time)
        });
        // On X11, a window that is not visible yet cannot be maximized. This command runs
        // after it was shown.
        if !std::mem::replace(&mut self.is_running, true)
            && size.is_maximized
            && shape != Some(Shape::Maximized)
        {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
        }
        let Some(shape) = shape else {
            self.current = None;
            return;
        };
        let since = match self.current {
            Some((current, since)) if current == shape => since,
            _ => time,
        };
        self.current = Some((shape, since));
        let left = SETTLED.as_secs_f64() - (time - since);
        if left > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
            return;
        }
        let old = *size;
        match shape {
            Shape::Normal([width, height]) => {
                *size = WindowSize {
                    width,
                    height,
                    is_maximized: false,
                };
            }
            Shape::Maximized => size.is_maximized = true,
        }
        self.is_changed |= *size != old;
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Pos2, RawInput, Rect, ViewportId};

    use super::*;

    fn size(width: u32, height: u32, is_maximized: bool) -> WindowSize {
        WindowSize {
            width,
            height,
            is_maximized,
        }
    }

    /// A window on a screen with a certain scale, as eframe and winit handle it.
    struct Window {
        ctx: Context,
        watcher: Watcher,
        size: WindowSize,
        scale: f32,
        pixels: Vec2,
        maximized: bool,
        fullscreen: bool,
        time: f64,
        /// Whether the app asked for a maximized window.
        wants_maximized: bool,
    }

    impl Window {
        fn open(size: WindowSize, scale: f32, zoom: f32) -> Self {
            let builder = size.builder();
            let ctx = Context::default();
            // The zoom is still 1 when the window is created.
            let pixels = (builder.inner_size.unwrap() * scale).round();
            ctx.set_zoom_factor(zoom);
            Self {
                ctx,
                watcher: Watcher::default(),
                size,
                scale,
                pixels,
                maximized: false,
                fullscreen: false,
                time: 0.0,
                wants_maximized: false,
            }
        }

        fn frame(&mut self, seconds: f64) {
            self.time += seconds;
            let points = self.pixels / (self.ctx.zoom_factor() * self.scale);
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, points)),
                time: Some(self.time),
                ..RawInput::default()
            };
            let viewport = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
            viewport.native_pixels_per_point = Some(self.scale);
            viewport.maximized = Some(self.maximized);
            viewport.fullscreen = Some(self.fullscreen);
            let (watcher, size) = (&mut self.watcher, &mut self.size);
            let mut output = self.ctx.run_ui(input, |ui| watcher.watch(ui.ctx(), size));
            output.textures_delta.clear();
            let commands = &output.viewport_output[&ViewportId::ROOT].commands;
            self.wants_maximized |= commands.contains(&ViewportCommand::Maximized(true));
        }

        fn settle(&mut self) {
            for _ in 0..4 {
                self.frame(0.2);
            }
        }

        fn resize(&mut self, width: f32, height: f32) {
            self.pixels = Vec2::new(width, height);
        }
    }

    #[test]
    fn the_size_stays_the_same_over_many_starts() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
            for zoom in [0.5, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 2.0, 3.0] {
                let start = size(1033, 677, false);
                let mut current = start;
                for _ in 0..5 {
                    let mut window = Window::open(current, scale, zoom);
                    window.settle();
                    current = window.size;
                }
                assert_eq!(current, start, "scale {scale}, zoom {zoom}");
            }
        }
    }

    #[test]
    fn another_zoom_does_not_change_the_size() {
        let mut window = Window::open(WindowSize::default(), 1.5, 1.0);
        window.settle();
        for zoom in [1.5, 0.8, 2.0] {
            window.ctx.set_zoom_factor(zoom);
            window.settle();
            assert_eq!(window.size, WindowSize::default(), "zoom {zoom}");
        }
        assert!(!window.watcher.is_changed());
    }

    #[test]
    fn a_size_counts_only_when_it_stays() {
        let mut window = Window::open(WindowSize::default(), 1.0, 1.5);
        window.settle();
        for step in 1_u8..100 {
            window.resize(1200.0 - f32::from(step), 760.0);
            window.frame(0.02);
            assert_eq!(window.size, WindowSize::default());
        }
        window.settle();
        assert_eq!(window.size, size(1101, 760, false));
        assert!(window.watcher.is_changed());
    }

    #[test]
    fn a_maximized_window_keeps_its_normal_size() {
        let mut window = Window::open(size(900, 600, false), 1.0, 1.0);
        window.settle();
        // Some systems report the new size first.
        window.resize(1920.0, 1040.0);
        window.frame(0.02);
        window.maximized = true;
        window.settle();
        assert_eq!(window.size, size(900, 600, true));

        let mut window = Window::open(window.size, 1.0, 1.0);
        assert_eq!(window.pixels, Vec2::new(900.0, 600.0));
        window.frame(0.02);
        assert!(window.wants_maximized);
        window.resize(1920.0, 1040.0);
        window.maximized = true;
        window.wants_maximized = false;
        window.settle();
        assert_eq!(window.size, size(900, 600, true));

        window.resize(900.0, 600.0);
        window.maximized = false;
        window.settle();
        assert_eq!(window.size, size(900, 600, false));
        assert!(!window.wants_maximized, "the user decides after the start");
    }

    #[test]
    fn full_screen_changes_nothing() {
        for is_maximized in [false, true] {
            let start = size(900, 600, is_maximized);
            let mut window = Window::open(start, 1.0, 1.0);
            window.maximized = is_maximized;
            window.settle();
            window.resize(1920.0, 1080.0);
            window.maximized = false;
            window.fullscreen = true;
            window.settle();
            assert_eq!(window.size, start);
        }
    }

    #[test]
    fn a_file_without_a_size_gives_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let keys = std::sync::Arc::<askpad_core::key_store::MemoryKeyStore>::default();
        let local = LocalStore::new(dir.path(), keys).unwrap();
        assert_eq!(WindowSize::read(&local), WindowSize::default());
        for text in [r#"{ "preferences": { "size": 150 } }"#, r#"{ "window": "#] {
            std::fs::write(local.path(PREFERENCES_FILE), text).unwrap();
            assert_eq!(WindowSize::read(&local), WindowSize::default(), "{text}");
        }
        let saved = size(1033, 677, true);
        let basics = std::collections::HashMap::from([("window", saved)]);
        local.save_plain(PREFERENCES_FILE, &basics).unwrap();
        assert_eq!(WindowSize::read(&local), saved);
    }

    #[test]
    fn damaged_sizes_are_corrected() {
        let read = |json: &str| serde_json::from_str::<WindowSize>(json).unwrap();
        for json in [
            "{}",
            "null",
            "7",
            "[]",
            r#""big""#,
            r#"{ "width": null, "height": "760" }"#,
            r#"{ "width": {}, "is_maximized": 1 }"#,
        ] {
            assert_eq!(read(json), WindowSize::default(), "{json}");
        }
        assert_eq!(
            read(r#"{ "width": 3, "height": -5, "is_maximized": true }"#),
            size(720, 420, true)
        );
        assert_eq!(
            read(r#"{ "width": 1e300, "height": 99999999999999999999 }"#),
            size(16_000, 16_000, false)
        );
        assert_eq!(read(r#"{ "width": 900.4 }"#), size(900, 760, false));
        let saved = size(1033, 677, true);
        assert_eq!(read(&serde_json::to_string(&saved).unwrap()), saved);
    }
}
