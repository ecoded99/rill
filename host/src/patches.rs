use crate::screen::{Frame, Region};
use image::{
    RgbImage,
    imageops::{FilterType, crop_imm, resize},
};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

const TILE: u32 = 80;
const MAX_PATCH: usize = 3_300;
const DETAIL_TILE: u32 = 128;
const RETAINING_OVERVIEW: u32 = 3;
const RETAINING_TILE: u32 = 4;
const CACHED_DETAIL: u32 = 5;
const MASKED_OVERVIEW: u32 = 6;
const MAX_INVALIDATIONS: usize = 128;
const BACKGROUND_REFRESH: Duration = Duration::from_millis(320);
const CACHE_PIXELS: u32 = 8 * 1024 * 1024;
const NARROW_LINK: u32 = 56_000;
const NARROW_DETAIL_LIMIT: usize = 1400;

#[derive(Clone, Copy, Deserialize)]
pub struct DetailRequest {
    pub id: u32,
    pub zoomed: bool,
    #[serde(default)]
    pub retain: bool,
    #[serde(default)]
    pub cache: bool,
    #[serde(default)]
    pub pipeline: bool,
    #[serde(default)]
    pub reading_strip: bool,
    #[serde(default)]
    pub progressive: bool,
    #[serde(default)]
    pub render_size: Option<[u32; 2]>,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl DetailRequest {
    // RV, request ID, zoom flag, rendered dimensions, then four normalized f32 bounds.
    pub fn from_compact(packet: &[u8]) -> Option<Self> {
        if packet.len() != 31 || &packet[..2] != b"RV" || packet[6] > 1 {
            return None;
        }
        let field = |offset| u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap());
        let request = Self {
            id: field(2),
            zoomed: packet[6] != 0,
            retain: true,
            cache: true,
            pipeline: true,
            reading_strip: true,
            progressive: true,
            render_size: Some([field(7), field(11)]),
            left: f32::from_bits(field(15)),
            top: f32::from_bits(field(19)),
            right: f32::from_bits(field(23)),
            bottom: f32::from_bits(field(27)),
        };
        (request.valid() && request.rendered().is_some()).then_some(request)
    }

    fn cached(self) -> bool {
        self.retain && self.cache
    }

    pub fn rendered(self) -> Option<[u32; 2]> {
        self.render_size.filter(|size| {
            self.cached() && self.pipeline && size.iter().all(|value| (1..=65_536).contains(value))
        })
    }

    fn samples_per_cell(self, width: u32, height: u32) -> u32 {
        if let Some([w, h]) = self.rendered() {
            return (w * DETAIL_TILE / width)
                .min(h * DETAIL_TILE / height)
                .min(DETAIL_TILE);
        }
        (DETAIL_TILE / self.step(width, height)).max(1)
    }

    fn step(self, width: u32, height: u32) -> u32 {
        let (left, top, right, bottom) = self.pixel_bounds(width, height);
        let limit = if self.zoomed { 1800 } else { 1000 };
        let step = (right - left).max(bottom - top).div_ceil(limit).max(1);
        if self.cached() {
            step.next_power_of_two().min(8)
        } else {
            step
        }
    }
    pub fn valid(self) -> bool {
        self.id > 0
            && (0.0..self.right).contains(&self.left)
            && self.right <= 1.0
            && (0.0..self.bottom).contains(&self.top)
            && self.bottom <= 1.0
    }

    pub fn viewport(self) -> Region {
        Region {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }

    pub fn narrow_link(self, bps: u32) -> bool {
        self.progressive && self.zoomed && self.rendered().is_some() && bps <= NARROW_LINK
    }

    fn pixel_bounds(self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        (
            (self.left * width as f32) as u32,
            (self.top * height as f32) as u32,
            (self.right * width as f32).ceil() as u32,
            (self.bottom * height as f32).ceil() as u32,
        )
    }

    fn pixels_match(self, previous: &RgbImage, current: &RgbImage) -> bool {
        let (width, height) = current.dimensions();
        let (left, top, right, bottom) = self.pixel_bounds(width, height);
        (top..bottom).all(|y| {
            let row = ((y * width + left) * 3) as usize..((y * width + right) * 3) as usize;
            previous.as_raw()[row.clone()] == current.as_raw()[row]
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Area {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Area {
    fn sampled(self, samples: u32) -> (u32, u32) {
        (
            (self.width * samples).div_ceil(DETAIL_TILE),
            (self.height * samples).div_ceil(DETAIL_TILE),
        )
    }

    fn sample_pixels(self, samples: u32) -> u32 {
        let (w, h) = self.sampled(samples);
        w * h
    }

    fn cells(self) -> impl Iterator<Item = Area> {
        (self.y..self.y + self.height)
            .step_by(DETAIL_TILE as usize)
            .flat_map(move |y| {
                (self.x..self.x + self.width)
                    .step_by(DETAIL_TILE as usize)
                    .map(move |x| Area {
                        x,
                        y,
                        width: DETAIL_TILE.min(self.x + self.width - x),
                        height: DETAIL_TILE.min(self.y + self.height - y),
                    })
            })
    }

    fn region(self, width: u32, height: u32) -> Region {
        Region {
            left: self.x as f32 / width as f32,
            top: self.y as f32 / height as f32,
            right: (self.x + self.width) as f32 / width as f32,
            bottom: (self.y + self.height) as f32 / height as f32,
        }
    }
}

struct Pending {
    id: u32,
    area: Area,
    hash: u64,
    sent: Instant,
    wire_time: Duration,
    allow_followup: bool,
    overview_tiles: Vec<(Area, u64)>,
    invalidated_detail: Vec<Area>,
}

struct Preview {
    captured: Instant,
    serial: Option<u64>,
    stable_since: Instant,
    content: u64,
    pixels: Arc<RgbImage>,
    tiles: Vec<(Area, u64)>,
}

#[derive(Default)]
struct Detail {
    request: u32,
    pending: Vec<PendingDetail>,
    window: usize,
    good_acks: usize,
    rtt: u32,
    delivered: HashMap<Area, DetailSample>,
    // A packet can be displayed even if its acknowledgement is late or lost.
    offered: HashMap<Area, DetailSample>,
    offered_pixels: u32,
    completed: Option<DetailScene>,
    companion: Option<Area>,
}

#[derive(Clone, Copy)]
struct DetailSample {
    hash: u64,
    samples_per_cell: u32,
}

struct PendingDetail {
    id: u32,
    base: u32,
    generation: u32,
    scoped: bool,
    dimensions: (u32, u32),
    remaining: VecDeque<Vec<u8>>,
    sent: Instant,
    wire_time: Duration,
    samples: Vec<(Area, DetailSample)>,
}

impl Detail {
    fn trim(&self, request: DetailRequest, width: u32, height: u32, invalid: &mut Vec<Area>) {
        let mut pixels = self.offered_pixels;
        if pixels <= CACHE_PIXELS || !self.pending.is_empty() {
            return;
        }
        for a in invalid.iter() {
            pixels -= a.sample_pixels(self.offered[a].samples_per_cell);
        }
        if pixels <= CACHE_PIXELS {
            return;
        }
        let invalid_set: HashSet<_> = invalid.iter().copied().collect();
        let viewport = request.viewport();
        let (cx, cy) = viewport.center();
        let mut candidates: Vec<_> = self
            .offered
            .iter()
            .filter(|(a, _)| !invalid_set.contains(*a))
            .collect();
        candidates.sort_unstable_by_key(|(area, sample)| {
            let region = area.region(width, height);
            let (x, y) = region.center();
            let distance = ((x - cx).powi(2) + (y - cy).powi(2)) * 1_000_000.0;
            (
                region.overlaps(viewport),
                std::cmp::Reverse(sample.samples_per_cell),
                std::cmp::Reverse(distance as u32),
                area.y,
                area.x,
            )
        });
        for (area, sample) in candidates {
            invalid.push(*area);
            pixels -= area.sample_pixels(sample.samples_per_cell);
            if pixels <= CACHE_PIXELS * 7 / 8 {
                break;
            }
        }
    }
}

struct DetailBase {
    frame: Arc<Frame>,
    preview: Arc<RgbImage>,
    content: u64,
    sent: Instant,
    offered_detail: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct DetailScene {
    content: u64,
    window: Option<Region>,
    mouse: Option<Region>,
}

#[derive(Default)]
pub struct Patches {
    overview: bool,
    pending: Vec<Pending>,
    baseline: HashMap<Area, u64>,
    displayed: HashMap<Area, u64>,
    next_send: Option<Instant>,
    id: u32,
    base_sent: u32,
    base_ack: u32,
    preview: Option<Preview>,
    detail: Detail,
    detail_base: Option<DetailBase>,
    reading_request: u32,
    next_reading: Option<Instant>,
}

impl Patches {
    pub fn move_hinted(&self, frame: &Frame) -> bool {
        self.detail_base
            .as_ref()
            .is_some_and(|base| crate::movement::hinted(&base.frame, frame))
    }
    pub fn overview_acked(&self) -> bool {
        self.overview
    }

    pub fn reset(&mut self, source_changed: bool) {
        self.overview = false;
        if source_changed {
            self.preview = None;
        }
        self.baseline.clear();
        self.displayed.clear();
        self.pending.clear();
        self.next_send = None;
        self.base_sent = 0;
        self.base_ack = 0;
        self.detail = Detail::default();
        self.detail_base = None;
        self.reading_request = 0;
        self.next_reading = None;
    }

    /// A disposable viewport preview. Its bytes are charged to the normal pacer,
    /// but it need not wait for a peripheral tile's application-level receipt.
    pub fn reading_strip(
        &mut self,
        frame: &Frame,
        request: DetailRequest,
        generation: u32,
        bps: u32,
        now: Instant,
        urgent: bool,
    ) -> Option<Vec<u8>> {
        if !request.reading_strip
            || !request.zoomed
            || request.rendered().is_none()
            || self.reading_request == request.id
            || (bps > 128_000 && self.detail.rtt < 160)
            || (!urgent
                && request.narrow_link(bps)
                && self
                    .next_send
                    .is_some_and(|t| t.saturating_duration_since(now) > Duration::from_millis(150)))
            || self.next_reading.is_some_and(|t| now < t)
        {
            return None;
        }
        let reference = if urgent && request.progressive && self.base_ack != 0 {
            // The crop is sampled from the frame of the newest sent base.
            // A modern viewer can display it while that matching base is in flight.
            self.base_sent
        } else if self.overview && self.base_sent == self.base_ack && self.pending.is_empty() {
            self.base_ack
        } else {
            return None;
        };
        let base = self.detail_base.as_ref()?;
        let (w, h) = frame.pixels.dimensions();
        let density = request.samples_per_cell(w, h);
        if density < 56 || base.frame.pixels.dimensions() != (w, h) {
            return None;
        }
        self.reading_request = request.id;
        let (l, t, r, b) = request.pixel_bounds(w, h);
        let center = ((l + r) / 2, (t + b) / 2);
        // Keep multiple complete text lines when narrowing a busy crop. Reduce
        // its height only if it still cannot fit the same transmission budget.
        for (screen_w, screen_h) in [(256, 72), (184, 64), (184, 48)] {
            let width = (screen_w * DETAIL_TILE / density).min(r - l);
            let height = (screen_h * DETAIL_TILE / density).min(b - t);
            let x = center.0.saturating_sub(width / 2).clamp(l, r - width);
            let y = center.1.saturating_sub(height / 2).clamp(t, b - height);
            let area = Area {
                x,
                y,
                width,
                height,
            };
            let covered = (y / DETAIL_TILE..(y + height).div_ceil(DETAIL_TILE)).all(|row| {
                (x / DETAIL_TILE..(x + width).div_ceil(DETAIL_TILE)).all(|col| {
                    let (x, y) = (col * DETAIL_TILE, row * DETAIL_TILE);
                    let cell = Area {
                        x,
                        y,
                        width: DETAIL_TILE.min(w - x),
                        height: DETAIL_TILE.min(h - y),
                    };
                    self.detail
                        .delivered
                        .get(&cell)
                        .is_some_and(|s| s.samples_per_cell >= density)
                })
            });
            if covered {
                return None;
            }
            if !Arc::ptr_eq(&frame.pixels, &base.frame.pixels)
                && tile_hash(&frame.pixels, area) != tile_hash(&base.frame.pixels, area)
            {
                return None;
            }
            let mut pixels = sample_area(&frame.pixels, area, area.sampled(density));
            const LIMIT: usize = 870;
            let encode = |p: &RgbImage| {
                webp::Encoder::from_rgb(p.as_raw(), p.width(), p.height()).encode_lossless()
            };
            let mut bytes = encode(&pixels);
            if bytes.len() > LIMIT {
                // Preserve the spatial edges of glyphs while reducing the number of antialias shades.
                for value in pixels.as_mut() {
                    *value = ((u16::from(*value) + 16) / 32 * 32).min(255) as u8;
                }
                bytes = encode(&pixels);
            }
            if bytes.len() > LIMIT {
                continue;
            }
            let mut packet = Vec::with_capacity(40 + bytes.len());
            for n in [
                generation,
                request.id,
                x,
                y,
                width,
                height,
                9,
                reference,
                pixels.width(),
                pixels.height(),
            ] {
                packet.extend_from_slice(&n.to_le_bytes());
            }
            packet.extend_from_slice(&bytes);
            let cost = wire_time(packet.len(), bps);
            self.next_send = Some(self.next_send.unwrap_or(now).max(now) + cost);
            self.next_reading = Some(now + cost.max(Duration::from_millis(280)));
            tracing::trace!(
                request = request.id,
                reference,
                bps,
                bytes = packet.len(),
                x,
                y,
                width,
                height,
                "reading strip"
            );
            return Some(packet);
        }
        None
    }

    pub fn acknowledge(&mut self, id: u32) {
        self.receipt(id, None);
    }

    pub fn receipt(&mut self, id: u32, receipt: Option<(u32, u32, u32, u32)>) {
        if let Some(index) = self.detail.pending.iter().position(|p| p.id == id) {
            let p = &self.detail.pending[index];
            if !p.remaining.is_empty()
                || (p.scoped
                    && receipt != Some((p.generation, p.base, p.dimensions.0, p.dimensions.1)))
            {
                return;
            }
            let pending = self.detail.pending.swap_remove(index);
            if pending.scoped {
                let delay = pending
                    .sent
                    .elapsed()
                    .saturating_sub(pending.wire_time)
                    .as_millis();
                if delay > u128::from((self.detail.rtt * 2 + 100).max(250)) {
                    self.back_off();
                } else {
                    self.detail.good_acks += 1;
                    if self.detail.good_acks >= self.detail.window.max(1) {
                        self.detail.window = (self.detail.window.max(1) + 1).min(4);
                        self.detail.good_acks = 0;
                    }
                }
            }
            self.detail.delivered.extend(pending.samples);
            self.detail.completed = None;
            return;
        }
        if receipt.is_some() {
            return;
        }
        if let Some(position) = self.pending.iter().position(|pending| pending.id == id) {
            let pending = self.pending.swap_remove(position);
            self.base_ack = self.base_ack.max(id);
            for area in pending.invalidated_detail {
                if let Some(old) = self.detail.offered.remove(&area) {
                    self.detail.offered_pixels -= area.sample_pixels(old.samples_per_cell);
                }
            }
            if pending.area.x == u32::MAX {
                self.overview = true;
                self.displayed = pending.overview_tiles.into_iter().collect();
            } else {
                self.baseline.insert(pending.area, pending.hash);
                self.displayed.insert(pending.area, pending.hash);
            }
        }
    }

    pub fn back_off(&mut self) {
        self.detail.window = (self.detail.window / 2).max(1);
        self.detail.good_acks = 0;
    }

    pub fn dimensions(frame: &Frame) -> (u32, u32) {
        fit(frame.geometry.width, frame.geometry.height, 480)
    }

    pub fn fit_refined(&self, frame: &Frame, request: DetailRequest) -> bool {
        self.overview
            && self.base_ack == self.base_sent
            && self.detail.request == request.id
            && self.detail.pending.is_empty()
            && self.detail_base.as_ref().is_some_and(|base| {
                self.detail.completed.is_some_and(|scene| scene.content == base.content)
                    && base.frame.geometry == frame.geometry
                    && match (&base.frame.damage, &frame.damage) {
                        (Some(old), Some(new)) => old.serial == new.serial,
                        _ => base.frame.pixels.as_raw() == frame.pixels.as_raw(),
                    }
            })
    }

    pub fn ready(&mut self, now: Instant, rtt_ms: u32, window: usize) -> bool {
        let timeout = Duration::from_millis((rtt_ms * 3).clamp(500, 4_000).into());
        self.detail.rtt = rtt_ms;
        let before = self.detail.pending.len();
        self.detail.pending.retain(|p| {
            !p.remaining.is_empty() || now.saturating_duration_since(p.sent) < timeout + p.wire_time
        });
        if before != self.detail.pending.len() {
            self.back_off();
            self.detail.completed = None;
        }
        self.pending.retain(|patch| {
            if now.duration_since(patch.sent) < timeout + patch.wire_time {
                return true;
            }
            // Without an ACK the receiver could have either version of a changed tile.
            if self.displayed.get(&patch.area) != Some(&patch.hash) {
                self.displayed.remove(&patch.area);
                self.baseline.remove(&patch.area);
            }
            false
        });
        let limit = if self.overview { window } else { 1 };
        self.pending.len() < limit && self.next_send.is_none_or(|allowed| now >= allowed)
    }

    pub fn followup_due(&self, now: Instant) -> bool {
        matches!(self.pending.as_slice(), [p] if p.allow_followup
            && self.detail.rtt >= 180 && now.saturating_duration_since(p.sent) >=
                p.wire_time + Duration::from_millis(u64::from(self.detail.rtt / 2)))
            && self.next_send.is_none_or(|allowed| now >= allowed)
    }

    pub fn update_viewport(&mut self, frame: &Frame, detail: Option<DetailRequest>) {
        if let Some(request) = detail.filter(|request| request.id != self.detail.request) {
            if !request.cached() {
                self.detail = Detail::default();
            }
            self.detail.request = request.id;
            self.detail.completed = None;
            self.detail.companion = None;
            if let Some([render_width, render_height]) = request.rendered() {
                let (w, h) = frame.pixels.dimensions();
                let target = request.samples_per_cell(w, h);
                tracing::debug!(
                    render_width,
                    render_height,
                    source_width = w,
                    source_height = h,
                    samples_per_cell = target,
                    "viewer sampling"
                );
                self.detail.pending.retain(|p| {
                    p.remaining.is_empty()
                        || p.samples.iter().any(|(area, s)| {
                            s.samples_per_cell <= target
                                && area.region(w, h).overlaps(request.viewport())
                        })
                });
            }
        }
    }

    pub fn next(
        &mut self,
        frame: &Arc<Frame>,
        focus: (f32, f32),
        generation: u32,
        bps: u32,
        coherent: bool,
        detail: Option<DetailRequest>,
    ) -> Option<Vec<u8>> {
        let retaining = detail.is_some_and(|request| request.retain);
        let followup = self.detail.rtt >= 180
            && detail.is_some_and(|r| r.cached() && r.pipeline)
            && matches!(self.pending.as_slice(), [p] if p.allow_followup);
        self.update_viewport(frame, detail);
        let (width, height) = Self::dimensions(frame);
        if self
            .preview
            .as_ref()
            .is_none_or(|preview| preview.captured != frame.captured)
        {
            let serial = frame.damage.as_ref().map(|d| d.serial);
            let content = serial.unwrap_or_else(|| {
                let mut hasher = DefaultHasher::new();
                frame.pixels.dimensions().hash(&mut hasher);
                frame.pixels.as_raw().hash(&mut hasher);
                hasher.finish()
            });
            match self.preview.as_mut() {
                Some(preview) if preview.content == content && preview.serial == serial => {
                    preview.captured = frame.captured
                }
                _ => {
                    let pixels = resize(frame.pixels.as_ref(), width, height, FilterType::Triangle);
                    self.preview = Some(Preview {
                        serial,
                        captured: frame.captured,
                        stable_since: frame.captured,
                        content,
                        tiles: tile_hashes(&pixels),
                        pixels: Arc::new(pixels),
                    })
                }
            }
        }
        let preview = self.preview.as_ref().unwrap();
        let content = preview.content;
        if followup {
            let base = self.detail_base.as_ref()?;
            // A background animation must not interrupt refinement of a stationary zoomed viewport.
            if base.content == content
                || base.preview.as_raw() == preview.pixels.as_raw()
                || detail
                    .is_some_and(|r| r.zoomed && r.pixels_match(&base.frame.pixels, &frame.pixels))
            {
                return None;
            }
        }
        let (source_width, source_height) = frame.pixels.dimensions();
        let full = Area {
            x: u32::MAX,
            y: 0,
            width,
            height,
        };
        let mut dirty = preview
            .tiles
            .iter()
            .filter(|(area, hash)| self.displayed.get(area) != Some(hash));
        let changed = (coherent && self.overview)
            .then(|| dirty.next().copied())
            .flatten();
        let base_ready =
            self.overview && self.pending.is_empty() && self.base_ack == self.base_sent;
        let mut stale_detail: Vec<_> = if retaining
            && self
                .detail_base
                .as_ref()
                .is_some_and(|base| !base_ready || base.content != content)
        {
            self.detail
                .offered
                .iter()
                .filter_map(|(&area, sample)| {
                    if let Some(d) = frame.damage.as_ref().filter(|d| {
                        base_ready && {
                            self.detail_base
                                .as_ref()
                                .and_then(|b| b.frame.damage.as_ref())
                                .is_some_and(|last| last.serial == d.before)
                        }
                    }) {
                        let touched =
                            d.dirty
                                .iter()
                                .chain(d.moves.iter().map(|m| &m.dst))
                                .any(|r| {
                                    r.x < area.x + area.width
                                        && r.x + r.w > area.x
                                        && r.y < area.y + area.height
                                        && r.y + r.h > area.y
                                });
                        if !touched {
                            return None;
                        }
                    }
                    (tile_hash(&frame.pixels, area) != sample.hash).then_some(area)
                })
                .collect()
        } else {
            Vec::new()
        };
        if let Some(request) = detail.filter(|r| r.cached()) {
            self.detail
                .trim(request, source_width, source_height, &mut stale_detail);
        }
        let native_refresh = !stale_detail.is_empty()
            && changed.is_none_or(|(area, _)| {
                let changed_region = area.region(width, height);
                stale_detail
                    .iter()
                    .any(|tile| !changed_region.overlaps(tile.region(source_width, source_height)))
            });
        // A moved window changes both its old and new positions. Present them in one image.
        let refresh = followup
            || (detail.is_some() && self.pending.is_empty() && self.base_ack != self.base_sent)
            || (retaining && self.detail_base.is_none())
            || native_refresh
            || stale_detail.len() > MAX_INVALIDATIONS
            || changed.is_some_and(|(area, _)| {
                dirty.next().is_some()
                    || self.pending.iter().any(|patch| {
                        patch.area != area && self.displayed.get(&patch.area) != Some(&patch.hash)
                    })
            });
        if let Some(request) = detail.filter(|_| base_ready) {
            if request.retain {
                if !refresh && changed.is_none() {
                    // Fine changes can disappear entirely when scaled to the preview.
                    let base = self.detail_base.as_mut()?;
                    if base.content != content {
                        base.frame = frame.clone();
                        base.content = content;
                    }
                    return self.next_detail(frame, frame, request, generation, bps, content);
                }
                // A coarse tile may cross the zoom boundary. Examine the actual viewport
                // before spending its refinement budget on a background-only update.
                if let Some(base) = self.detail_base.as_ref().filter(|base| {
                    request.zoomed
                        && changed.is_some()
                        && stale_detail.is_empty()
                        && request.pixels_match(&base.frame.pixels, &frame.pixels)
                }) {
                    let preview_due = base.sent.elapsed() >= BACKGROUND_REFRESH;
                    if !preview_due || !base.offered_detail {
                        let source = base.frame.clone();
                        if let Some(packet) =
                            self.next_detail(&source, frame, request, generation, bps, content)
                        {
                            return Some(packet);
                        }
                    }
                    // A high RTT can exceed the background interval. Advancing the base
                    // before this tile is acknowledged would keep resending the first tile.
                    if !preview_due || !self.detail.pending.is_empty() {
                        if preview_due {
                            return self.next_fragment(bps);
                        }
                        return None;
                    }
                }
            } else if !refresh && changed.is_none() {
                if preview.stable_since.elapsed() >= Duration::from_millis(180) {
                    return self.next_detail(frame, frame, request, generation, bps, content);
                }
                return None;
            }
        }
        // When detail is enabled, native tiles are the refinement pass for an unchanged preview.
        if detail.is_some() && self.overview && !refresh && changed.is_none() {
            return None;
        }
        let preview = self.preview.as_ref().unwrap();
        let display = detail
            .and_then(DetailRequest::rendered)
            .unwrap_or([width, height]);
        let size_preview = |image: RgbImage, region_w: u32, region_h: u32| {
            let w = image.width().min(
                (u64::from(region_w) * u64::from(display[0]) / u64::from(width)).max(1) as u32,
            );
            let h = image.height().min(
                (u64::from(region_h) * u64::from(display[1]) / u64::from(height)).max(1) as u32,
            );
            if (w, h) == image.dimensions() {
                image
            } else {
                resize(&image, w, h, FilterType::Triangle)
            }
        };
        let (area, hash, image) = if self.overview && !refresh {
            let (area, hash) = if let Some((area, hash)) = changed {
                (!self.pending.iter().any(|patch| patch.area == area)).then_some((area, hash))?
            } else {
                *preview
                    .tiles
                    .iter()
                    .filter(|(area, hash)| {
                        self.baseline.get(area) != Some(hash)
                            && !self.pending.iter().any(|patch| patch.area == *area)
                    })
                    .min_by_key(|(area, _)| {
                        let dx = (area.x + area.width / 2) as f32 - width as f32 * focus.0;
                        let dy = (area.y + area.height / 2) as f32 - height as f32 * focus.1;
                        (dx * dx + dy * dy) as u32
                    })?
            };
            let tile = crop_imm(
                preview.pixels.as_ref(),
                area.x,
                area.y,
                area.width,
                area.height,
            )
            .to_image();
            (area, hash, size_preview(tile, area.width, area.height))
        } else {
            let (w, h) = fit_viewer(
                width,
                height,
                if coherent && bps >= 100_000 { 320 } else { 200 },
                Some(display),
            );
            (
                full,
                0,
                resize(preview.pixels.as_ref(), w, h, FilterType::Triangle),
            )
        };
        let overview_tiles = if area == full {
            self.overview = false;
            self.pending.clear();
            self.baseline.clear();
            if coherent {
                preview.tiles.clone()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let quality = if bps < 30_000 { 32.0 } else { 48.0 };
        // Leave room for transport overhead in a short transmission on a slow link.
        // Native refinement has its own budget and still reaches source resolution.
        let preview_limit = if followup {
            (bps as usize / 80).saturating_sub(128).clamp(320, 900)
        } else if retaining || bps < 128_000 {
            (bps as usize / 40)
                .saturating_sub(180)
                .clamp(320, MAX_PATCH)
        } else {
            MAX_PATCH
        };
        let (mut compressed, _) = encode(&image, quality, preview_limit);
        let mut wire_area = area;
        if area == full
            && base_ready
            && detail.is_some_and(|r| r.cached() && r.pipeline)
            && stale_detail.len() <= MAX_INVALIDATIONS
        {
            if let Some(rect) = self
                .detail_base
                .as_ref()
                .and_then(|base| changed_bounds(&base.preview, &preview.pixels))
            {
                let region = crop_imm(
                    preview.pixels.as_ref(),
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                )
                .to_image();
                let region = size_preview(region, rect.width, rect.height);
                let (data, _) = encode(&region, quality, preview_limit);
                if data.len() < compressed.len() {
                    wire_area = rect;
                    compressed = data;
                }
            }
        }
        let motion = self
            .detail_base
            .as_ref()
            .filter(|_| {
                base_ready
                    && area == full
                    && display[0] >= width
                    && display[1] >= height
                    && detail.is_some_and(|r| r.cached() && r.pipeline)
                    && stale_detail.len() <= MAX_INVALIDATIONS
            })
            .and_then(|base| {
                crate::movement::encode(
                    &base.frame,
                    frame,
                    &base.preview,
                    &preview.pixels,
                    compressed.len(),
                )
            });
        let reference = self.base_ack;
        let next_preview = preview.pixels.clone();
        self.id = self.id.wrapping_add(1).max(1);
        self.base_sent = self.id;
        let mut invalidated_detail = Vec::new();
        let mut kind = u32::from(area == full);
        if retaining {
            invalidated_detail = if detail.is_some_and(DetailRequest::cached)
                && stale_detail.len() > MAX_INVALIDATIONS
            {
                kind = MASKED_OVERVIEW;
                stale_detail
            } else if stale_detail.len() <= MAX_INVALIDATIONS {
                kind = if area == full {
                    RETAINING_OVERVIEW
                } else {
                    RETAINING_TILE
                };
                stale_detail
            } else {
                self.detail.offered.keys().copied().collect()
            };
            for tile in &invalidated_detail {
                self.detail.delivered.remove(tile);
            }
            self.detail.pending.clear();
            self.detail.completed = None;
        } else if area == full {
            self.detail = Detail::default();
        } else {
            self.detail.pending.clear();
            self.detail.completed = None;
            let updated = area.region(width, height);
            self.detail
                .delivered
                .retain(|tile, _| !updated.overlaps(tile.region(source_width, source_height)));
        }
        if motion.is_some() {
            kind = 8;
            wire_area = full;
        } else if area == full && wire_area != full {
            // The cropped image commits every difference from the acknowledged base at once.
            // Keep full-scene ACK bookkeeping so a lost receipt triggers an independent overview.
            kind = RETAINING_TILE;
        }
        let mut payload = Vec::with_capacity(28 + compressed.len());
        let x = if wire_area == full { 0 } else { wire_area.x };
        for value in [
            generation,
            self.id,
            x,
            wire_area.y,
            wire_area.width,
            wire_area.height,
            kind,
        ] {
            payload.extend_from_slice(&value.to_le_bytes());
        }
        // Retaining base packets prefix the WebP with a count and source-pixel tile keys.
        if kind == MASKED_OVERVIEW {
            let columns = source_width.div_ceil(DETAIL_TILE);
            let count = columns * source_height.div_ceil(DETAIL_TILE);
            let mut mask = vec![0u8; count.div_ceil(8) as usize];
            for area in &invalidated_detail {
                let index = area.y / DETAIL_TILE * columns + area.x / DETAIL_TILE;
                mask[(index / 8) as usize] |= 1 << (index % 8);
            }
            payload.extend_from_slice(&mask);
        } else if matches!(kind, RETAINING_OVERVIEW | RETAINING_TILE | 8) {
            payload.extend_from_slice(&(invalidated_detail.len() as u32).to_le_bytes());
            for tile in &invalidated_detail {
                let index = tile.y * source_width + tile.x;
                payload.extend_from_slice(&index.to_le_bytes());
            }
        }
        if let Some(delta) = motion {
            payload.extend_from_slice(&reference.to_le_bytes());
            payload.extend_from_slice(&delta);
        } else {
            payload.extend_from_slice(&compressed);
        }
        let now = self.pace(payload.len(), bps);
        self.detail_base = retaining.then(|| DetailBase {
            frame: frame.clone(),
            preview: next_preview,
            content,
            sent: now,
            offered_detail: false,
        });
        self.pending.push(Pending {
            id: self.id,
            area,
            hash,
            sent: now,
            overview_tiles,
            invalidated_detail,
            wire_time: wire_time(payload.len(), bps),
            // An independent overview fences off a late tile or move at the viewer. Discarding
            // the superseded receipt prevents the host from advancing to a stale reference.
            allow_followup: base_ready && detail.is_some_and(|r| r.cached() && r.pipeline),
        });
        Some(payload)
    }

    fn next_detail(
        &mut self,
        source: &Frame,
        current: &Frame,
        request: DetailRequest,
        generation: u32,
        bps: u32,
        content: u64,
    ) -> Option<Vec<u8>> {
        let scene = DetailScene {
            content,
            window: current.focused_window,
            mouse: current.mouse_radius(),
        };
        let (width, height) = source.pixels.dimensions();
        let target = request.samples_per_cell(width, height);
        if target == 0 {
            // A whole cache cell occupies less than one display pixel. The overview covers it.
            return None;
        }
        if let Some(packet) = self.next_fragment(bps) {
            return Some(packet);
        }
        let pipeline = request.cached() && request.pipeline;
        let narrow = request.narrow_link(bps);
        let intermediate = request.progressive
            && request.zoomed
            && pipeline
            && target >= 104
            && (narrow || self.detail.rtt >= 160);
        let window = if pipeline {
            // Keep an independent coverage tile in flight while the preceding
            // tile's receipt crosses the uplink. The byte pacer still spaces both.
            let floor = if intermediate && self.detail.rtt < 650 {
                2
            } else {
                1
            };
            self.detail.window.max(floor)
        } else {
            1
        };
        if self.detail.pending.len() >= window || self.detail.completed == Some(scene) {
            return None;
        }
        let (left, top, right, bottom) = request.pixel_bounds(width, height);
        let cached = request.cached();
        let stride = if cached {
            DETAIL_TILE
        } else {
            DETAIL_TILE * request.step(width, height)
        };
        let center = ((left + right) / 2, (top + bottom) / 2);
        let mut areas = Vec::new();
        for y in (top / stride * stride..bottom.min(height)).step_by(stride as usize) {
            for x in (left / stride * stride..right.min(width)).step_by(stride as usize) {
                areas.push(Area {
                    x,
                    y,
                    width: stride.min(width - x),
                    height: stride.min(height - y),
                });
            }
        }
        let mut ranked = areas
            .into_iter()
            .filter_map(|area| {
                let rectangle = area.region(width, height);
                let near_mouse = scene.mouse.is_some_and(|region| region.overlaps(rectangle));
                let in_window = scene
                    .window
                    .is_some_and(|region| region.overlaps(rectangle));
                if !request.zoomed && !near_mouse && !in_window {
                    return None;
                }
                let distance = (area.x + area.width / 2).abs_diff(center.0).pow(2)
                    + (area.y + area.height / 2).abs_diff(center.1).pow(2);
                let band = if request.zoomed && distance <= stride.pow(2) {
                    0
                } else if near_mouse {
                    1
                } else if in_window {
                    2
                } else {
                    3
                };
                let contrast = if intermediate && band != 0 {
                    fine_contrast(&source.pixels, area)
                } else {
                    1
                };
                Some((area, (band, std::cmp::Reverse(contrast), distance)))
            })
            .collect::<Vec<_>>();
        ranked.sort_unstable_by_key(|(_, priority)| *priority);
        let eligible = |area: Area, samples: u32| {
            if self
                .detail
                .pending
                .iter()
                .any(|p| p.samples.iter().any(|(cell, _)| *cell == area))
            {
                return false;
            }
            if cached
                && self
                    .detail
                    .delivered
                    .get(&area)
                    .is_some_and(|s| s.samples_per_cell >= samples)
            {
                // Called only after changed offered cells have been invalidated on the base.
                return false;
            }
            if cached && source.captured == current.captured {
                return true;
            }
            let hash = tile_hash(&source.pixels, area);
            !self
                .detail
                .delivered
                .get(&area)
                .is_some_and(|s| s.hash == hash && s.samples_per_cell >= samples)
                && !(request.retain
                    && (self
                        .detail
                        .offered
                        .get(&area)
                        .is_some_and(|s| s.hash != hash)
                        || (source.captured != current.captured
                            && tile_hash(&current.pixels, area) != hash)))
        };
        // Keep text strokes at 3/4 density for the coverage pass. Refine nearby
        // cells immediately and use one bounded update for as many new cells as fit.
        let coverage = |band| {
            if intermediate && band != 0 {
                target * 3 / 4
            } else {
                target
            }
        };
        let paired = self.detail.companion.take().and_then(|tile| {
            ranked
                .iter()
                .find(|(area, _)| *area == tile)
                .and_then(|(area, (band, _, _))| {
                    let samples = coverage(*band);
                    eligible(*area, samples).then_some((*area, samples))
                })
        });
        let first_pass = ranked.iter().find_map(|(area, (band, contrast, _))| {
            let samples = coverage(*band);
            (contrast.0 > 0 && eligible(*area, samples)).then_some((*area, samples))
        });
        let Some((first, samples)) = paired.or(first_pass).or_else(|| {
            ranked
                .iter()
                .find_map(|(area, _)| eligible(*area, target).then_some((*area, target)))
        }) else {
            self.detail.completed = Some(scene);
            return None;
        };
        // Legacy receivers use the wire stride as their cache quality.
        let samples = self
            .detail
            .offered
            .get(&first)
            .filter(|_| cached && request.rendered().is_none())
            .map_or(samples, |old| samples.max(old.samples_per_cell));
        let step = if cached {
            // Actual encoded dimensions can fall between two wire strides.
            1 << (DETAIL_TILE / samples).min(8).ilog2()
        } else {
            request.step(width, height)
        };
        // Cache identity uses a fixed source grid at every zoom. Batch adjacent cells
        // into one WebP when every cell in the batch needs the same refinement.
        let mut area = first;
        let mut batch_image = None;
        let covering = samples < target;
        let mut neighbor = None;
        if cached {
            let visible: HashSet<_> = ranked.iter().map(|(area, _)| *area).collect();
            let can_batch = |batch: Area| {
                batch != first
                    && batch.cells().all(|cell| {
                        visible.contains(&cell)
                            && eligible(cell, samples)
                            && self
                                .detail
                                .offered
                                .get(&cell)
                                .is_none_or(|old| old.samples_per_cell <= samples)
                    })
            };
            if covering {
                // Pair the tile with actual strokes on the other side of a seam.
                // Distance from the center alone can split a line across the cell boundary.
                for adjacent_x in [first.x.checked_sub(stride), first.x.checked_add(stride)]
                    .into_iter()
                    .flatten()
                {
                    let Some((tile, _)) = ranked
                        .iter()
                        .find(|(tile, _)| tile.x == adjacent_x && tile.y == first.y)
                    else {
                        continue;
                    };
                    let seam = first.x.max(adjacent_x);
                    let reach = 48.min(seam).min(width - seam);
                    if eligible(*tile, samples) && reach > 0 {
                        let strip = |x| Area {
                            x,
                            y: first.y,
                            width: reach,
                            height: first.height,
                        };
                        let score = fine_contrast(&source.pixels, strip(seam - reach))
                            .min(fine_contrast(&source.pixels, strip(seam)));
                        if score > 0 && neighbor.is_none_or(|(_, previous)| score > previous) {
                            neighbor = Some((*tile, score));
                        }
                    }
                }
            }
            let group = |across: u32, down: u32| {
                let w = DETAIL_TILE * across;
                let h = DETAIL_TILE * down;
                // Grow the cheaper pass outward. A line spanning two grid
                // cells can then arrive together even across an aligned batch boundary.
                let x = if across > 1
                    && let Some((tile, _)) = neighbor
                {
                    if tile.x < first.x {
                        first.x.saturating_sub(w - stride)
                    } else {
                        first.x
                    }
                } else if covering {
                    first.x.saturating_sub(if first.x + stride / 2 < center.0 {
                        w - stride
                    } else {
                        0
                    })
                } else {
                    first.x / w * w
                };
                let y = if covering {
                    first.y.saturating_sub(if first.y + stride / 2 < center.1 {
                        h - stride
                    } else {
                        0
                    })
                } else {
                    first.y / h * h
                };
                let within_view = |start: u32, extent, low, high: u32| {
                    let min = low / stride * stride;
                    let max = (high.div_ceil(stride) * stride)
                        .saturating_sub(extent)
                        .max(min);
                    start.clamp(min, max)
                };
                let (x, y) = if covering {
                    (
                        within_view(x, w, left, right),
                        within_view(y, h, top, bottom),
                    )
                } else {
                    (x, y)
                };
                Area {
                    x,
                    y,
                    width: w.min(width - x),
                    height: h.min(height - y),
                }
            };
            if step == 1 && pipeline {
                // Adjacent text often shares glyphs and colors. One bounded WebP and receipt
                // can upgrade several cached cells, including at intermediate display densities.
                let batches: &[(u32, u32)] = if covering {
                    &[(4, 2), (4, 1), (3, 2), (3, 1), (2, 1), (2, 2), (1, 2)]
                } else {
                    &[(2, 2), (2, 1), (1, 2)]
                };
                for &(across, down) in batches {
                    let candidate = group(across, down);
                    if !can_batch(candidate) {
                        continue;
                    }
                    let limit = if covering && across >= 3 {
                        2400
                    } else if (covering && across > 1) || candidate.cells().count() == 4 {
                        1950
                    } else {
                        NARROW_DETAIL_LIMIT
                    };
                    if covering && candidate.cells().all(|cell| eligible(cell, target)) {
                        let image =
                            sample_area(&source.pixels, candidate, candidate.sampled(target));
                        if let Some(bytes) = small_lossless(&image, limit) {
                            area = candidate;
                            batch_image = Some((bytes, image.dimensions()));
                            break;
                        }
                    }
                    let image = sample_area(&source.pixels, candidate, candidate.sampled(samples));
                    let encoder =
                        webp::Encoder::from_rgb(image.as_raw(), image.width(), image.height());
                    let bytes = encoder.encode_lossless();
                    if bytes.len() <= limit {
                        area = candidate;
                        batch_image = Some((bytes.to_vec(), image.dimensions()));
                        break;
                    }
                    if covering {
                        let bytes = encoder.encode(64.0);
                        if bytes.len() <= limit {
                            area = candidate;
                            batch_image = Some((bytes.to_vec(), image.dimensions()));
                            break;
                        }
                    }
                    // A photo or noisy region is unlikely to fit even as a pair.
                    if !covering && bytes.len() > 2 * limit {
                        break;
                    }
                }
            } else {
                let mut span = step;
                while span > 1 {
                    let candidate = group(span, span);
                    if can_batch(candidate) {
                        area = candidate;
                        break;
                    }
                    span /= 2;
                }
            }
        }
        self.detail.companion = neighbor
            .map(|(tile, _)| tile)
            .filter(|tile| !area.cells().any(|part| part == *tile));
        let target_dimensions = if request.rendered().is_some() {
            area.sampled(samples)
        } else {
            (area.width.div_ceil(step), area.height.div_ceil(step))
        };
        let upgrade = pipeline && self.detail.offered.contains_key(&first);
        let mut parts = VecDeque::new();
        let (compressed, dimensions) = if let Some(encoded) = batch_image {
            encoded
        } else if covering {
            let full = sample_area(&source.pixels, area, area.sampled(target));
            if let Some(bytes) = small_lossless(&full, NARROW_DETAIL_LIMIT) {
                (bytes, full.dimensions())
            } else {
                let image = sample_area(&source.pixels, area, target_dimensions);
                if let Some(bytes) = native_detail(&image, NARROW_DETAIL_LIMIT) {
                    (bytes, image.dimensions())
                } else {
                    encode_regions(&image, 0, 0, NARROW_DETAIL_LIMIT, &mut parts);
                    (Vec::new(), image.dimensions())
                }
            }
        } else {
            let image = sample_area(&source.pixels, area, target_dimensions);
            if narrow || upgrade {
                let limit = if narrow {
                    NARROW_DETAIL_LIMIT
                } else {
                    MAX_PATCH
                };
                encode_regions(&image, 0, 0, limit, &mut parts);
                (Vec::new(), image.dimensions())
            } else {
                encode_detail(&image)
            }
        };
        let actual_samples = if pipeline {
            (dimensions.0 * DETAIL_TILE / area.width)
                .min(dimensions.1 * DETAIL_TILE / area.height)
                .clamp(1, target)
        } else {
            samples
        };
        if let Some([render_width, render_height]) = request.rendered() {
            tracing::trace!(
                render_width,
                render_height,
                x = area.x,
                y = area.y,
                tile_width = area.width,
                tile_height = area.height,
                encoded_width = dimensions.0,
                encoded_height = dimensions.1,
                target,
                samples = actual_samples,
                bps,
                "detail encoded"
            );
        }
        let sample = |cell: Area| {
            (
                cell,
                DetailSample {
                    hash: tile_hash(&source.pixels, cell),
                    samples_per_cell: actual_samples,
                },
            )
        };
        let samples: Vec<_> = if cached {
            area.cells().map(sample).collect()
        } else {
            vec![sample(area)]
        };
        self.id = self.id.wrapping_add(1).max(1);
        let mut payload = Vec::with_capacity(36 + compressed.len());
        for value in [
            generation,
            self.id,
            area.x,
            area.y,
            area.width,
            area.height,
            if pipeline {
                7
            } else if cached {
                CACHED_DETAIL
            } else {
                2
            },
            self.base_ack,
            request.id,
        ] {
            payload.extend_from_slice(&value.to_le_bytes());
        }
        if cached {
            payload.extend_from_slice(&step.to_le_bytes());
        }
        let mut packets = VecDeque::new();
        if pipeline {
            let count = parts.len().max(1) as u32;
            if parts.is_empty() {
                parts.push_back((0, 0, compressed));
            }
            for (index, (x, y, bytes)) in parts.into_iter().enumerate() {
                let mut packet = payload.clone();
                for field in [dimensions.0, dimensions.1, index as u32, count, x, y] {
                    packet.extend_from_slice(&field.to_le_bytes());
                }
                packet.extend_from_slice(&bytes);
                packets.push_back(packet);
            }
        } else {
            payload.extend_from_slice(&compressed);
            packets.push_back(payload);
        }
        let payload = packets.pop_front()?;
        let sent = self.pace(payload.len(), bps);
        if request.retain {
            for &(cell, sample) in &samples {
                // A lost receipt can leave a sharper copy on the viewer after a zoom-out.
                if self.detail.offered.get(&cell).is_some_and(|old| {
                    old.hash == sample.hash && old.samples_per_cell >= sample.samples_per_cell
                }) {
                    continue;
                }
                if let Some(old) = self.detail.offered.insert(cell, sample) {
                    self.detail.offered_pixels -= cell.sample_pixels(old.samples_per_cell);
                }
                self.detail.offered_pixels += cell.sample_pixels(sample.samples_per_cell);
            }
            if let Some(base) = &mut self.detail_base {
                base.offered_detail = true;
            }
        }
        self.detail.pending.push(PendingDetail {
            id: self.id,
            base: self.base_ack,
            generation,
            scoped: pipeline,
            dimensions,
            remaining: packets,
            sent,
            wire_time: wire_time(payload.len(), bps),
            samples,
        });
        Some(payload)
    }

    fn next_fragment(&mut self, bps: u32) -> Option<Vec<u8>> {
        let pending = self
            .detail
            .pending
            .iter_mut()
            .find(|p| !p.remaining.is_empty())?;
        let packet = pending.remaining.pop_front()?;
        pending.sent = Instant::now();
        pending.wire_time = wire_time(packet.len(), bps);
        self.pace(packet.len(), bps);
        Some(packet)
    }

    fn pace(&mut self, bytes: usize, bps: u32) -> Instant {
        let now = Instant::now();
        let minimum_gap = if bps > 128_000 { 16 } else { 60 };
        self.next_send = Some(now + wire_time(bytes, bps).max(Duration::from_millis(minimum_gap)));
        now
    }
}

fn wire_time(bytes: usize, bps: u32) -> Duration {
    Duration::from_millis((bytes as u64 + 180) * 8_000 / u64::from(bps.max(1)))
}

fn changed_bounds(previous: &RgbImage, current: &RgbImage) -> Option<Area> {
    let (w, h) = current.dimensions();
    if previous.dimensions() != (w, h) || w == 0 || h == 0 {
        return None;
    }
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
    let stride = w as usize * 3;
    let previous_rows = previous.as_raw().chunks_exact(stride);
    for (y, (old, new)) in previous_rows
        .zip(current.as_raw().chunks_exact(stride))
        .enumerate()
    {
        if old == new {
            continue;
        }
        let first = old.iter().zip(new).position(|(a, b)| a != b)?;
        let last = old.iter().zip(new).rposition(|(a, b)| a != b)?;
        left = left.min((first / 3) as u32);
        right = right.max((last / 3) as u32 + 1);
        top = top.min(y as u32);
        bottom = y as u32 + 1;
    }
    if right == 0 {
        return None;
    }
    // Include neighbouring pixels to cover the filtered edge of the previous lossy preview.
    left = left.saturating_sub(8);
    top = top.saturating_sub(8);
    right = (right + 8).min(w);
    bottom = (bottom + 8).min(h);
    let area = Area {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    };
    (area.width * area.height < w * h / 2).then_some(area)
}

fn tile_hashes(pixels: &RgbImage) -> Vec<(Area, u64)> {
    let (width, height) = pixels.dimensions();
    let mut tiles = Vec::new();
    for y in (0..height).step_by(TILE as usize) {
        for x in (0..width).step_by(TILE as usize) {
            let area = Area {
                x,
                y,
                width: TILE.min(width - x),
                height: TILE.min(height - y),
            };
            tiles.push((area, tile_hash(pixels, area)));
        }
    }
    tiles
}

fn tile_hash(pixels: &RgbImage, area: Area) -> u64 {
    let mut hash = DefaultHasher::new();
    for row in area.y..area.y + area.height {
        let start = ((row * pixels.width() + area.x) * 3) as usize;
        hash.write(&pixels.as_raw()[start..start + (area.width * 3) as usize]);
    }
    hash.finish()
}

fn sample_area(source: &RgbImage, area: Area, target: (u32, u32)) -> RgbImage {
    let tile = crop_imm(source, area.x, area.y, area.width, area.height);
    if target == (area.width, area.height) {
        tile.to_image()
    } else {
        resize(&*tile, target.0, target.1, FilterType::Triangle)
    }
}

fn fine_contrast(image: &RgbImage, area: Area) -> usize {
    // A short, sparse luma scan finds glyph strokes and thin borders. The
    // overview already carries smooth regions, so they can wait for refinement.
    let mut transitions = 0usize;
    let value = |x, y| i32::from(image.get_pixel(x, y)[1]);
    for y in (area.y..area.y + area.height).step_by(4) {
        for x in (area.x + 1..area.x + area.width - 1).step_by(3) {
            let left = value(x - 1, y);
            let right = value(x + 1, y);
            let center = value(x, y);
            if (center * 2 - left - right).abs() >= 72 {
                transitions += 1;
            }
        }
    }
    // Keep the ordering stable within broad buckets instead of favoring noise.
    match transitions {
        0 => 0,
        1..=11 => 1,
        12..=39 => 2,
        _ => 3,
    }
}

fn small_lossless(image: &RgbImage, limit: usize) -> Option<Vec<u8>> {
    let bytes =
        webp::Encoder::from_rgb(image.as_raw(), image.width(), image.height()).encode_lossless();
    (bytes.len() <= limit).then(|| bytes.to_vec())
}

fn native_detail(image: &RgbImage, limit: usize) -> Option<Vec<u8>> {
    let encoder = webp::Encoder::from_rgb(image.as_raw(), image.width(), image.height());
    let lossless = encoder.encode_lossless();
    if lossless.len() <= limit {
        return Some(lossless.to_vec());
    }
    for quality in [88.0, 65.0] {
        let data = encoder.encode(quality);
        if data.len() <= limit {
            return Some(data.to_vec());
        }
    }
    None
}

fn encode_detail(image: &RgbImage) -> (Vec<u8>, (u32, u32)) {
    native_detail(image, MAX_PATCH).map_or_else(
        || encode(image, 45.0, MAX_PATCH),
        |data| (data, image.dimensions()),
    )
}

fn encode_regions(
    image: &RgbImage,
    x: u32,
    y: u32,
    limit: usize,
    parts: &mut VecDeque<(u32, u32, Vec<u8>)>,
) {
    if let Some(data) = native_detail(image, limit) {
        parts.push_back((x, y, data));
        return;
    }
    let (w, h) = image.dimensions();
    let horizontal = w >= h;
    let extent = if horizontal { w } else { h };
    for (start, len) in [(0, extent / 2), (extent / 2, extent - extent / 2)] {
        let (dx, dy, sw, sh) = if horizontal {
            (start, 0, len, h)
        } else {
            (0, start, w, len)
        };
        encode_regions(
            &crop_imm(image, dx, dy, sw, sh).to_image(),
            x + dx,
            y + dy,
            limit,
            parts,
        );
    }
}

fn encode(image: &RgbImage, quality: f32, limit: usize) -> (Vec<u8>, (u32, u32)) {
    let mut pixels = image.clone();
    loop {
        let data = webp::Encoder::from_rgb(pixels.as_raw(), pixels.width(), pixels.height())
            .encode(quality);
        if data.len() <= limit || pixels.width().max(pixels.height()) <= 16 {
            return (data.to_vec(), pixels.dimensions());
        }
        pixels = resize(
            &pixels,
            (pixels.width() * 3 / 4).max(1),
            (pixels.height() * 3 / 4).max(1),
            FilterType::Triangle,
        );
    }
}

pub fn fit(width: u32, height: u32, limit: u32) -> (u32, u32) {
    let longest = u64::from(width.max(height).max(1));
    let edge = u64::from(limit).min(longest);
    (
        ((u64::from(width) * edge / longest) as u32).max(2) & !1,
        ((u64::from(height) * edge / longest) as u32).max(2) & !1,
    )
}

pub fn fit_viewer(width: u32, height: u32, limit: u32, rendered: Option<[u32; 2]>) -> (u32, u32) {
    let longest = u64::from(width.max(height));
    let limit = rendered.map_or(limit, |[w, h]| {
        u64::from(limit)
            .min(longest * u64::from(w) / u64::from(width))
            .min(longest * u64::from(h) / u64::from(height)) as u32
    });
    fit(width, height, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Geometry;
    use image::Rgb;

    fn pipeline_fixture(pixels: RgbImage) -> (Arc<Frame>, DetailRequest) {
        let (width, height) = pixels.dimensions();
        (
            Arc::new(Frame {
                geometry: Geometry {
                    left: 0,
                    top: 0,
                    width,
                    height,
                    revision: 1,
                    source: crate::screen::AUTO_DISPLAY,
                },
                pixels: pixels.into(),
                damage: None,
                captured: Instant::now(),
                cursor: None,
                console_desktop: None,
                cursor_shape: None,
                activity: None,
                focused_window: None,
            }),
            DetailRequest {
                id: 1,
                zoomed: true,
                retain: true,
                cache: true,
                pipeline: true,
                reading_strip: false,
                progressive: false,
                render_size: None,
                left: 0.,
                top: 0.,
                right: 1.,
                bottom: 1.,
            },
        )
    }

    fn field(packet: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap())
    }

    fn detail_ack(p: &mut Patches, data: &[u8]) {
        p.receipt(
            field(data, 4),
            Some((
                field(data, 0),
                field(data, 28),
                field(data, 40),
                field(data, 44),
            )),
        );
    }

    #[test]
    fn fit_handoff_waits_for_acknowledged_detail_of_the_current_view() {
        let (frame, mut request) = pipeline_fixture(RgbImage::from_pixel(128, 128, Rgb([24, 55, 96])));
        request.render_size = Some([96, 96]);
        let mut patches = Patches::default();
        let next = |p: &mut Patches| p.next(&frame, (0.5, 0.5), 1, 480_000, true, Some(request));

        let base = next(&mut patches).unwrap();
        assert!(!patches.fit_refined(&frame, request));
        patches.acknowledge(field(&base, 4));
        let tile = next(&mut patches).unwrap();
        assert_eq!(field(&tile, 52), 1);
        assert!(!patches.fit_refined(&frame, request));
        detail_ack(&mut patches, &tile);
        assert!(next(&mut patches).is_none());
        assert!(patches.fit_refined(&frame, request));

        let newer_request = DetailRequest { id: request.id + 1, ..request };
        assert!(!patches.fit_refined(&frame, newer_request));
        let (changed, _) = pipeline_fixture(RgbImage::from_pixel(128, 128, Rgb([9, 8, 7])));
        assert!(!patches.fit_refined(&changed, request));
        patches.reset(false);
        assert!(!patches.fit_refined(&frame, request));
    }

    #[test]
    fn compact_viewport_requires_a_valid_id_geometry_and_bounds() {
        let mut packet = b"RV".to_vec();
        packet.extend_from_slice(&42u32.to_le_bytes());
        packet.push(1);
        for field in [
            4320,
            2432,
            0.25f32.to_bits(),
            0,
            0.75f32.to_bits(),
            1f32.to_bits(),
        ] {
            packet.extend_from_slice(&field.to_le_bytes());
        }
        let view = DetailRequest::from_compact(&packet).unwrap();
        assert_eq!(view.id, 42);
        assert!(view.zoomed && view.progressive);
        assert_eq!(view.viewport().center(), (0.5, 0.5));
        assert_eq!(view.rendered(), Some([4320, 2432]));
        assert!(DetailRequest::from_compact(&packet[..30]).is_none());
        packet[15..19].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(DetailRequest::from_compact(&packet).is_none());
    }

    #[test]
    fn reading_strip_is_scoped_paced_and_never_marks_a_tile_complete() {
        let (frame, mut view) = pipeline_fixture(RgbImage::from_fn(768, 512, |x, _| {
            Rgb([if x % 6 < 3 { 245 } else { 20 }; 3])
        }));
        view.reading_strip = true;
        view.progressive = true;
        view.render_size = Some([768, 512]);
        let mut p = Patches::default();
        let now = Instant::now();
        let base = p
            .next(&frame, (0.5, 0.5), 7, 32_000, true, Some(view))
            .unwrap();
        assert!(
            p.reading_strip(&frame, view, 7, 32_000, now, true)
                .is_none()
        );
        p.acknowledge(field(&base, 4));
        let debt = now + Duration::from_millis(700);
        p.next_send = Some(debt);
        assert!(
            p.reading_strip(&frame, view, 7, 32_000, now, false)
                .is_none()
        );
        assert!(
            p.reading_strip(
                &frame,
                DetailRequest {
                    reading_strip: false,
                    ..view
                },
                7,
                32_000,
                now,
                true
            )
            .is_none()
        );
        let first = p.reading_strip(&frame, view, 7, 32_000, now, true).unwrap();
        assert!(first.len() <= 910);
        assert_eq!(
            (
                field(&first, 0),
                field(&first, 4),
                field(&first, 24),
                field(&first, 28)
            ),
            (7, view.id, 9, field(&base, 4))
        );
        assert_eq!(
            (
                field(&first, 8),
                field(&first, 12),
                field(&first, 16),
                field(&first, 20)
            ),
            (256, 220, 256, 72)
        );
        let decoded = webp::Decoder::new(&first[40..]).decode().unwrap();
        assert_eq!((decoded.width(), decoded.height()), (256, 72));
        assert_eq!(p.next_send, Some(debt + wire_time(first.len(), 32_000)));
        assert!(
            p.detail.delivered.is_empty()
                && p.detail.offered.is_empty()
                && p.detail.pending.is_empty()
        );
        let later = now + Duration::from_secs(2);
        assert!(
            p.reading_strip(&frame, view, 7, 32_000, later, true)
                .is_none()
        );
        view.id += 1;
        assert!(
            p.reading_strip(&frame, view, 7, 32_000, now, true)
                .is_none()
        );
        let (changed, _) = pipeline_fixture(RgbImage::new(768, 512));
        assert!(
            p.reading_strip(&changed, view, 7, 32_000, later, true)
                .is_none()
        );
        let bounds = Area {
            x: 256,
            y: 128,
            width: 256,
            height: 256,
        };
        for cell in bounds.cells() {
            p.detail.delivered.insert(
                cell,
                DetailSample {
                    hash: tile_hash(&frame.pixels, cell),
                    samples_per_cell: 128,
                },
            );
        }
        view.id += 1;
        assert!(
            p.reading_strip(&frame, view, 7, 32_000, later, true)
                .is_none()
        );
        // A pan to a new area still receives normal full-detail packets.
        view.id += 1;
        view.left = 0.75;
        let tile = p
            .next(&frame, (0.9, 0.5), 7, 32_000, true, Some(view))
            .unwrap();
        assert_eq!(field(&tile, 24), 7);
    }

    #[test]
    fn settled_reading_strip_can_precede_its_matching_base_receipt() {
        let (frame, mut view) = pipeline_fixture(RgbImage::new(640, 480));
        view.reading_strip = true;
        view.progressive = true;
        view.render_size = Some([1280, 960]);
        let mut patches = Patches::default();
        let first = patches
            .next(&frame, (0.5, 0.5), 9, 25_000, true, Some(view))
            .unwrap();
        let now = Instant::now();
        assert!(
            patches
                .reading_strip(&frame, view, 9, 25_000, now, true)
                .is_none()
        );
        patches.acknowledge(field(&first, 4));

        let (updated, _) = pipeline_fixture(RgbImage::from_pixel(640, 480, Rgb([200, 50, 40])));
        let next = patches
            .next(&updated, (0.5, 0.5), 9, 25_000, true, Some(view))
            .unwrap();
        assert_ne!(patches.base_ack, field(&next, 4));
        assert!(
            patches
                .reading_strip(&updated, view, 9, 25_000, now, false)
                .is_none()
        );
        let strip = patches
            .reading_strip(&updated, view, 9, 25_000, now, true)
            .unwrap();
        assert_eq!(field(&strip, 28), field(&next, 4));
        let decoded = webp::Decoder::new(&strip[40..]).decode().unwrap();
        assert_eq!(&decoded[..3], &[200, 50, 40]);
    }

    #[test]
    fn cached_neighbors_upgrade_together_at_the_measured_density() {
        let (frame, mut request) = pipeline_fixture(RgbImage::from_fn(256, 256, |x, _| {
            Rgb([if x % 6 < 3 { 240 } else { 12 }; 3])
        }));
        let mut p = Patches::default();
        let next = |p: &mut Patches, r| p.next(&frame, (0.5, 0.5), 1, 32_000, true, Some(r));
        request.render_size = Some([64, 64]);
        let base = next(&mut p, request).unwrap();
        p.acknowledge(field(&base, 4));
        for (id, size, bottom, expected_y, expected_height) in [
            (1, 64, 1.0, 0, 256),
            (2, 192, 1.0, 0, 256),
            (3, 256, 0.5, 0, 128),
            (4, 256, 1.0, 128, 128),
        ] {
            request.id = id;
            request.render_size = Some([size, size]);
            request.bottom = bottom;
            let packet = next(&mut p, request).unwrap();
            assert_eq!((field(&packet, 8), field(&packet, 12)), (0, expected_y));
            assert_eq!(
                (field(&packet, 16), field(&packet, 20)),
                (256, expected_height)
            );
            let image = webp::Decoder::new(&packet[64..]).decode().unwrap();
            assert_eq!(
                (image.width(), image.height()),
                (size, size * expected_height / 256)
            );
            assert_eq!(field(&packet, 52), 1);
            detail_ack(&mut p, &packet);
            assert!(next(&mut p, request).is_none());
        }
    }

    #[test]
    fn narrow_link_covers_outer_cells_before_full_refinement() {
        let (frame, mut request) = pipeline_fixture(RgbImage::from_fn(640, 640, |x, y| {
            if x < 128 && y < 128 {
                let value = (x + y * 128).wrapping_mul(0x45d9f3b);
                let value = (value ^ (value >> 16)).wrapping_mul(0x45d9f3b);
                return Rgb((value ^ (value >> 16)).to_le_bytes()[..3]
                    .try_into()
                    .unwrap());
            }
            let shade = if (x + y) % 6 < 3 { 235 } else { 18 };
            Rgb([shade; 3])
        }));
        let mut patches = Patches::default();
        request.render_size = Some([640, 640]);
        request.progressive = true;
        let next = |patches: &mut Patches| {
            patches.next(&frame, (0.5, 0.5), 1, 25_000, true, Some(request))
        };
        let overview = next(&mut patches).unwrap();
        patches.acknowledge(field(&overview, 4));
        let mut saw_coverage = false;
        let mut saw_refinement = false;
        let corner = Area {
            x: 0,
            y: 0,
            width: 128,
            height: 128,
        };
        for _ in 0..128 {
            let Some(tile) = next(&mut patches) else {
                break;
            };
            assert_eq!(field(&tile, 24), 7);
            assert!(tile.len() <= 2400 + 64);
            if field(&tile, 48) + 1 == field(&tile, 52) {
                detail_ack(&mut patches, &tile);
            }
            if let Some(cached) = patches.detail.delivered.get(&corner) {
                saw_coverage |= cached.samples_per_cell == 96;
                saw_refinement |= cached.samples_per_cell == 128;
            }
        }
        assert!(
            saw_coverage && saw_refinement,
            "coverage={saw_coverage}, refined={saw_refinement}"
        );
        assert_eq!(patches.detail.delivered.len(), 25);
        assert!(
            patches
                .detail
                .delivered
                .values()
                .all(|tile| tile.samples_per_cell == 128)
        );
        request.id += 1;
        request.left = 0.25;
        assert!(
            patches
                .next(&frame, (0.7, 0.5), 1, 25_000, true, Some(request))
                .is_none()
        );
    }

    #[test]
    fn measured_viewport_refines_within_the_same_wire_stride_and_reuses_sharper_cells() {
        let (frame, mut request) = pipeline_fixture(RgbImage::new(1280, 720));
        request.right = 0.1;
        request.bottom = 0.17;
        request.render_size = Some([576, 324]);
        let next = |p: &mut Patches, r| p.next(&frame, (0., 0.), 1, 160_000, true, Some(r));
        let mut p = Patches::default();
        let base = next(&mut p, request).unwrap();
        p.acknowledge(field(&base, 4));
        for (id, size, wanted) in [
            (1, [576, 324], 57),
            (2, [639, 359], 63),
            (3, [2560, 1440], 128),
        ] {
            request.id = id;
            request.render_size = Some(size);
            let packet = next(&mut p, request).unwrap();
            assert_eq!(field(&packet, 24), 7);
            assert_eq!(field(&packet, 36), if wanted == 128 { 1 } else { 2 });
            assert_eq!((field(&packet, 40), field(&packet, 44)), (wanted, wanted));
            let image = webp::Decoder::new(&packet[64..]).decode().unwrap();
            assert_eq!((image.width(), image.height()), (wanted, wanted));
            detail_ack(&mut p, &packet);
            assert!(next(&mut p, request).is_none());
        }
        request.id += 1;
        request.render_size = Some([300, 169]);
        assert!(next(&mut p, request).is_none());
        request.render_size = Some([4, 2]);
        assert_eq!(request.samples_per_cell(1280, 720), 0);
        let mut tiny = Patches::default();
        let overview = next(&mut tiny, request).unwrap();
        let image = webp::Decoder::new(&overview[32..]).decode().unwrap();
        assert_eq!((image.width(), image.height()), (2, 2));
        tiny.acknowledge(field(&overview, 4));
        assert!(next(&mut tiny, request).is_none());
        request.render_size = Some([0, 10]);
        assert!(request.rendered().is_none());
        request.render_size = None;
        assert_eq!(request.samples_per_cell(1280, 720), 128);
    }

    #[test]
    fn one_independent_followup_can_replace_an_unacknowledged_change() {
        let (initial, request) = pipeline_fixture(RgbImage::new(256, 128));
        let (changed, _) =
            pipeline_fixture(RgbImage::from_pixel(256, 128, image::Rgb([0, 200, 10])));
        let mut p = Patches::default();
        let next =
            |p: &mut Patches, f: &Arc<Frame>| p.next(f, (0.5, 0.5), 1, 32_000, true, Some(request));
        let first = next(&mut p, &initial).unwrap();
        assert!(!p.followup_due(Instant::now() + Duration::from_secs(1)));
        p.acknowledge(field(&first, 4));
        let outstanding = next(&mut p, &changed).unwrap();
        let due = p.pending[0].sent + p.pending[0].wire_time + Duration::from_millis(160);
        assert!(!p.ready(due, 300, 1));
        assert!(p.followup_due(due));
        assert!(next(&mut p, &changed).is_none());
        // Return to the original content. Either image might be on the phone.
        let latest = next(&mut p, &initial).unwrap();
        assert_eq!(field(&latest, 24), RETAINING_OVERVIEW);
        let decoded = webp::Decoder::new(&latest[32..]).decode().unwrap();
        assert!(decoded.iter().all(|v| *v < 5));
        assert!(!p.followup_due(due + Duration::from_secs(1)));
        p.acknowledge(field(&outstanding, 4));
        assert_eq!(p.base_ack, field(&first, 4));
        p.acknowledge(field(&latest, 4));
        assert_eq!(p.base_ack, field(&latest, 4));
        assert_eq!(p.displayed, p.preview.unwrap().tiles.into_iter().collect());
    }

    #[test]
    fn sparse_motion_crossing_tiles_commits_both_positions_and_recovers_a_lost_ack() {
        let desktop = |marker: u32| {
            RgbImage::from_fn(480, 270, |x, y| {
                let p = if (150..172).contains(&y) && (marker..marker + 18).contains(&x) {
                    [240, 0, 240]
                } else if (130..190).contains(&y) {
                    [30; 3]
                } else {
                    [(x ^ y) as u8, (x * 37) as u8, (y * 17) as u8]
                };
                image::Rgb(p)
            })
        };
        let (old, request) = pipeline_fixture(desktop(30));
        let (new, _) = pipeline_fixture(desktop(230));
        let mut p = Patches::default();
        let next = |p: &mut Patches, frame: &Arc<Frame>| {
            p.next(frame, (0.5, 0.5), 1, 24_000, true, Some(request))
                .unwrap()
        };
        let first = next(&mut p, &old);
        assert!(first.len() <= 32 + 420);
        p.acknowledge(field(&first, 4));
        let change = next(&mut p, &new);
        assert_eq!(field(&change, 24), RETAINING_TILE);
        let (x, y) = (field(&change, 8), field(&change, 12));
        assert!(
            x <= 30 && x + field(&change, 16) >= 248 && y <= 150 && y + field(&change, 20) >= 172
        );
        let pixels = webp::Decoder::new(&change[32..]).decode().unwrap();
        let decoded = RgbImage::from_raw(pixels.width(), pixels.height(), pixels.to_vec()).unwrap();
        let read = |sx, sy| {
            decoded
                .get_pixel(
                    (sx - x) * decoded.width() / field(&change, 16),
                    (sy - y) * decoded.height() / field(&change, 20),
                )
                .0
        };
        assert!(read(39, 160)[0] < 60);
        assert!(read(239, 160)[0] > 180);
        let sent = p.pending[0].sent;
        assert!(!p.ready(sent + Duration::from_millis(500), 100, 1));
        assert!(p.ready(sent + Duration::from_secs(2), 100, 1));
        let repair = next(&mut p, &new);
        assert_eq!(field(&repair, 24), RETAINING_OVERVIEW);
        p.acknowledge(field(&change, 4));
        assert_eq!(p.base_ack, field(&first, 4));
        p.acknowledge(field(&repair, 4));
        assert_eq!(p.displayed, p.preview.unwrap().tiles.into_iter().collect());
    }

    #[test]
    fn lost_move_receipt_forces_a_self_contained_repair() {
        let old = RgbImage::from_fn(256, 128, |x, y| Rgb([x as u8, y as u8, (x ^ y) as u8]));
        let new = RgbImage::from_fn(256, 128, |x, y| *old.get_pixel(x, (y + 120) % 128));
        let (mut before, request) = pipeline_fixture(old);
        let (mut after, _) = pipeline_fixture(new);
        let moves = [(0, 8, 120), (120, 0, 8)]
            .map(|(sy, y, h)| crate::screen::PixelMove {
                sx: 0,
                sy,
                dst: crate::screen::PixelRect { x: 0, y, w: 256, h },
            })
            .to_vec();
        Arc::get_mut(&mut before).unwrap().damage = Some(crate::screen::Damage {
            before: 0,
            serial: 1,
            moves: vec![],
            dirty: vec![],
        });
        Arc::get_mut(&mut after).unwrap().damage = Some(crate::screen::Damage {
            before: 1,
            serial: 2,
            moves,
            dirty: vec![],
        });
        let mut p = Patches::default();
        let next = |p: &mut Patches, f: &Arc<Frame>| {
            p.next(f, (0.5, 0.5), 1, 128_000, true, Some(request))
                .unwrap()
        };
        let base = next(&mut p, &before);
        p.acknowledge(field(&base, 4));
        let moved = next(&mut p, &after);
        assert_eq!(field(&moved, 24), 8);
        assert_eq!(field(&moved, 32), field(&base, 4));
        assert!(p.ready(Instant::now() + Duration::from_secs(3), 250, 1));
        let repair = next(&mut p, &after);
        assert_eq!(field(&repair, 24), RETAINING_OVERVIEW);
        p.acknowledge(field(&moved, 4));
        assert_ne!(p.base_ack, field(&moved, 4));
        p.acknowledge(field(&repair, 4));
        assert_eq!(p.base_ack, field(&repair, 4));
    }

    #[test]
    fn scoped_window_reorders_retries_and_preserves_cached_gestures() {
        let (frame, mut request) = pipeline_fixture(RgbImage::new(1536, 128));
        let mut p = Patches::default();
        let next = |p: &mut Patches, r| p.next(&frame, (0.5, 0.5), 23, 128_000, true, Some(r));
        let base = next(&mut p, request).unwrap();
        p.acknowledge(field(&base, 4));
        let first = next(&mut p, request).unwrap();
        assert_eq!(field(&first, 24), 7);
        for receipt in [
            None,
            Some((22, 1, 256, 128)),
            Some((23, 0, 256, 128)),
            Some((23, 1, 3, 128)),
        ] {
            p.receipt(field(&first, 4), receipt);
            assert!(next(&mut p, request).is_none());
        }
        detail_ack(&mut p, &first);
        let second = next(&mut p, request).unwrap();
        let third = next(&mut p, request).unwrap();
        assert_ne!(field(&second, 8), field(&third, 8));
        assert!(next(&mut p, request).is_none());
        detail_ack(&mut p, &third);
        detail_ack(&mut p, &second);
        assert_eq!(p.detail.window, 3);
        let packets: Vec<_> = (0..3).map(|_| next(&mut p, request).unwrap()).collect();
        for pkt in &packets {
            detail_ack(&mut p, pkt);
        }
        assert_eq!(p.detail.window, 4);
        request.id += 1;
        request.left = 0.4;
        assert!(next(&mut p, request).is_none());

        let (frame, request) = pipeline_fixture(RgbImage::new(256, 128));
        let mut p = Patches::default();
        let next = |p: &mut Patches| {
            p.next(&frame, (0.5, 0.5), 7, 32_000, true, Some(request))
                .unwrap()
        };
        let base = next(&mut p);
        p.acknowledge(field(&base, 4));
        let lost = next(&mut p);
        p.detail.window = 4;
        assert!(p.ready(Instant::now() + Duration::from_secs(4), 300, 1));
        assert_eq!(p.detail.window, 2);
        let retry = next(&mut p);
        assert_ne!(field(&lost, 4), field(&retry, 4));
        detail_ack(&mut p, &lost);
        assert!(p.detail.delivered.is_empty());
        detail_ack(&mut p, &retry);
        assert!(p.detail.delivered.contains_key(&Area {
            x: field(&retry, 8),
            y: 0,
            width: 128,
            height: 128
        }));
    }

    #[test]
    fn oversized_detail_refines_to_native_resolution_in_bounded_parts() {
        let mut state: u32 = 17;
        let pixels = RgbImage::from_fn(128, 128, |_, _| {
            Rgb(std::array::from_fn(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (state >> 24) as u8
            }))
        });
        let (frame, request) = pipeline_fixture(pixels);
        let mut p = Patches::default();
        let next = |p: &mut Patches| {
            p.next(&frame, (0.5, 0.5), 9, 32_000, true, Some(request))
                .unwrap()
        };
        let base = next(&mut p);
        p.acknowledge(field(&base, 4));
        let preview = next(&mut p);
        assert!(field(&preview, 40) < 128);
        detail_ack(&mut p, &preview);
        assert!(
            p.detail
                .delivered
                .values()
                .all(|s| s.samples_per_cell < DETAIL_TILE)
        );
        let first = next(&mut p);
        let n = field(&first, 52);
        assert!((2..=64).contains(&n));
        let mut covered = vec![false; 128 * 128];
        for (idx, packet) in std::iter::once(first.clone())
            .chain((1..n).map(|_| next(&mut p)))
            .enumerate()
        {
            assert_eq!(
                (field(&packet, 40), field(&packet, 44), field(&packet, 48)),
                (128, 128, idx as u32)
            );
            assert!(packet.len() <= 64 + MAX_PATCH);
            let part = webp::Decoder::new(&packet[64..]).decode().unwrap();
            let (x, y) = (field(&packet, 56), field(&packet, 60));
            for row in y..y + part.height() {
                for col in x..x + part.width() {
                    assert!(!std::mem::replace(
                        &mut covered[(row * 128 + col) as usize],
                        true
                    ));
                }
            }
        }
        assert!(covered.into_iter().all(|b| b));
        detail_ack(&mut p, &first);
        assert!(
            p.detail
                .delivered
                .values()
                .all(|s| s.samples_per_cell == DETAIL_TILE)
        );
        assert!(
            p.next(&frame, (0.5, 0.5), 9, 32_000, true, Some(request))
                .is_none()
        );
    }

    #[test]
    fn wait_for_overview_and_allow_distinct_tiles_in_flight() {
        let frame = Arc::new(Frame {
            geometry: Geometry {
                left: 0,
                top: 0,
                width: 320,
                height: 160,
                revision: 1,
                source: crate::screen::AUTO_DISPLAY,
            },
            pixels: RgbImage::from_pixel(320, 160, Rgb([22, 182, 130])).into(),
            damage: None,
            captured: Instant::now(),
            cursor: None,
            console_desktop: None,
            cursor_shape: None,
            activity: None,
            focused_window: None,
        });
        let mut patches = Patches::default();
        let focus = (0.6, 0.5);
        patches.next(&frame, focus, 1, 100_000, true, None).unwrap();
        assert!(!patches.ready(patches.next_send.unwrap(), 300, 3));
        patches.acknowledge(1);
        assert!(patches.ready(patches.next_send.unwrap(), 300, 3));

        patches.next(&frame, focus, 1, 100_000, true, None).unwrap();
        assert!(!patches.ready(patches.next_send.unwrap(), 300, 1));
        assert!(patches.ready(patches.next_send.unwrap(), 300, 3));
        patches.next(&frame, focus, 1, 100_000, true, None).unwrap();
        assert_ne!(
            patches.pending[0].area.x + patches.pending[0].area.y * 320,
            patches.pending[1].area.x + patches.pending[1].area.y * 320
        );
        patches.acknowledge(3);
        patches.acknowledge(2);
        assert_eq!(patches.baseline.len(), 2);
    }

    #[test]
    fn moved_window_replaces_old_and_new_positions_together() {
        let captured = Instant::now();
        let mut frame = Arc::new(Frame {
            geometry: Geometry {
                left: 0,
                top: 0,
                width: 240,
                height: 160,
                revision: 1,
                source: crate::screen::AUTO_DISPLAY,
            },
            pixels: RgbImage::new(240, 160).into(),
            damage: None,
            captured,
            cursor: None,
            console_desktop: None,
            cursor_shape: None,
            activity: None,
            focused_window: None,
        });
        Arc::make_mut(&mut Arc::get_mut(&mut frame).unwrap().pixels).put_pixel(
            50,
            40,
            Rgb([250, 200, 200]),
        );
        let mut patches = Patches::default();
        let focus = (0.5, 0.5);
        let is_overview = |payload: &[u8]| payload[24] == 1;
        assert!(is_overview(
            &patches.next(&frame, focus, 1, 24_000, true, None).unwrap()
        ));
        patches.acknowledge(1);

        let updated = Arc::get_mut(&mut frame).unwrap();
        updated.captured += Duration::from_millis(100);
        Arc::make_mut(&mut updated.pixels).put_pixel(52, 40, Rgb([250, 200, 200]));
        assert!(!is_overview(
            &patches.next(&frame, focus, 1, 24_000, true, None).unwrap()
        ));

        let updated = Arc::get_mut(&mut frame).unwrap();
        updated.captured += Duration::from_millis(100);
        Arc::make_mut(&mut updated.pixels).put_pixel(50, 40, Rgb([0, 0, 0]));
        Arc::make_mut(&mut updated.pixels).put_pixel(52, 40, Rgb([0, 0, 0]));
        Arc::make_mut(&mut updated.pixels).put_pixel(165, 40, Rgb([250, 200, 200]));
        assert!(is_overview(
            &patches.next(&frame, focus, 1, 24_000, true, None).unwrap()
        ));
        patches.acknowledge(2);
        assert!(!patches.ready(patches.next_send.unwrap(), 300, 3));
        patches.acknowledge(3);
        assert!(patches.ready(patches.next_send.unwrap(), 300, 3));
        assert_eq!(
            patches.displayed,
            patches.preview.unwrap().tiles.into_iter().collect()
        );
    }

    #[test]
    fn quiet_screen_sends_source_detail_for_mouse_then_focused_window() {
        let frame = Arc::new(Frame {
            geometry: Geometry {
                left: 0,
                top: 0,
                width: 512,
                height: 256,
                revision: 1,
                source: crate::screen::AUTO_DISPLAY,
            },
            pixels: RgbImage::from_pixel(512, 256, Rgb([245, 220, 215])).into(),
            damage: None,
            captured: Instant::now() - Duration::from_secs(1),
            cursor: Some((0.12, 0.22)),
            console_desktop: None,
            cursor_shape: None,
            activity: None,
            focused_window: Some(Region {
                left: 0.5,
                top: 0.0,
                right: 0.75,
                bottom: 1.0,
            }),
        });
        let request = DetailRequest {
            id: 17,
            zoomed: false,
            retain: false,
            cache: false,
            pipeline: false,
            reading_strip: false,
            progressive: false,
            render_size: None,
            left: 0.0,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
        };
        let mut patches = Patches::default();
        let next = |patches: &mut Patches| {
            patches.next(&frame, (0.5, 0.5), 3, 24_000, true, Some(request))
        };
        let field = |payload: &[u8], offset: usize| {
            u32::from_le_bytes(payload[offset..offset + 4].try_into().unwrap())
        };
        let overview = next(&mut patches).unwrap();
        assert_eq!(field(&overview, 24), 1);
        patches.acknowledge(1);

        let mouse = next(&mut patches).unwrap();
        assert_eq!(field(&mouse, 24), 2);
        assert_eq!(field(&mouse, 28), 1);
        assert_eq!(field(&mouse, 32), 17);
        assert_eq!(field(&mouse, 8), 0);
        assert_eq!(field(&mouse, 12), 0);
        let decoded = webp::Decoder::new(&mouse[36..]).decode().unwrap();
        assert_eq!((decoded.width(), decoded.height()), (128, 128));
        assert!(next(&mut patches).is_none());
        patches.acknowledge(2);

        let first_window_tile = next(&mut patches).unwrap();
        assert_eq!(field(&first_window_tile, 8), 256);
        patches.acknowledge(3);
        let second_window_tile = next(&mut patches).unwrap();
        assert_eq!(field(&second_window_tile, 8), 256);
        assert_ne!(
            field(&first_window_tile, 12),
            field(&second_window_tile, 12)
        );
        patches.acknowledge(4);
        assert!(next(&mut patches).is_none());
    }

    #[test]
    fn cached_pan_zoom_and_edits_send_only_missing_or_underresolved_cells() {
        let make_frame = |edit| {
            let mut pixels = RgbImage::new(2048, 256);
            if edit {
                pixels.put_pixel(150, 45, Rgb([255; 3]));
            }
            Arc::new(Frame {
                geometry: Geometry {
                    left: 0,
                    top: 0,
                    width: 2048,
                    height: 256,
                    revision: 1,
                    source: crate::screen::AUTO_DISPLAY,
                },
                pixels: pixels.into(),
                damage: None,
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
            })
        };
        let view = |id, left, right| DetailRequest {
            id,
            zoomed: true,
            retain: true,
            cache: true,
            pipeline: false,
            reading_strip: false,
            progressive: false,
            render_size: None,
            left,
            right,
            top: 0.,
            bottom: 0.5,
        };
        let field = |packet: &[u8], offset| {
            u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap())
        };
        let next =
            |p: &mut Patches, f: &Arc<Frame>, r| p.next(f, (0.5, 0.5), 1, 32_000, true, Some(r));
        let drain = |p: &mut Patches, f: &Arc<Frame>, r| {
            let mut sent = Vec::new();
            while let Some(packet) = next(p, f, r) {
                assert_eq!(field(&packet, 24), 5);
                let area = Area {
                    x: field(&packet, 8),
                    y: field(&packet, 12),
                    width: field(&packet, 16),
                    height: field(&packet, 20),
                };
                sent.extend(area.cells().map(|a| (a.x, a.y, field(&packet, 36))));
                p.acknowledge(field(&packet, 4));
                assert!(sent.len() <= 32);
            }
            sent.sort_unstable();
            sent
        };
        let mut p = Patches::default();
        let frame = make_frame(false);
        let first = view(1, 0., 0.1875);
        let pan = view(2, 0.0625, 0.25);
        let fit = DetailRequest {
            zoomed: false,
            bottom: 1.,
            ..view(3, 0., 1.)
        };
        let base = next(&mut p, &frame, first).unwrap();
        p.acknowledge(field(&base, 4));
        assert_eq!(
            drain(&mut p, &frame, first),
            [(0, 0, 1), (128, 0, 1), (256, 0, 1)]
        );
        let edge = next(&mut p, &frame, pan).unwrap();
        assert_eq!((field(&edge, 8), field(&edge, 36)), (384, 1));
        assert!(next(&mut p, &frame, fit).is_none());
        p.acknowledge(field(&edge, 4)); // the phone accepts the in-flight tile after the gesture
        let zoomed_out = drain(&mut p, &frame, fit);
        assert_eq!(zoomed_out.len(), 28);
        assert!(
            zoomed_out
                .iter()
                .all(|&(x, y, step)| (x >= 512 || y > 0) && step == 4)
        );
        assert!(drain(&mut p, &frame, view(4, 0., 0.1875)).is_empty());
        assert_eq!(
            drain(&mut p, &frame, view(5, 0.1875, 0.3125)),
            [(512, 0, 1)]
        );

        let edited = make_frame(true);
        let away = view(6, 0.1875, 0.3125);
        let delta = next(&mut p, &edited, away).unwrap();
        assert_eq!(field(&delta, 28), 1);
        assert_eq!(field(&delta, 32), 128);
        p.acknowledge(field(&delta, 4));
        assert!(drain(&mut p, &edited, away).is_empty());
        assert_eq!(drain(&mut p, &edited, view(7, 0., 0.1875)), [(128, 0, 1)]);
    }

    #[test]
    fn cache_pressure_evicts_offscreen_cells_and_large_edits_keep_unaffected_cells() {
        let (width, height) = (4096, 2176);
        let all = Area {
            x: 0,
            y: 0,
            width,
            height,
        };
        let request = DetailRequest {
            id: 1,
            zoomed: true,
            retain: true,
            cache: true,
            pipeline: false,
            reading_strip: false,
            progressive: false,
            render_size: None,
            left: 0.375,
            top: 0.375,
            right: 0.625,
            bottom: 0.625,
        };
        let frame = Arc::new(Frame {
            geometry: Geometry {
                left: 0,
                top: 0,
                width,
                height,
                revision: 1,
                source: crate::screen::AUTO_DISPLAY,
            },
            pixels: RgbImage::new(width, height).into(),
            damage: None,
            captured: Instant::now(),
            cursor: None,
            console_desktop: None,
            cursor_shape: None,
            activity: None,
            focused_window: None,
        });
        let mut p = Patches::default();
        let next = |p: &mut Patches, f: &Arc<Frame>| {
            p.next(f, (0.5, 0.5), 1, 100_000, true, Some(request))
                .unwrap()
        };
        next(&mut p, &frame);
        p.acknowledge(1);
        for cell in all.cells() {
            let sample = DetailSample {
                hash: tile_hash(&frame.pixels, cell),
                samples_per_cell: DETAIL_TILE,
            };
            p.detail.offered.insert(cell, sample);
            p.detail.delivered.insert(cell, sample);
            p.detail.offered_pixels += cell.sample_pixels(DETAIL_TILE);
        }
        let field = |packet: &[u8], offset| {
            u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap())
        };
        let trimmed = next(&mut p, &frame);
        assert_eq!(field(&trimmed, 24), RETAINING_OVERVIEW);
        assert!(
            p.pending[0]
                .invalidated_detail
                .iter()
                .all(|a| !a.region(width, height).overlaps(request.viewport()))
        );
        p.acknowledge(field(&trimmed, 4));
        assert!(p.detail.offered_pixels <= CACHE_PIXELS);

        let keep = *p.detail.delivered.keys().next().unwrap();
        let mut pixels = frame.pixels.as_ref().clone();
        for &a in p.detail.delivered.keys().filter(|&&a| a != keep) {
            pixels.put_pixel(a.x, a.y, Rgb([255; 3]));
        }
        let edited = Arc::new(Frame {
            pixels: pixels.into(),
            damage: None,
            geometry: frame.geometry,
            captured: Instant::now(),
            cursor: None,
            console_desktop: None,
            cursor_shape: None,
            activity: None,
            focused_window: None,
        });
        let dense = next(&mut p, &edited);
        assert_eq!(field(&dense, 24), MASKED_OVERVIEW);
        assert!(dense.len() <= 4096);
        let columns = width.div_ceil(DETAIL_TILE);
        for area in p.detail.offered.keys() {
            let index = area.y / DETAIL_TILE * columns + area.x / DETAIL_TILE;
            assert_eq!(
                dense[28 + (index / 8) as usize] & (1 << (index % 8)) != 0,
                *area != keep
            );
        }
        p.acknowledge(field(&dense, 4));
        assert_eq!(p.detail.offered.len(), 1);
        assert!(p.detail.delivered.contains_key(&keep));
    }

    #[test]
    fn preview_tile_crossing_the_zoom_edge_keeps_unchanged_native_pixels() {
        let make_frame = |edited| {
            let mut pixels = RgbImage::new(512, 256);
            if edited {
                pixels.put_pixel(120, 65, Rgb([255; 3]));
            }
            Arc::new(Frame {
                geometry: Geometry {
                    left: 0,
                    top: 0,
                    width: 512,
                    height: 256,
                    revision: 1,
                    source: crate::screen::AUTO_DISPLAY,
                },
                pixels: pixels.into(),
                damage: None,
                captured: Instant::now(),
                cursor: None,
                console_desktop: None,
                cursor_shape: None,
                activity: None,
                focused_window: None,
            })
        };
        let request = DetailRequest {
            id: 1,
            zoomed: true,
            retain: true,
            cache: false,
            pipeline: false,
            reading_strip: false,
            progressive: false,
            render_size: None,
            left: 0.31,
            top: 0.20,
            right: 0.49,
            bottom: 0.45,
        };
        let next = |patches: &mut Patches, frame: &Arc<Frame>| {
            patches
                .next(frame, (0.4, 0.33), 1, 100_000, true, Some(request))
                .unwrap()
        };
        let field = |packet: &[u8], offset| {
            u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap())
        };
        let mut patches = Patches::default();
        let initial = make_frame(false);
        next(&mut patches, &initial);
        patches.acknowledge(1);
        // The edit is outside the native tile, but inside its overlapping preview tile.
        let edited = make_frame(true);
        let detail = next(&mut patches, &edited);
        assert_eq!(field(&detail, 24), 2);
        assert_eq!(field(&detail, 8), 128);
        patches.acknowledge(2);
        patches.detail_base.as_mut().unwrap().sent -= BACKGROUND_REFRESH;
        let delta = next(&mut patches, &edited);
        assert_eq!(field(&delta, 24), RETAINING_TILE);
        assert_eq!(field(&delta, 28), 0);
        patches.acknowledge(3);
        assert_eq!(patches.detail.delivered.len(), 1);
        assert!(
            patches
                .next(&edited, (0.4, 0.33), 1, 100_000, true, Some(request))
                .is_none()
        );
    }

    #[test]
    fn background_updates_keep_detail_and_retry_unacknowledged_invalidations() {
        let capture = Instant::now();
        let frame = |offset, edit: Option<(u32, u32)>| {
            let mut pixels = RgbImage::new(512, 256);
            if offset > 0 {
                pixels.put_pixel(35, 15, Rgb([255, 255, 255]));
                pixels.put_pixel(35, 220, Rgb([255, 255, 255]));
            }
            if let Some((x, y)) = edit {
                pixels.put_pixel(x + 40, y + 65, Rgb([255, 0, 0]));
                pixels.put_pixel(20, 30, Rgb([255, 255, 255]));
            }
            Arc::new(Frame {
                geometry: Geometry {
                    left: 0,
                    top: 0,
                    width: 512,
                    height: 256,
                    revision: 1,
                    source: crate::screen::AUTO_DISPLAY,
                },
                pixels: pixels.into(),
                damage: None,
                captured: capture + Duration::from_millis(offset),
                cursor: None,
                console_desktop: None,
                cursor_shape: None,
                activity: None,
                focused_window: None,
            })
        };
        let request = DetailRequest {
            id: 7,
            zoomed: true,
            retain: true,
            cache: false,
            pipeline: false,
            reading_strip: false,
            progressive: false,
            render_size: None,
            left: 0.32,
            top: 0.2,
            right: 0.68,
            bottom: 0.45,
        };
        let next = |patches: &mut Patches, frame: &Arc<Frame>| {
            patches
                .next(frame, (0.5, 0.325), 1, 100_000, true, Some(request))
                .unwrap()
        };
        let field = |packet: &[u8], offset| {
            u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap())
        };
        let mut patches = Patches::default();
        let initial = frame(0, None);
        assert_eq!(field(&next(&mut patches, &initial), 24), RETAINING_OVERVIEW);
        patches.acknowledge(1);

        let background = frame(100, None);
        let first = next(&mut patches, &background);
        assert_eq!(field(&first, 24), 2);
        patches.detail_base.as_mut().unwrap().sent -= BACKGROUND_REFRESH;
        assert!(
            patches
                .next(&background, (0.5, 0.325), 1, 100_000, true, Some(request))
                .is_none(),
            "a background update must wait for the visible tile's acknowledgement"
        );
        patches.acknowledge(2);
        let background_overview = next(&mut patches, &background);
        assert_eq!(field(&background_overview, 24), RETAINING_OVERVIEW);
        assert_eq!(field(&background_overview, 28), 0);
        patches.acknowledge(3);

        let second = next(&mut patches, &background);
        assert_eq!(field(&second, 24), 2);
        assert_ne!(field(&first, 8), field(&second, 8));
        let edited = frame(200, Some((field(&second, 8), field(&second, 12))));
        let changed = next(&mut patches, &edited);
        assert_eq!(field(&changed, 24), RETAINING_OVERVIEW);
        assert_eq!(field(&changed, 28), 1);
        let key = field(&second, 8) + 512 * field(&second, 12);
        assert_eq!(field(&changed, 32), key);
        assert!(patches.ready(Instant::now() + Duration::from_secs(2), 300, 1));
        let retry = next(&mut patches, &edited);
        assert_eq!(field(&retry, 28), 1);
        assert_eq!(field(&retry, 32), key);
        patches.acknowledge(field(&retry, 4));
        assert_eq!(patches.detail.delivered.len(), 1);
        assert_eq!(patches.detail.offered.len(), 1);
    }
}
