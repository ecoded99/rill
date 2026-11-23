use image::{ImageBuffer, RgbImage};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const TEST_WIDTH: u32 = 640;
const TEST_HEIGHT: u32 = 360;
const TEST_TARGET_X: std::ops::Range<u32> = 348..396;
const TEST_TARGET_Y: std::ops::Range<u32> = 32..72;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub struct Geometry {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub revision: u32,
}

impl Geometry {
    #[cfg(any(windows, test))]
    fn relative_position(self, x: i32, y: i32) -> Option<(f32, f32)> {
        let x = (x - self.left) as f32 / self.width as f32;
        let y = (y - self.top) as f32 / self.height as f32;
        ((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)).then_some((x, y))
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
pub struct Region {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Region {
    pub fn around((x, y): (f32, f32), rx: f32, ry: f32) -> Self {
        Self {
            left: (x - rx).max(0.0),
            top: (y - ry).max(0.0),
            right: (x + rx).min(1.0),
            bottom: (y + ry).min(1.0),
        }
    }

    pub fn center(self) -> (f32, f32) {
        (
            (self.left + self.right) / 2.0,
            (self.top + self.bottom) / 2.0,
        )
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct PixelMove {
    pub sx: u32,
    pub sy: u32,
    pub dst: PixelRect,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Damage {
    pub before: u64,
    pub serial: u64,
    pub moves: Vec<PixelMove>,
    pub dirty: Vec<PixelRect>,
}

pub struct Frame {
    pub geometry: Geometry,
    pub pixels: Arc<RgbImage>,
    pub damage: Option<Damage>,
    pub captured: Instant,
    pub activity: Option<(f32, f32)>,
    pub cursor: Option<(f32, f32)>,
    pub focused_window: Option<Region>,
}

impl Frame {
    pub fn mouse_radius(&self) -> Option<Region> {
        let radius = self.geometry.width.min(self.geometry.height) as f32 * 0.12;
        self.cursor.map(|cursor| {
            Region::around(
                cursor,
                radius / self.geometry.width as f32,
                radius / self.geometry.height as f32,
            )
        })
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Display {
    pub id: String,
    pub label: String,
}

pub struct Screen {
    pub frames: watch::Receiver<Option<Arc<Frame>>>,
    pub displays: watch::Receiver<Vec<Display>>,
    pub selected: Arc<AtomicU64>,
    pub viewers: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    test_target: Option<Arc<AtomicBool>>,
}

impl Screen {
    pub fn start(synthetic: bool) -> Self {
        Self::start_backend(synthetic, false)
    }

    pub fn start_backend(synthetic: bool, service: bool) -> Self {
        let (frames_tx, frames) = watch::channel(None);
        let (displays_tx, displays) = watch::channel(Vec::new());
        let selected = Arc::new(AtomicU64::new(u64::MAX));
        let viewers = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let test_target = synthetic.then(|| Arc::new(AtomicBool::new(false)));
        let current = selected.clone();
        let receivers = viewers.clone();
        let cancelled = stop.clone();
        let target = test_target.clone();
        thread::Builder::new()
            .name("screen-capture".into())
            .spawn(move || {
                #[cfg(windows)]
                if service {
                    crate::boot::receive_frames(
                        frames_tx,
                        displays_tx,
                        cancelled,
                        receivers,
                        current,
                    );
                    return;
                }
                #[cfg(not(windows))]
                let _ = service;
                if let Some(target) = target {
                    synthetic_screen(frames_tx, displays_tx, cancelled, receivers, target);
                } else {
                    desktop(frames_tx, displays_tx, cancelled, receivers, current);
                }
            })
            .expect("screen capture thread");
        Self {
            frames,
            displays,
            selected,
            viewers,
            stop,
            test_target,
        }
    }

    pub(crate) fn click_test_target(&self, x: f32, y: f32) {
        let Some(target) = &self.test_target else {
            return;
        };
        if TEST_TARGET_X.contains(&((x * TEST_WIDTH as f32) as u32))
            && TEST_TARGET_Y.contains(&((y * TEST_HEIGHT as f32) as u32))
        {
            target.fetch_xor(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn synthetic_screen(
    frames: watch::Sender<Option<Arc<Frame>>>,
    displays: watch::Sender<Vec<Display>>,
    stop: Arc<AtomicBool>,
    viewers: Arc<AtomicUsize>,
    target: Arc<AtomicBool>,
) {
    displays.send_replace(vec![Display {
        id: "0".into(),
        label: "Test display".into(),
    }]);
    if let Some(path) = std::env::var_os("RILL_SYNTHETIC_FRAME") {
        still_image_screen(frames, &stop, &viewers, std::path::Path::new(&path));
        return;
    }
    let geometry = Geometry {
        left: 0,
        top: 0,
        width: TEST_WIDTH,
        height: TEST_HEIGHT,
        revision: 1,
    };
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) {
        if viewers.load(Ordering::Relaxed) > 0 {
            let position = (start.elapsed().as_millis() as u32 / 12) % 500;
            let target_on = target.load(Ordering::Relaxed);
            let pixels = ImageBuffer::from_fn(geometry.width, geometry.height, |x, y| {
                use image::Rgb;
                if TEST_TARGET_X.contains(&x) && TEST_TARGET_Y.contains(&y) {
                    Rgb(if target_on {
                        [25, 201, 95]
                    } else {
                        [200, 37, 67]
                    })
                } else if (15..55).contains(&y) {
                    Rgb([18, 47, 59])
                } else if (140..201).contains(&y) && (position..position + 100).contains(&x) {
                    Rgb([19, 181, 145])
                } else if x % 80 < 2 || y % 80 < 2 {
                    Rgb([51, 79, 93])
                } else {
                    Rgb([27, 60, 73])
                }
            });
            frames.send_replace(Some(Arc::new(Frame {
                geometry,
                pixels: pixels.into(),
                damage: None,
                captured: Instant::now(),
                cursor: Some(((position + 50) as f32 / 640.0, 0.48)),
                activity: None,
                focused_window: None,
            })));
        }
        thread::sleep(Duration::from_millis(32));
    }
}

// A local fixture for the synthetic host. The test runner atomically publishes RGB WebP images.
fn still_image_screen(
    frames: watch::Sender<Option<Arc<Frame>>>,
    stop: &AtomicBool,
    viewers: &AtomicUsize,
    path: &std::path::Path,
) {
    let mut modified = None;
    let mut image: Option<Arc<RgbImage>> = None;
    let mut revision = 0;
    let mut serial = 0;
    while !stop.load(Ordering::Acquire) {
        if viewers.load(Ordering::Relaxed) > 0 {
            let stamp = std::fs::metadata(path).and_then(|m| m.modified()).ok();
            if stamp.is_some() && stamp != modified {
                let next = std::fs::read(path).ok().and_then(|bytes| {
                    let decoded = webp::Decoder::new(&bytes).decode()?;
                    RgbImage::from_raw(decoded.width(), decoded.height(), decoded.to_vec())
                });
                if let Some(next) = next {
                    if image
                        .as_ref()
                        .is_none_or(|old| old.dimensions() != next.dimensions())
                    {
                        revision += 1;
                    }
                    image = Some(Arc::new(next));
                    modified = stamp;
                    serial += 1;
                }
            }
            if let Some(pixels) = &image {
                let (width, height) = pixels.dimensions();
                frames.send_replace(Some(Arc::new(Frame {
                    geometry: Geometry {
                        left: 0,
                        top: 0,
                        width,
                        height,
                        revision,
                    },
                    pixels: pixels.clone(),
                    captured: Instant::now(),
                    cursor: None,
                    activity: None,
                    focused_window: Some(Region {
                        left: 0.,
                        top: 0.,
                        right: 1.,
                        bottom: 1.,
                    }),
                    damage: Some(Damage {
                        before: serial - 1,
                        serial,
                        moves: vec![],
                        dirty: vec![PixelRect {
                            x: 0,
                            y: 0,
                            w: width,
                            h: height,
                        }],
                    }),
                })));
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
}

#[cfg(windows)]
fn desktop(
    frames: watch::Sender<Option<Arc<Frame>>>,
    displays: watch::Sender<Vec<Display>>,
    stop: Arc<AtomicBool>,
    viewers: Arc<AtomicUsize>,
    selected: Arc<AtomicU64>,
) {
    use libwebrtc::desktop_capturer::{
        DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions,
    };
    use windows::Win32::UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{GetSystemMetrics, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN},
    };
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut revision = 0u32;
    while !stop.load(Ordering::Acquire) {
        let options = DesktopCapturerOptions::new(DesktopCaptureSourceType::Screen);
        let Some(mut capturer) = DesktopCapturer::new(options) else {
            frames.send_replace(None);
            thread::sleep(Duration::from_millis(350));
            continue;
        };
        let sources = capturer.get_source_list();
        displays.send_replace(
            sources
                .iter()
                .enumerate()
                .map(|(index, source)| {
                    let title = source.title();
                    Display {
                        id: source.id().to_string(),
                        label: if title.is_empty() {
                            format!("Display {}", index + 1)
                        } else {
                            title
                        },
                    }
                })
                .collect(),
        );
        let requested = selected.load(Ordering::Acquire);
        let chosen = sources
            .iter()
            .find(|source| source.id() == requested)
            .or(sources.first());
        let Some(chosen) = chosen.cloned() else {
            frames.send_replace(None);
            thread::sleep(Duration::from_millis(350));
            continue;
        };
        revision = revision.wrapping_add(1).max(1);
        let mut geometry = Geometry {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            revision,
        };
        let output = frames.clone();
        let failed = Arc::new(AtomicBool::new(false));
        let capture_failed = failed.clone();
        capturer.start_capture(Some(chosen), move |result| {
            let Ok(frame) = result else {
                output.send_replace(None);
                capture_failed.store(true, Ordering::Relaxed);
                return;
            };
            let width = frame.width() as u32;
            let height = frame.height() as u32;
            if width == 0 || height == 0 || width > 8192 || height > 8192 {
                return;
            }
            // WebRTC's screen origin is relative to the virtual desktop, while Win32 uses the primary monitor's origin.
            let previous =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            let candidate = Geometry {
                left: frame.left() + unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) },
                top: frame.top() + unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) },
                width,
                height,
                revision,
            };
            if candidate
                != (Geometry {
                    revision,
                    ..geometry
                })
            {
                geometry = Geometry {
                    revision: geometry.revision.wrapping_add(1),
                    ..candidate
                };
            }
            let (cursor, focused_window) = local_focus(geometry);
            if !previous.0.is_null() {
                unsafe { SetThreadDpiAwarenessContext(previous) };
            }
            let mut pixels = Vec::with_capacity((width * height * 3) as usize);
            for row in frame
                .data()
                .chunks(frame.stride() as usize)
                .take(height as usize)
            {
                for bgra in row.chunks_exact(4).take(width as usize) {
                    pixels.extend_from_slice(&[bgra[2], bgra[1], bgra[0]]);
                }
            }
            if let Some(pixels) = ImageBuffer::from_raw(width, height, pixels) {
                output.send_replace(Some(Arc::new(Frame {
                    geometry,
                    pixels: pixels.into(),
                    damage: None,
                    captured: Instant::now(),
                    cursor,
                    activity: focused_window.map(Region::center),
                    focused_window,
                })));
            }
        });
        let mut idle = true;
        let mut native = None;
        let mut tried_native = false;
        while !stop.load(Ordering::Acquire)
            && selected.load(Ordering::Acquire) == requested
            && !failed.load(Ordering::Relaxed)
        {
            let active = viewers.load(Ordering::Relaxed) > 0;
            if active {
                if !tried_native {
                    if let Some(frame) = frames.borrow().as_ref() {
                        native = crate::duplication::Capture::open(frame.geometry).ok();
                        tried_native = true;
                    }
                }
                if let Some(capture) = &mut native {
                    let started = Instant::now();
                    match capture.next() {
                        Ok(Some((pixels, damage))) => {
                            tracing::trace!(
                                work_us = started.elapsed().as_micros() as u64,
                                serial = damage.serial,
                                moves = damage.moves.len(),
                                dirty = damage.dirty.len(),
                                "desktop capture"
                            );
                            let geometry = capture.geometry;
                            let (cursor, focused_window) = local_focus(geometry);
                            frames.send_replace(Some(Arc::new(Frame {
                                geometry,
                                pixels,
                                damage: Some(damage),
                                captured: Instant::now(),
                                cursor,
                                activity: focused_window.map(Region::center),
                                focused_window,
                            })));
                        }
                        Ok(None) => capturer.capture_frame(),
                        Err(_) => {
                            native = None;
                            frames.send_replace(None);
                            capturer.capture_frame();
                        }
                    }
                } else {
                    capturer.capture_frame();
                }
            } else if !idle {
                frames.send_replace(None);
            }
            idle = !active;
            thread::sleep(Duration::from_millis(if active { 30 } else { 140 }));
        }
        if let Some(last) = frames.borrow().as_ref() {
            revision = last.geometry.revision;
        }
        frames.send_replace(None);
        thread::sleep(Duration::from_millis(140));
    }
}

#[cfg(windows)]
fn local_focus(geometry: Geometry) -> (Option<(f32, f32)>, Option<Region>) {
    use windows::Win32::{
        Foundation::{POINT, RECT},
        UI::WindowsAndMessaging::{GetForegroundWindow, GetPhysicalCursorPos, GetWindowRect},
    };
    let mut point = POINT::default();
    let mut window = RECT::default();
    let pointer = unsafe { GetPhysicalCursorPos(&mut point).is_ok() }
        .then(|| geometry.relative_position(point.x, point.y))
        .flatten();
    let foreground = unsafe { GetWindowRect(GetForegroundWindow(), &mut window).is_ok() }
        .then(|| Region {
            left: ((window.left - geometry.left) as f32 / geometry.width as f32).clamp(0.0, 1.0),
            top: ((window.top - geometry.top) as f32 / geometry.height as f32).clamp(0.0, 1.0),
            right: ((window.right - geometry.left) as f32 / geometry.width as f32).clamp(0.0, 1.0),
            bottom: ((window.bottom - geometry.top) as f32 / geometry.height as f32)
                .clamp(0.0, 1.0),
        })
        .filter(|region| region.left < region.right && region.top < region.bottom);
    (pointer, foreground)
}

#[cfg(not(windows))]
fn desktop(
    _frames: watch::Sender<Option<Arc<Frame>>>,
    _displays: watch::Sender<Vec<Display>>,
    _stop: Arc<AtomicBool>,
    _viewers: Arc<AtomicUsize>,
    _selected: Arc<AtomicU64>,
) {
}

#[cfg(test)]
#[test]
fn cursor_uses_shared_monitors_physical_bounds() {
    let display = Geometry {
        left: -1440,
        top: -403,
        width: 1440,
        height: 2560,
        revision: 1,
    };
    assert_eq!(display.relative_position(-1080, 877), Some((0.25, 0.5)));
    assert_eq!(display.relative_position(-1440, -403), Some((0.0, 0.0)));
    assert_eq!(display.relative_position(0, 877), None);
}
