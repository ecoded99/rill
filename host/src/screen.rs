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
pub const ALL_DISPLAYS: u64 = u64::MAX - 1;
pub const AUTO_DISPLAY: u64 = u64::MAX;

const MAX_CAPTURE_EDGE: u32 = 8192;

fn default_source() -> u64 {
    AUTO_DISPLAY
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl Bounds {
    fn capture_size(self) -> bool {
        (1..=MAX_CAPTURE_EDGE).contains(&self.width)
            && (1..=MAX_CAPTURE_EDGE).contains(&self.height)
    }

    fn union(self, other: Self) -> Self {
        let left = self.left.min(other.left);
        let top = self.top.min(other.top);
        let right = (i64::from(self.left) + i64::from(self.width))
            .max(i64::from(other.left) + i64::from(other.width));
        let bottom = (i64::from(self.top) + i64::from(self.height))
            .max(i64::from(other.top) + i64::from(other.height));
        Self {
            left,
            top,
            width: (right - i64::from(left)).try_into().unwrap_or(u32::MAX),
            height: (bottom - i64::from(top)).try_into().unwrap_or(u32::MAX),
        }
    }

    fn geometry(self, source: u64, revision: u32) -> Geometry {
        Geometry {
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            revision,
            source,
        }
    }
}

pub fn source_id(source: u64) -> String {
    if source == ALL_DISPLAYS {
        "all".into()
    } else {
        source.to_string()
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub struct Geometry {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub revision: u32,
    #[serde(default = "default_source")]
    pub source: u64,
}

impl Geometry {
    pub fn point(self, x: f32, y: f32) -> Option<(i32, i32)> {
        if self.width == 0
            || self.height == 0
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
        {
            return None;
        }
        // Use the same pixel bins as the picture. Only the final edge is inclusive
        // to preserve the legacy normalized coordinate range.
        let column = ((f64::from(x) * f64::from(self.width)) as u32).min(self.width - 1);
        let row = ((f64::from(y) * f64::from(self.height)) as u32).min(self.height - 1);
        Some((
            self.left.checked_add(column.try_into().ok()?)?,
            self.top.checked_add(row.try_into().ok()?)?,
        ))
    }

    pub fn matches_selection(self, requested: u64) -> bool {
        if requested == AUTO_DISPLAY {
            self.source != ALL_DISPLAYS
        } else {
            self.source == requested
        }
    }
    pub(crate) fn relative_position(self, x: i32, y: i32) -> Option<(f32, f32)> {
        let x = i64::from(x) - i64::from(self.left);
        let y = i64::from(y) - i64::from(self.top);
        if !(0..i64::from(self.width)).contains(&x) || !(0..i64::from(self.height)).contains(&y) {
            return None;
        }
        // Report a point inside the pixel so a viewer can send it back to `point`.
        Some(((x as f32 + 0.5) / self.width as f32, (y as f32 + 0.5) / self.height as f32))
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

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct CursorShape {
    pub x: u32,
    pub y: u32,
    pub webp: String,
}

pub struct Frame {
    pub geometry: Geometry,
    pub(crate) console_desktop: Option<Arc<[u16]>>,
    pub pixels: Arc<RgbImage>,
    pub damage: Option<Damage>,
    pub captured: Instant,
    pub activity: Option<(f32, f32)>,
    pub cursor: Option<(f32, f32)>,
    pub(crate) cursor_shape: Option<Arc<CursorShape>>,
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

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Display {
    pub id: String,
    pub label: String,
    #[serde(flatten)]
    pub bounds: Bounds,
    #[serde(default)]
    pub primary: bool,
}

impl Display {
    fn new(source: u64, label: String, bounds: Bounds, primary: bool) -> Self {
        Self {
            id: source_id(source),
            label,
            bounds,
            primary,
        }
    }
}

fn display_choices(mut monitors: Vec<Display>, topology: &[Bounds]) -> Vec<Display> {
    monitors.sort_by_key(|display| !display.primary);
    if monitors.len() == topology.len()
        && topology.len() > 1
        && let Some(bounds) = topology.iter().copied().reduce(Bounds::union)
        && bounds.capture_size()
    {
        monitors.push(Display::new(
            ALL_DISPLAYS,
            "All displays".into(),
            bounds,
            false,
        ));
    }
    monitors
}

fn selected_display(displays: &[Display], requested: u64) -> Option<&Display> {
    if requested != AUTO_DISPLAY {
        let id = source_id(requested);
        displays.iter().find(|display| display.id == id)
    } else {
        displays.iter().find(|display| display.id != "all")
    }
}

pub(crate) fn publish_displays(sender: &watch::Sender<Vec<Display>>, next: Vec<Display>) {
    sender.send_if_modified(|displays| {
        if *displays == next {
            return false;
        }
        *displays = next;
        true
    });
}

fn copy_monitor(canvas: &mut RgbImage, bounds: Bounds, image: &RgbImage, monitor: Bounds) {
    let x = (i64::from(monitor.left) - i64::from(bounds.left)) as usize;
    let y = (i64::from(monitor.top) - i64::from(bounds.top)) as usize;
    let stride = bounds.width as usize * 3;
    let row_bytes = monitor.width as usize * 3;
    for (row, pixels) in image.as_raw().chunks_exact(row_bytes).enumerate() {
        let offset = (row + y) * stride + x * 3;
        canvas.as_mut()[offset..offset + row_bytes].copy_from_slice(pixels);
    }
}

pub struct Screen {
    pub frames: watch::Receiver<Option<Arc<Frame>>>,
    pub displays: watch::Receiver<Vec<Display>>,
    pub selected: Arc<AtomicU64>,
    pub viewers: Arc<AtomicUsize>,
    pub(crate) input_paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    test_target: Option<Arc<AtomicBool>>,
}

impl Screen {
    #[cfg(all(windows, test))]
    pub fn start(synthetic: bool) -> Self {
        Self::start_backend(synthetic, false)
    }

    pub fn start_backend(synthetic: bool, service: bool) -> Self {
        Self::start_capture(synthetic, service, false)
    }

    #[cfg(windows)]
    pub(crate) fn start_console() -> Self {
        Self::start_capture(false, false, true)
    }

    fn start_capture(synthetic: bool, service: bool, console: bool) -> Self {
        let (frames_tx, frames) = watch::channel(None);
        let (displays_tx, displays) = watch::channel(Vec::new());
        let selected = Arc::new(AtomicU64::new(AUTO_DISPLAY));
        let viewers = Arc::new(AtomicUsize::new(0));
        let input_paused = Arc::new(AtomicBool::new(console || service));
        #[cfg(windows)]
        let paused = input_paused.clone();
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
                        paused,
                    );
                    return;
                }
                #[cfg(not(windows))]
                let _ = service;
                if let Some(target) = target {
                    synthetic_screen(
                        frames_tx,
                        displays_tx,
                        cancelled,
                        receivers,
                        target,
                        current,
                    );
                } else {
                    desktop(frames_tx, displays_tx, cancelled, receivers, current, console);
                }
            })
            .expect("screen capture thread");
        Self {
            frames,
            displays,
            selected,
            viewers,
            input_paused,
            stop,
            test_target,
        }
    }

    pub fn select(&self, id: &str) -> anyhow::Result<bool> {
        let displays = self.displays.borrow();
        anyhow::ensure!(
            displays.iter().any(|display| display.id == id),
            "display unavailable"
        );
        let source = if id == "all" {
            ALL_DISPLAYS
        } else {
            id.parse()?
        };
        Ok(self.selected.swap(source, Ordering::AcqRel) != source)
    }

    pub fn selection(&self, displays: &[Display]) -> Option<String> {
        selected_display(displays, self.selected.load(Ordering::Acquire))
            .map(|display| display.id.clone())
    }

    pub fn current(&self) -> Option<Arc<Frame>> {
        let requested = self.selected.load(Ordering::Acquire);
        let displays = self.displays.borrow();
        let display = selected_display(&displays, requested)?;
        self.frames.borrow().clone().filter(|frame| {
            let geometry = frame.geometry;
            geometry.matches_selection(requested)
                && display.id == source_id(geometry.source)
                && (display.bounds == Bounds::default()
                    || display.bounds.geometry(geometry.source, geometry.revision) == geometry)
        })
    }

    pub(crate) fn click_test_target(&self, display: Geometry, x: f32, y: f32) {
        let Some(target) = &self.test_target else {
            return;
        };
        if let Some((x, y)) = display.point(x, y)
            && x >= 0
            && y >= 0
            && TEST_TARGET_X.contains(&(x as u32))
            && TEST_TARGET_Y.contains(&(y as u32))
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
    selected: Arc<AtomicU64>,
) {
    let first = Bounds {
        left: 0,
        top: 0,
        width: TEST_WIDTH,
        height: TEST_HEIGHT,
    };
    let second = Bounds {
        left: -320,
        top: 70,
        width: 320,
        height: 290,
    };
    let fixture = std::env::var_os("RILL_SYNTHETIC_MONITORS");
    let test_image = std::env::var_os("RILL_SYNTHETIC_FRAME");
    if let Some(path) = test_image {
        still_image_screen(
            frames,
            displays,
            &stop,
            &viewers,
            std::path::Path::new(&path),
        );
        return;
    }
    let mut geometry = first.geometry(0, 1);
    let mut previous_topology = None;
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) {
        // A marker path lets the headless integration test unplug and restore a monitor.
        let multiple = fixture
            .as_ref()
            .is_some_and(|value| value == "1" || std::path::Path::new(value).is_file());
        let topology_changed = previous_topology != Some(multiple);
        if topology_changed {
            let mut monitors = vec![Display::new(0, "Test display".into(), first, true)];
            let mut bounds = vec![first];
            if multiple {
                monitors.push(Display::new(1, "Test second display".into(), second, false));
                bounds.push(second);
            }
            frames.send_replace(None);
            publish_displays(&displays, display_choices(monitors, &bounds));
            previous_topology = Some(multiple);
        }
        let requested = selected.load(Ordering::Acquire);
        let source = match requested {
            1 | ALL_DISPLAYS if multiple => requested,
            AUTO_DISPLAY | 0 => 0,
            _ => {
                let _ = selected.compare_exchange(
                    requested,
                    AUTO_DISPLAY,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                0
            }
        };
        if source != geometry.source || topology_changed {
            let bounds = match source {
                1 => second,
                ALL_DISPLAYS => first.union(second),
                _ => first,
            };
            geometry = bounds.geometry(source, geometry.revision.wrapping_add(1).max(1));
            frames.send_replace(None);
        }
        if viewers.load(Ordering::Relaxed) > 0 {
            use image::Rgb;
            let position = (start.elapsed().as_millis() as u32 / 12) % 500;
            let target_on = target.load(Ordering::Relaxed);
            let primary_pixels = || {
                ImageBuffer::from_fn(first.width, first.height, |x, y| {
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
                })
            };
            let secondary_pixels =
                || ImageBuffer::from_pixel(second.width, second.height, Rgb([35, 100, 221]));
            let pixels = match source {
                1 => secondary_pixels(),
                ALL_DISPLAYS => {
                    let bounds = first.union(second);
                    let mut canvas = RgbImage::new(bounds.width, bounds.height);
                    copy_monitor(&mut canvas, bounds, &primary_pixels(), first);
                    copy_monitor(&mut canvas, bounds, &secondary_pixels(), second);
                    canvas
                }
                _ => primary_pixels(),
            };
            frames.send_replace(Some(Arc::new(Frame {
                geometry,
                pixels: pixels.into(),
                damage: None,
                captured: Instant::now(),
                cursor: geometry.relative_position((position + 50) as i32, 173),
                console_desktop: None,
                cursor_shape: None,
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
    displays: watch::Sender<Vec<Display>>,
    stop: &AtomicBool,
    viewers: &AtomicUsize,
    path: &std::path::Path,
) {
    publish_displays(
        &displays,
        vec![Display::new(
            0,
            "Test display".into(),
            Bounds::default(),
            true,
        )],
    );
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
                        let (width, height) = next.dimensions();
                        publish_displays(
                            &displays,
                            vec![Display::new(
                                0,
                                "Test display".into(),
                                Bounds {
                                    left: 0,
                                    top: 0,
                                    width,
                                    height,
                                },
                                true,
                            )],
                        );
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
                        source: 0,
                    },
                    pixels: pixels.clone(),
                    captured: Instant::now(),
                    cursor: None,
                    console_desktop: None,
                    cursor_shape: None,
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
mod windows_capture {
    use super::*;
    use p256::elliptic_curve::rand_core::{OsRng, RngCore};
    use libwebrtc::desktop_capturer::{
        CaptureSource, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions,
    };
    use std::sync::Mutex;
    use windows::{
        Win32::{
            Foundation::{LPARAM, RECT},
            Graphics::Gdi::{
                DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICEW,
                EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR,
                MONITORINFO, MONITORINFOEXW,
            },
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                WindowsAndMessaging::MONITORINFOF_PRIMARY,
            },
        },
        core::{BOOL, PCWSTR},
    };

    #[derive(PartialEq, Eq)]
    struct Monitor {
        index: u32,
        source: u64,
        device: [u16; 32],
        handle: usize,
        bounds: Bounds,
        primary: bool,
    }

    fn physical_monitors() -> Vec<Monitor> {
        unsafe extern "system" fn collect(
            monitor: HMONITOR,
            _: HDC,
            _: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            let monitors = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
            if unsafe {
                GetMonitorInfoW(
                    monitor,
                    (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>(),
                )
            }
            .as_bool()
            {
                let area = info.monitorInfo.rcMonitor;
                monitors.push(Monitor {
                    index: u32::MAX,
                    source: AUTO_DISPLAY,
                    device: info.szDevice,
                    handle: monitor.0 as usize,
                    bounds: Bounds {
                        left: area.left,
                        top: area.top,
                        width: area.right.abs_diff(area.left),
                        height: area.bottom.abs_diff(area.top),
                    },
                    primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
            }
            true.into()
        }
        let mut monitors = Vec::<Monitor>::new();
        let _ = unsafe {
            EnumDisplayMonitors(
                None,
                None,
                Some(collect),
                LPARAM((&mut monitors as *mut Vec<_>) as isize),
            )
        };
        // WebRTC uses EnumDisplayDevices indices for WGC, DirectX and GDI screen sources.
        for index in 0.. {
            let mut device = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) }.as_bool() {
                break;
            }
            if device.StateFlags.0 & DISPLAY_DEVICE_ACTIVE.0 != 0
                && device.StateFlags.0 & DISPLAY_DEVICE_MIRRORING_DRIVER.0 == 0
                && let Some(monitor) = monitors.iter_mut().find(|monitor| {
                    monitor.device.split(|&c| c == 0).next()
                        == device.DeviceName.split(|&c| c == 0).next()
                })
            {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut id = DefaultHasher::new();
                monitor.device.hash(&mut id);
                // Keep the logical display selected even if its enumeration index changes.
                monitor.source = id.finish() & (u64::MAX >> 1);
                monitor.index = index;
            }
        }
        monitors.retain(|monitor| monitor.source != AUTO_DISPLAY);
        monitors.sort_unstable_by_key(|monitor| monitor.index);
        monitors
    }

    fn webrtc_capturer() -> Option<DesktopCapturer> {
        DesktopCapturer::new(DesktopCapturerOptions::new(
            DesktopCaptureSourceType::Screen,
        ))
    }

    struct MonitorCapture {
        capturer: DesktopCapturer,
        result: Arc<Mutex<Option<Arc<RgbImage>>>>,
        bounds: Bounds,
    }

    impl MonitorCapture {
        fn open(mut capturer: DesktopCapturer, source: CaptureSource, bounds: Bounds) -> Self {
            let result = Arc::new(Mutex::new(None));
            let output = result.clone();
            capturer.start_capture(Some(source), move |response| {
                let pixels = response.ok().and_then(|frame| {
                    if frame.width() != bounds.width as i32
                        || frame.height() != bounds.height as i32
                        || frame.stride() < bounds.width * 4
                    {
                        return None;
                    }
                    let mut pixels =
                        Vec::with_capacity(bounds.width as usize * bounds.height as usize * 3);
                    for row in frame
                        .data()
                        .chunks(frame.stride() as usize)
                        .take(bounds.height as usize)
                    {
                        for bgra in row.chunks_exact(4).take(bounds.width as usize) {
                            pixels.extend_from_slice(&[bgra[2], bgra[1], bgra[0]]);
                        }
                    }
                    RgbImage::from_raw(bounds.width, bounds.height, pixels).map(Arc::new)
                });
                *output.lock().unwrap() = pixels;
            });
            Self {
                capturer,
                result,
                bounds,
            }
        }

        fn next(&mut self) -> Option<Arc<RgbImage>> {
            self.capturer.capture_frame();
            self.result.lock().unwrap().take()
        }
    }

    pub(super) fn desktop(
        frames: watch::Sender<Option<Arc<Frame>>>,
        displays: watch::Sender<Vec<Display>>,
        stop: Arc<AtomicBool>,
        viewers: Arc<AtomicUsize>,
        selected: Arc<AtomicU64>,
        console: bool,
    ) {
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // Avoid reusing a capture revision when the console helper restarts.
        let mut revision = if console { OsRng.next_u32() } else { 0 };
        let mut pointer = crate::cursor::CursorSampler::default();
        while !stop.load(Ordering::Acquire) {
            let input_desktop = if console {
                match crate::boot::InputDesktop::open() {
                    Ok(desktop) if desktop.is_active() => Some(desktop),
                    _ => {
                        thread::sleep(Duration::from_millis(140));
                        continue;
                    }
                }
            } else {
                None
            };
            let _attachment = match input_desktop.as_ref().map(|desktop| desktop.attach()).transpose() {
                Ok(attachment) => attachment,
                Err(_) => {
                    thread::sleep(Duration::from_millis(140));
                    continue;
                }
            };
            let topology = physical_monitors();
            let Some(probe) = webrtc_capturer() else {
                publish_displays(&displays, Vec::new());
                thread::sleep(Duration::from_millis(350));
                continue;
            };
            let available = probe.get_source_list();
            drop(probe);
            let physical: Vec<_> = topology.iter().map(|monitor| monitor.bounds).collect();
            let monitors = topology
                .iter()
                .filter(|monitor| monitor.bounds.capture_size())
                .filter_map(|monitor| {
                    let source = available
                        .iter()
                        .find(|source| source.id() == u64::from(monitor.index))?;
                    let title = source.title();
                    let label = if title.is_empty() {
                        let length = monitor
                            .device
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(monitor.device.len());
                        let device = String::from_utf16_lossy(&monitor.device[..length]);
                        let number = device.trim_start_matches(r"\\.\DISPLAY");
                        if number == device {
                            format!("Display {}", monitor.index + 1)
                        } else {
                            format!("Display {number}")
                        }
                    } else {
                        title
                    };
                    Some(Display::new(
                        monitor.source,
                        label,
                        monitor.bounds,
                        monitor.primary,
                    ))
                })
                .collect();
            let choices = display_choices(monitors, &physical);
            publish_displays(&displays, choices.clone());
            let requested = selected.load(Ordering::Acquire);
            let Some(display) = selected_display(&choices, requested) else {
                if requested != AUTO_DISPLAY && !choices.is_empty() {
                    let _ = selected.compare_exchange(
                        requested,
                        AUTO_DISPLAY,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    continue;
                }
                thread::sleep(Duration::from_millis(350));
                continue;
            };
            let all = display.id == "all";
            let source = if all {
                ALL_DISPLAYS
            } else {
                display.id.parse().expect("numeric display ID")
            };
            revision = revision.wrapping_add(1).max(1);
            let geometry = display.bounds.geometry(source, revision);
            let mut captures: Vec<_> = topology
                .iter()
                .filter(|monitor| all || monitor.source == source)
                .filter_map(|monitor| {
                    let capturer = webrtc_capturer()?;
                    let capture_source = capturer
                        .get_source_list()
                        .into_iter()
                        .find(|entry| entry.id() == u64::from(monitor.index))?;
                    Some(MonitorCapture::open(
                        capturer,
                        capture_source,
                        monitor.bounds,
                    ))
                })
                .collect();
            if captures.len() != if all { topology.len() } else { 1 } {
                thread::sleep(Duration::from_millis(140));
                continue;
            }
            let mut native = None;
            let mut tried_native = all;
            let mut next_topology = Instant::now();
            let mut last_success = Instant::now();
            while !stop.load(Ordering::Acquire) && selected.load(Ordering::Acquire) == requested {
                if input_desktop.as_ref().is_some_and(|desktop| !desktop.is_active()) {
                    // Reopen capture on the new desktop, with a new input revision.
                    break;
                }
                if Instant::now() >= next_topology {
                    if physical_monitors() != topology {
                        break;
                    }
                    next_topology = Instant::now() + Duration::from_millis(450);
                }
                if viewers.load(Ordering::Relaxed) == 0 {
                    last_success = Instant::now();
                    if frames.borrow().is_some() {
                        frames.send_replace(None);
                    }
                    thread::sleep(Duration::from_millis(140));
                    continue;
                }
                if !tried_native {
                    native = crate::duplication::Capture::open(geometry).ok();
                    tried_native = true;
                }
                let native_frame = match native.as_mut().map(crate::duplication::Capture::next) {
                    Some(Ok(Some((pixels, damage)))) => Some((pixels, Some(damage))),
                    Some(Err(_)) => {
                        native = None;
                        None
                    }
                    _ => None,
                };
                let captured = if native_frame.is_some() {
                    native_frame
                } else if all {
                    let images: Vec<_> = captures.iter_mut().map(MonitorCapture::next).collect();
                    images
                        .into_iter()
                        .collect::<Option<Vec<_>>>()
                        .map(|images| {
                            let mut canvas = RgbImage::new(geometry.width, geometry.height);
                            for (capture, pixels) in captures.iter().zip(images) {
                                copy_monitor(&mut canvas, display.bounds, &pixels, capture.bounds);
                            }
                            (Arc::new(canvas), None)
                        })
                } else {
                    captures[0].next().map(|pixels| (pixels, None))
                };
                if let Some((pixels, damage)) = captured {
                    last_success = Instant::now();
                    let (cursor, cursor_shape) = pointer.sample(geometry);
                    let focused_window = local_focus(geometry);
                    if input_desktop.as_ref().is_some_and(|desktop| !desktop.is_active()) {
                        break;
                    }
                    frames.send_replace(Some(Arc::new(Frame {
                        geometry,
                        console_desktop: input_desktop.as_ref().map(|desktop| desktop.name.clone()),
                        pixels,
                        damage,
                        captured: Instant::now(),
                        cursor,
                        cursor_shape,
                        activity: focused_window.map(Region::center),
                        focused_window,
                    })));
                } else if last_success.elapsed() >= Duration::from_millis(700) {
                    break;
                }
                thread::sleep(Duration::from_millis(30));
            }
            frames.send_replace(None);
            thread::sleep(Duration::from_millis(30));
        }
    }
}

#[cfg(windows)]
use windows_capture::desktop;

#[cfg(windows)]
fn local_focus(geometry: Geometry) -> Option<Region> {
    use windows::Win32::{
        Foundation::RECT,
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect},
    };
    let mut window = RECT::default();
    unsafe { GetWindowRect(GetForegroundWindow(), &mut window).is_ok() }
        .then(|| Region {
            left: ((window.left - geometry.left) as f32 / geometry.width as f32).clamp(0.0, 1.0),
            top: ((window.top - geometry.top) as f32 / geometry.height as f32).clamp(0.0, 1.0),
            right: ((window.right - geometry.left) as f32 / geometry.width as f32).clamp(0.0, 1.0),
            bottom: ((window.bottom - geometry.top) as f32 / geometry.height as f32)
                .clamp(0.0, 1.0),
        })
        .filter(|region| region.left < region.right && region.top < region.bottom)
}

#[cfg(not(windows))]
fn desktop(
    _frames: watch::Sender<Option<Arc<Frame>>>,
    _displays: watch::Sender<Vec<Display>>,
    _stop: Arc<AtomicBool>,
    _viewers: Arc<AtomicUsize>,
    _selected: Arc<AtomicU64>,
    _console: bool,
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
        source: 0,
    };
    for x in -1440..0 {
        let desktop_y = -403 + (x + 1440) * 2559 / 1439;
        let (normalized_x, normalized_y) = display.relative_position(x, desktop_y).unwrap();
        assert_eq!(display.point(normalized_x, normalized_y), Some((x, desktop_y)));
    }
    assert_eq!(display.relative_position(-1441, 877), None);
    assert_eq!(display.relative_position(0, 877), None);
    // Controller packets use picture coordinates, including on monitors above or left of primary.
    assert_eq!(display.point(0.25, 0.5), Some((-1080, 877)));
    assert_eq!(display.point(0.375, 0.25), Some((-900, 237)));
    assert_eq!(display.point(1.0, 1.0), Some((-1, 2156)));
}

#[cfg(test)]
#[test]
fn composite_uses_physical_pixels_and_leaves_uncovered_area_black() {
    use image::Rgb;
    let primary = Bounds {
        left: 0,
        top: 0,
        width: 5,
        height: 5,
    };
    let above_left = Bounds {
        left: -2,
        top: -3,
        width: 3,
        height: 3,
    };
    let choices = display_choices(
        vec![
            Display::new(1, "Above".into(), above_left, false),
            Display::new(0, "Primary".into(), primary, true),
        ],
        &[above_left, primary],
    );
    assert_eq!(selected_display(&choices, AUTO_DISPLAY).unwrap().id, "0");
    let all = selected_display(&choices, ALL_DISPLAYS).unwrap().bounds;
    assert_eq!(
        all,
        Bounds {
            left: -2,
            top: -3,
            width: 7,
            height: 8
        }
    );
    let mut pixels = RgbImage::new(all.width, all.height);
    copy_monitor(
        &mut pixels,
        all,
        &RgbImage::from_pixel(5, 5, Rgb([0, 250, 0])),
        primary,
    );
    copy_monitor(
        &mut pixels,
        all,
        &RgbImage::from_pixel(3, 3, Rgb([0, 0, 250])),
        above_left,
    );
    assert_eq!(*pixels.get_pixel(0, 0), Rgb([0, 0, 250]));
    assert_eq!(*pixels.get_pixel(3, 0), Rgb([0, 0, 0]));
    assert_eq!(*pixels.get_pixel(1, 3), Rgb([0, 0, 0]));
    assert_eq!(*pixels.get_pixel(2, 3), Rgb([0, 250, 0]));
    let geometry = all.geometry(ALL_DISPLAYS, 1);
    assert_eq!(geometry.point(0.0, 0.0), Some((-2, -3)));
    assert_eq!(geometry.point(0.3, 0.38), Some((0, 0)));
    assert_eq!(geometry.point(1.0, 1.0), Some((4, 4)));
    assert_eq!(geometry.point(f32::NAN, 0.5), None);
    assert!(selected_display(&choices[..1], ALL_DISPLAYS).is_none());
}

#[cfg(test)]
#[test]
fn older_display_metadata_keeps_its_identity_without_bounds() {
    let old: Display = serde_json::from_str(r#"{"id":"0","label":"Display 1"}"#).unwrap();
    assert_eq!(old.id, "0");
    assert_eq!(old.bounds, Bounds::default());
    assert!(!old.primary);
}
