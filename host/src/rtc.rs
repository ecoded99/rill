use crate::{
    input::{HeldInput, Input, InputResult},
    patches::{self, DetailRequest, Patches},
    screen::{Frame, Geometry, Region, Screen},
};
use anyhow::{Context, Result, ensure};
use image::imageops::{FilterType, crop_imm, overlay, resize};
use libwebrtc::{
    native::yuv_helper::abgr_to_i420, peer_connection_factory::native::PeerConnectionFactoryExt,
    prelude::*, rtp_parameters::DegradationPreference, stats::RtcStats,
    video_source::native::NativeVideoSource,
};
use rill_protocol::{
    AdaptiveProfile, Device, IceServer as RelayIceServer, Profile, Role, StreamMode, token,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    net::IpAddr,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

struct Lease {
    session: String,
}

#[derive(Default)]
struct Leases {
    active: HashMap<String, Lease>,
    versions: HashMap<String, u64>,
    controller_device: Option<String>,
    held: HeldInput,
    last_input: Option<Instant>,
}

impl Leases {
    fn activate(&mut self, device: &Device, session: &str, serial: u64, gate: &PeerGate) -> bool {
        if gate.closed() || self
            .versions
            .get(&device.id)
            .is_some_and(|previous| *previous >= serial)
        {
            return false;
        }
        self.versions.insert(device.id.clone(), serial);
        if device.role == Role::Control {
            if let Some(previous) = self.controller_device.as_ref() {
                self.active.remove(previous);
            }
            self.controller_device = Some(device.id.clone());
            self.held.release();
            self.last_input = None;
        }
        self.active.insert(
            device.id.clone(),
            Lease {
                session: session.into(),
            },
        );
        true
    }

    fn active(&self, device: &Device, session: &str) -> bool {
        self.active
            .get(&device.id)
            .is_some_and(|lease| lease.session == session)
    }

    fn controls(&self, device: &Device, session: &str) -> bool {
        device.role == Role::Control
            && self.controller_device.as_deref() == Some(device.id.as_str())
            && self.active(device, session)
    }

    fn release(&mut self, device: &Device, session: &str) {
        if self.active(device, session) {
            self.active.remove(&device.id);
            if self.controller_device.as_deref() == Some(device.id.as_str()) {
                self.controller_device = None;
                self.held.release();
                self.last_input = None;
            }
        }
    }
}

#[cfg(test)]
#[test]
fn active_viewer_and_superseded_controller_cannot_control() {
    let device = |id: &str, role| Device {
        id: id.into(), label: id.into(), public_key: String::new(), role,
    };
    let viewer = device("viewer", Role::View);
    let controller = device("controller", Role::Control);
    let replacement = device("replacement", Role::Control);
    let mut leases = Leases::default();
    let gate = PeerGate::default();
    assert!(leases.activate(&viewer, "view", 1, &gate));
    assert!(!leases.controls(&viewer, "view"));
    assert!(leases.activate(&controller, "initial", 1, &gate));
    assert!(!leases.controls(&controller, "wrong"));
    assert!(leases.controls(&controller, "initial"));
    assert!(leases.activate(&replacement, "new", 1, &gate));
    assert!(!leases.controls(&controller, "initial"));
    assert!(leases.controls(&replacement, "new"));
}

#[derive(Default)]
struct PeerGate {
    revoked: Arc<AtomicBool>,
    overflowed: AtomicBool,
}

impl PeerGate {
    fn closed(&self) -> bool {
        self.revoked.load(Ordering::Acquire) || self.overflowed.load(Ordering::Acquire)
    }

    fn enqueue(&self, sender: &mpsc::Sender<(Channel, ClientMessage)>, channel: Channel, message: ClientMessage) {
        if !self.closed() && matches!(sender.try_send((channel, message)), Err(mpsc::error::TrySendError::Full(_)))
            && channel == Channel::Control {
            self.overflowed.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
#[test]
fn reliable_overflow_is_terminal_even_after_queue_drains() {
    let (tx, mut rx) = mpsc::channel(1);
    let gate = PeerGate::default();
    gate.enqueue(&tx, Channel::Fast, ClientMessage::Deactivate);
    gate.enqueue(&tx, Channel::Fast, ClientMessage::Deactivate);
    assert!(!gate.closed());
    gate.enqueue(&tx, Channel::Control, ClientMessage::Deactivate);
    assert!(gate.closed());
    assert!(rx.try_recv().is_ok());
    gate.enqueue(&tx, Channel::Control, ClientMessage::Activate { serial: 2, independent_patches: true, fit_handoff: false, cursor_shape: false });
    assert!(rx.try_recv().is_err());
}

#[cfg(test)]
#[test]
fn revoked_peer_cannot_reacquire_lease_with_queued_activation() {
    let device = Device { id: "controller".into(), label: "Controller".into(), public_key: String::new(), role: Role::Control };
    let gate = PeerGate::default();
    let mut leases = Leases::default();
    assert!(leases.activate(&device, "old", 1, &gate));
    gate.revoked.store(true, Ordering::Release);
    leases.release(&device, "old");
    leases.versions.remove(&device.id);
    assert!(!leases.activate(&device, "old", 2, &gate));
    let new_authorization = PeerGate::default();
    assert!(leases.activate(&device, "new", 1, &new_authorization));
}

struct Peer {
    device: Device,
    pc: PeerConnection,
    gate: Arc<PeerGate>,
}

pub struct Rtc {
    factory: PeerConnectionFactory,
    peers: Mutex<HashMap<String, Peer>>,
    authorizations: Mutex<HashMap<String, Arc<AtomicBool>>>,
    leases: Mutex<Leases>,
    screen: Arc<Screen>,
    synthetic: bool,
    cap_bps: Option<u32>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Activate {
        serial: u64,
        #[serde(default)]
        independent_patches: bool,
        #[serde(default)]
        fit_handoff: bool,
        #[serde(default)]
        cursor_shape: bool,
    },
    Deactivate,
    SelectDisplay { id: String },
    VideoViewport {
        size: [u32; 2],
    },
    Ping {
        id: u32,
        #[serde(default)]
        bytes: u16,
        #[serde(default)]
        bandwidth_probe: bool,
    },
    Feedback {
        #[serde(default)]
        sequence: Option<u32>,
        bitrate: u32,
        #[serde(default)]
        measured: bool,
        rtt: u32,
        loss: f64,
        age: u32,
    },
    Focus {
        x: f32,
        y: f32,
        pinned: bool,
        #[serde(default)]
        detail: Option<DetailRequest>,
    },
    #[serde(skip)]
    CompactFocus(DetailRequest),
    PatchAck {
        id: u32,
        #[serde(default)]
        detail: Option<(u32, u32, u32, u32)>,
    },
    Input {
        revision: u32,
        serial: u32,
        #[serde(flatten)]
        command: Input,
    },
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Channel {
    Control,
    Fast,
    Pixels,
}

impl Channel {
    fn carries_input(self, command: &Input) -> bool {
        self == Self::Control || (self == Self::Fast && matches!(command, Input::Move { .. }))
    }

    fn accept_input_serial(self, watermark: &mut u32, serial: u32) -> bool {
        if self != Self::Control && serial <= *watermark {
            return false;
        }
        *watermark = (*watermark).max(serial);
        true
    }
}

#[test]
fn move_is_the_only_input_allowed_on_the_unordered_channel() {
    let movement = Input::Move { x: 0.25, y: 0.75 };
    assert!(Channel::Control.carries_input(&movement));
    assert!(Channel::Fast.carries_input(&movement));
    assert!(!Channel::Pixels.carries_input(&movement));
    assert!(!Channel::Fast.carries_input(&Input::Release));
    assert!(!Channel::Fast.carries_input(&Input::Click { x: 0.25, y: 0.75, button: 0 }));
    assert!(!Channel::Fast.carries_input(&Input::Button { x: 0.25, y: 0.75, button: 0, down: true }));
}

#[test]
fn ordered_input_advances_the_fence_for_delayed_fast_motion() {
    let mut watermark = 0;
    assert!(Channel::Fast.accept_input_serial(&mut watermark, 4));
    assert!(Channel::Control.accept_input_serial(&mut watermark, 3));
    assert_eq!(watermark, 4);
    assert!(Channel::Control.accept_input_serial(&mut watermark, 6));
    assert!(!Channel::Fast.accept_input_serial(&mut watermark, 5));
    assert!(Channel::Fast.accept_input_serial(&mut watermark, 7));
}

impl Rtc {
    pub fn new(screen: Arc<Screen>, synthetic: bool, cap_bps: Option<u32>, service: bool) -> Self {
        #[cfg(windows)]
        let leases = if service {
            Leases {
                held: HeldInput::for_service(),
                ..Leases::default()
            }
        } else {
            Leases::default()
        };
        #[cfg(not(windows))]
        let leases = {
            let _ = service;
            Leases::default()
        };
        Self {
            factory: PeerConnectionFactory::default(),
            peers: Mutex::new(HashMap::new()),
            authorizations: Mutex::new(HashMap::new()),
            leases: Mutex::new(leases),
            screen,
            synthetic,
            cap_bps,
        }
    }

    pub async fn offer(
        self: &Arc<Self>,
        device: Device,
        servers: Vec<RelayIceServer>,
        tailnet_ip: Option<IpAddr>,
        authorization: Arc<AtomicBool>,
    ) -> Result<Value> {
        {
            let peers = self.peers.lock().unwrap();
            ensure!(peers.len() < 32, "too many connections");
            ensure!(
                peers
                    .values()
                    .filter(|peer| peer.device.id == device.id)
                    .count()
                    < 5,
                "too many connections for this device"
            );
        }
        let mut config = RtcConfiguration::default();
        config.continual_gathering_policy = ContinualGatheringPolicy::GatherOnce;
        if !servers.is_empty() {
            config.ice_transport_type = IceTransportsType::Relay;
            config.ice_servers = servers
                .iter()
                .map(|server| IceServer {
                    urls: server.urls.clone(),
                    username: server.username.clone(),
                    password: server.credential.clone(),
                })
                .collect();
        }
        let pc = self.factory.create_peer_connection(config)?;
        let video = NativeVideoSource::new(
            VideoResolution {
                width: 640,
                height: 360,
            },
            true,
        );
        // Stop the source's automatic black keepalive before it has a sender. Once
        // activated, the first frame reaching the viewer must come from the display.
        video.capture_frame(&VideoFrame::new(
            VideoRotation::VideoRotation0,
            I420Buffer::new_black(640, 360),
        ));
        let track = self
            .factory
            .create_video_track("rill-display", video.clone());
        let transceiver = pc.add_transceiver(
            MediaStreamTrack::Video(track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["rill".into()],
                send_encodings: vec![],
            },
        )?;
        let mut codecs = self
            .factory
            .get_rtp_sender_capabilities(MediaType::Video)
            .codecs;
        codecs.retain(|codec| codec.mime_type.eq_ignore_ascii_case("video/vp8"));
        ensure!(!codecs.is_empty(), "VP8 encoder unavailable");
        transceiver.set_codec_preferences(codecs)?;
        let sender = transceiver.sender();
        let control = pc.create_data_channel("control", DataChannelInit::default())?;
        let fast = pc.create_data_channel(
            "fast",
            DataChannelInit {
                ordered: false,
                max_retransmits: Some(0),
                ..Default::default()
            },
        )?;
        let pixels = pc.create_data_channel(
            "pixels",
            DataChannelInit {
                ordered: false,
                max_retransmits: Some(1),
                ..Default::default()
            },
        )?;
        let id = token();
        let channels = Channels {
            control,
            fast,
            pixels,
        };
        let (tx, rx) = mpsc::channel(96);
        let gate = Arc::new(PeerGate { revoked: authorization, ..PeerGate::default() });
        for (label, channel) in [
            (Channel::Control, &channels.control),
            (Channel::Fast, &channels.fast),
            (Channel::Pixels, &channels.pixels),
        ] {
            let tx = tx.clone();
            let gate = gate.clone();
            channel.on_message(Some(Box::new(move |message| {
                if message.binary && matches!(label, Channel::Control | Channel::Fast) {
                    if let Some(view) = DetailRequest::from_compact(message.data) {
                        gate.enqueue(&tx, label, ClientMessage::CompactFocus(view));
                    }
                } else if !message.binary && message.data.len() <= 2048 {
                    if let Ok(value) = serde_json::from_slice(message.data) {
                        gate.enqueue(&tx, label, value);
                    }
                }
            })));
        }
        let gathered = Arc::new(Mutex::new(Vec::new()));
        let candidates = gathered.clone();
        pc.on_ice_candidate(Some(Box::new(move |candidate| {
            candidates
                .lock()
                .unwrap()
                .push((candidate.sdp_mline_index(), candidate.candidate()));
        })));
        let result = async {
            let offer = pc.create_offer(OfferOptions::default()).await?;
            let offer_sdp = offer.to_string();
            pc.set_local_description(offer).await?;
            for _ in 0..if servers.is_empty() { 80 } else { 160 } {
                if pc.ice_gathering_state() == IceGatheringState::Complete {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let sdp = offer_with_candidates(&offer_sdp, &gathered.lock().unwrap(), tailnet_ip);
            ensure!(
                sdp.lines().any(|line| line.starts_with("a=candidate:")),
                "no ICE candidates on this route"
            );
            Ok::<_, anyhow::Error>(sdp)
        }
        .await;
        pc.on_ice_candidate(None);
        let sdp = match result {
            Ok(sdp) => sdp,
            Err(err) => {
                pc.close();
                return Err(err);
            }
        };
        {
            let mut peers = self.peers.lock().unwrap();
            if gate.closed() {
                pc.close();
                anyhow::bail!("device session revoked");
            }
            peers.insert(id.clone(), Peer { device: device.clone(), pc: pc.clone(), gate: gate.clone() });
        }
        let rill = self.clone();
        let session = id.clone();
        tokio::spawn(async move {
            run_peer(
                rill.clone(),
                pc,
                device.clone(),
                session.clone(),
                channels,
                video,
                sender,
                rx,
                gate,
            )
            .await;
            rill.peers.lock().unwrap().remove(&session);
        });
        Ok(json!({ "session": id, "sdp": sdp, "ice_servers": servers }))
    }

    pub async fn answer(&self, device: &Device, id: &str, sdp: &str) -> Result<()> {
        let pc = self
            .peers
            .lock()
            .unwrap()
            .get(id)
            .filter(|peer| peer.device.id == device.id && !peer.gate.closed())
            .context("unknown session")?
            .pc
            .clone();
        let answer = SessionDescription::parse(sdp, SdpType::Answer)?;
        pc.set_remote_description(answer).await?;
        Ok(())
    }

    pub(crate) fn authorization(&self, id: &str) -> Arc<AtomicBool> {
        self.authorizations.lock().unwrap().entry(id.into()).or_default().clone()
    }

    pub fn close_device(&self, id: &str) {
        if let Some(fence) = self.authorizations.lock().unwrap().remove(id) {
            fence.store(true, Ordering::Release);
        }
        {
            let mut leases = self.leases.lock().unwrap();
            leases.active.remove(id);
            leases.versions.remove(id);
            if leases.controller_device.as_deref() == Some(id) {
                leases.controller_device = None;
                leases.held.release();
                leases.last_input = None;
            }
        }
        let sessions = self
            .peers
            .lock()
            .unwrap()
            .values()
            .filter(|peer| peer.device.id == id)
            .map(|peer| peer.pc.clone())
            .collect::<Vec<_>>();
        for pc in sessions {
            pc.close();
        }
    }

    pub fn close_all(&self) {
        for (_, fence) in self.authorizations.lock().unwrap().drain() {
            fence.store(true, Ordering::Release);
        }
        {
            let mut leases = self.leases.lock().unwrap();
            leases.held.release();
            leases.active.clear();
            leases.controller_device = None;
        }
        for peer in self.peers.lock().unwrap().values() {
            peer.pc.close();
        }
    }
}

fn offer_with_candidates(
    sdp: &str,
    candidates: &[(i32, String)],
    address: Option<IpAddr>,
) -> String {
    let address = address.map(|ip| ip.to_string());
    let mut output = String::new();
    let mut media = -1;
    let append = |output: &mut String, media: i32| {
        for (index, candidate) in candidates {
            let candidate = candidate.strip_prefix("a=").unwrap_or(candidate).trim();
            if *index == media
                && candidate.starts_with("candidate:")
                && address.as_deref().is_none_or(|address| {
                    candidate.split_ascii_whitespace().nth(4) == Some(address)
                })
            {
                output.push_str("a=");
                output.push_str(candidate);
                output.push_str("\r\n");
            }
        }
    };
    for line in sdp.lines() {
        if line.starts_with("m=") {
            append(&mut output, media);
            media += 1;
        }
        output.push_str(line);
        output.push_str("\r\n");
    }
    append(&mut output, media);
    output
}

struct Channels {
    control: DataChannel,
    fast: DataChannel,
    pixels: DataChannel,
}

fn send(channel: &DataChannel, value: Value) -> bool {
    channel.buffered_amount() < 4_096 && channel.send(value.to_string().as_bytes(), false).is_ok()
}

fn send_click_result(channel: &DataChannel, serial: u32, result: InputResult) {
    let applied = result == InputResult::Applied;
    send(channel, json!({"type":"click_result", "serial":serial, "applied":applied,
        "reason": (!applied).then_some(result)}));
}

#[derive(Default)]
struct Sample {
    received: Option<Instant>,
    sequence: Option<u32>,
    bitrate: u32,
    measured: bool,
    rtt: u32,
    loss: f64,
    age: u32,
}

const UNMEASURED_CAPACITY: u32 = 80_000;

impl Sample {
    fn fresh(&self, now: Instant) -> bool {
        self.received.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(3))
    }

    fn capacity(&self, now: Instant, cap: Option<u32>) -> u32 {
        let estimate = if self.fresh(now) && self.measured && self.bitrate > 0 {
            self.bitrate
        } else if self.bitrate > 0 {
            // A previous weak estimate is safe for pacing the first patch after an outage.
            self.bitrate.min(UNMEASURED_CAPACITY)
        } else {
            UNMEASURED_CAPACITY
        };
        estimate.min(cap.unwrap_or(u32::MAX))
    }
}

#[cfg(test)]
#[test]
fn stale_capacity_only_lowers_the_fallback_budget() {
    let now = Instant::now();
    let mut sample = Sample {
        received: Some(now),
        bitrate: 5_000_000,
        measured: true,
        ..Sample::default()
    };
    let later = now + Duration::from_secs(3);
    assert_eq!(sample.capacity(now, None), 5_000_000);
    assert_eq!(sample.capacity(later, None), UNMEASURED_CAPACITY);
    sample.bitrate = 32_000;
    assert_eq!(sample.capacity(later, None), 32_000);
    assert_eq!(sample.capacity(later, Some(24_000)), 24_000);
}

#[derive(Default)]
struct ScreenMotion {
    region: Option<Region>,
    examined: Option<Instant>,
    pixels: Vec<[u8; 3]>,
    previous_motion: bool,
    moving_at: Option<Instant>,
}

impl ScreenMotion {
    fn needs_video(&mut self, frame: &Frame, now: Instant, region: Option<Region>) -> bool {
        const COLUMNS: u32 = 32;
        const ROWS: u32 = 18;
        if self.region != region {
            *self = Self {
                region,
                ..Self::default()
            };
        }
        if self.examined.is_none_or(|previous| {
            frame.captured.saturating_duration_since(previous) >= Duration::from_millis(90)
        }) {
            self.examined = Some(frame.captured);
            let (width, height) = frame.pixels.dimensions();
            let bounds = region.unwrap_or(Region {
                left: 0.0,
                top: 0.0,
                right: 1.0,
                bottom: 1.0,
            });
            let mut changed = 0;
            for row in 0..ROWS {
                let y =
                    bounds.top + (row as f32 + 0.5) / ROWS as f32 * (bounds.bottom - bounds.top);
                for column in 0..COLUMNS {
                    let x = bounds.left
                        + (column as f32 + 0.5) / COLUMNS as f32 * (bounds.right - bounds.left);
                    let pixel = frame
                        .pixels
                        .get_pixel(
                            ((x * width as f32) as u32).min(width - 1),
                            ((y * height as f32) as u32).min(height - 1),
                        )
                        .0;
                    let index = (row * COLUMNS + column) as usize;
                    if let Some(previous) = self.pixels.get_mut(index) {
                        if pixel
                            .iter()
                            .zip(previous.iter())
                            .any(|(a, b)| a.abs_diff(*b) > 22)
                        {
                            changed += 1;
                        }
                        *previous = pixel;
                    } else {
                        self.pixels.push(pixel);
                    }
                }
            }
            let moving = changed >= 10;
            if changed * 4 >= COLUMNS * ROWS || (moving && self.previous_motion) {
                self.moving_at = Some(now);
            }
            self.previous_motion = moving;
        }
        self.moving_at
            .is_some_and(|when| now.duration_since(when) < Duration::from_millis(1250))
    }
}

#[cfg(test)]
#[test]
fn zoom_motion_follows_the_visible_region() {
    use image::{Rgb, RgbImage};
    let started = Instant::now();
    let viewport = Some(Region {
        left: 0.375,
        top: 0.0,
        right: 0.625,
        bottom: 1.0,
    });
    let frame = |offset, background, foreground| Frame {
        geometry: Geometry {
            left: 0,
            top: 0,
            width: 96,
            height: 54,
            revision: 1,
            source: crate::screen::AUTO_DISPLAY,
        },
        pixels: RgbImage::from_fn(96, 54, |x, _| {
            Rgb(if x < 30 { background } else { foreground })
        })
        .into(),
        damage: None,
        captured: started + Duration::from_millis(offset),
        cursor: None,
        console_desktop: None,
        cursor_shape: None,
        activity: None,
        focused_window: None,
    };
    let mut motion = ScreenMotion::default();
    let initial = frame(0, [0; 3], [80; 3]);
    assert!(!motion.needs_video(&initial, initial.captured, viewport));
    let background = frame(120, [255; 3], [80; 3]);
    assert!(!motion.needs_video(&background, background.captured, viewport));
    let foreground = frame(240, [0; 3], [255; 3]);
    assert!(motion.needs_video(&foreground, foreground.captured, viewport));
}

#[cfg(test)]
#[test]
fn video_encoder_input_fits_both_rendered_axes_and_the_link_profile() {
    let frame = Frame {
        geometry: Geometry {
            width: 1920,
            height: 1080,
            top: 0,
            left: 0,
            revision: 1,
            source: crate::screen::AUTO_DISPLAY,
        },
        pixels: image::RgbImage::new(1920, 1080).into(),
        damage: None,
        captured: Instant::now(),
        focused_window: None,
        cursor: None,
        console_desktop: None,
        cursor_shape: None,
        activity: None,
    };
    let mut rgba = Vec::new();
    for (size, cap, expected) in [
        (Some([1008, 567]), 1080, (1008, 566)),
        (Some([640, 180]), 1080, (320, 180)),
        (Some([4032, 2268]), 640, (640, 360)),
        (None, 854, (854, 480)),
    ] {
        let request = DetailRequest {
            id: 1,
            zoomed: true,
            retain: true,
            cache: true,
            pipeline: true,
            left: 0.,
            top: 0.,
            right: 0.5,
            bottom: 0.5,
            reading_strip: false,
            progressive: false,
            render_size: size,
        };
        let video = to_video(
            &frame,
            cap,
            &[Some(request.viewport())],
            Some(request),
            None,
            &mut rgba,
        );
        assert_eq!((video.buffer.width(), video.buffer.height()), expected);
    }

    let desktop = Some([1771, 996]);
    let (limit, _, rate) = video_settings(Profile::Full, Role::View, desktop);
    assert_eq!((limit, rate), (1920, 4_000_000));
    let video = to_video(&frame, limit, &[], None, desktop.map(|size| (size, 1080)), &mut rgba);
    assert_eq!((video.buffer.width(), video.buffer.height()), (1770, 994));
    let tall_window = to_video(&frame, limit, &[], None, Some(([688, 1600], 1080)), &mut rgba);
    assert_eq!((tall_window.buffer.width(), tall_window.buffer.height()), (1080, 606));
    assert_eq!(video_settings(Profile::Full, Role::View, None), (1080, 30, 1_600_000));
    assert_eq!(video_settings(Profile::Balanced, Role::View, desktop), Profile::Balanced.settings(Role::View));
    assert_eq!(video_settings(Profile::Full, Role::Control, desktop), Profile::Full.settings(Role::Control));
    for role in [Role::View, Role::Control] {
        assert_eq!(video_settings(Profile::Full, role, Some([2560, 1440])), (2560, 30, 5_500_000));
        assert_eq!(video_settings(Profile::Balanced, role, Some([2560, 1440])), Profile::Balanced.settings(role));
    }
}

async fn run_peer(
    rill: Arc<Rtc>,
    pc: PeerConnection,
    device: Device,
    id: String,
    channels: Channels,
    video: NativeVideoSource,
    sender: RtpSender,
    mut messages: mpsc::Receiver<(Channel, ClientMessage)>,
    gate: Arc<PeerGate>,
) {
    let start = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(16));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut signal = Instant::now();
    let mut probe_response = signal.checked_sub(Duration::from_secs(1)).unwrap_or(signal);
    let mut next_stats = signal;
    let mut startup_deadline = None;
    let mut feedback_changed = false;
    let mut video_loss = 0.0_f64;
    let mut next_frame = signal;
    let mut viewport_changed = None::<Instant>;
    let mut settled_viewport = None;
    let mut last_present = None;
    let mut last_video = None::<Instant>;
    let mut last_content = None;
    let mut rgba = Vec::new();
    let mut last_cursor = None;
    let mut sent_cursor_shape = None;
    let mut cursor_sample = None;
    let mut cursor_seq = 0u64;
    let mut next_cursor = signal;
    let mut last_status = None;
    let mut geometry = None::<Geometry>;
    let mut epoch = 0u32;
    let mut input_serial = 0u32;
    let mut text_serial = 0u32;
    let mut pending_text = None::<(u32, oneshot::Receiver<InputResult>, Instant)>;
    let mut pending_clicks = Vec::<(u32, oneshot::Receiver<InputResult>, Instant)>::new();
    let mut input_revision = 0u32;
    let mut previous_display = None;
    let mut await_overview = false;
    let mut announced_displays = None;
    let mut path_live = false;
    let mut configured = Profile::Patches;
    let mut configured_video = configured.settings(device.role);
    let mut video_since = None::<Instant>;
    let mut patches = Patches::default();
    let mut patch_window = 1;
    let mut motion = ScreenMotion::default();
    let mut fast_fit_since = None::<Instant>;
    let mut supports_fit_handoff = false;
    let mut supports_cursor_shape = false;
    let mut hold_video_until = None::<Instant>;
    let mut fit_handoff_failed = false;
    let mut profile = AdaptiveProfile::default();
    let mut feedback = Sample::default();
    let mut pinned = None;
    let mut detail_request = None;
    let mut desktop_viewport = None;
    let mut last_activity = None;
    let mut bitrate = 0u32;
    set_sender(&sender, configured, configured_video);
    loop {
        if gate.closed() { break; }
        tokio::select! {
            Some((channel, message)) = messages.recv() => {
                if gate.closed() { break; }
                let compact = matches!(&message, ClientMessage::CompactFocus(_));
                let message = match message {
                    ClientMessage::CompactFocus(view) if device.role == Role::View || supports_fit_handoff => {
                        let (x, y) = view.viewport().center();
                        if channel == Channel::Fast && channels.fast.buffered_amount() < 512 {
                            let mut receipt = *b"RA\0\0\0\0";
                            receipt[2..].copy_from_slice(&view.id.to_le_bytes());
                            let _ = channels.fast.send(&receipt, true);
                        }
                        ClientMessage::Focus { x, y, pinned: view.zoomed, detail: Some(view) }
                    }
                    other => other,
                };
                match message {
                    ClientMessage::Activate { serial, independent_patches, fit_handoff, cursor_shape } if channel == Channel::Control => {
                        let accepted = rill.leases.lock().unwrap().activate(&device, &id, serial, &gate);
                        if accepted {
                            signal = Instant::now();
                            let probe_wait = if (1..=UNMEASURED_CAPACITY).contains(&feedback.bitrate) {
                                Duration::ZERO
                            } else {
                                Duration::from_millis(450)
                            };
                            startup_deadline = Some(signal + probe_wait);
                            // The viewer discards its decode base when it selects a route,
                            // including a previously active peer after a short downlink outage.
                            geometry = None;
                            announced_displays = None;
                            pinned = None;
                            detail_request = None;
                            desktop_viewport = None;
                            viewport_changed = None;
                            settled_viewport = None;
                            patch_window = if independent_patches { 3 } else { 1 };
                            fast_fit_since = None;
                            supports_fit_handoff = fit_handoff;
                            supports_cursor_shape = cursor_shape;
                            sent_cursor_shape = None;
                            hold_video_until = None;
                            fit_handoff_failed = false;
                            send(&channels.control, json!({"type":"active","serial":serial}));
                        }
                    }
                    ClientMessage::Deactivate if channel == Channel::Control => {
                        rill.leases.lock().unwrap().release(&device, &id);
                    }
                    ClientMessage::SelectDisplay { id: source } if channel == Channel::Control && device.role == Role::Control => {
                        let mut leases = rill.leases.lock().unwrap();
                        if !gate.closed() && leases.controls(&device, &id) && signal.elapsed() <= Duration::from_millis(2400)
                            && rill.screen.select(&source).unwrap_or(false) {
                            leases.held.release();
                        }
                    }
                    ClientMessage::VideoViewport { size } if channel == Channel::Control => {
                        if size.iter().any(|value| !(1..=65_536).contains(value)) {
                            continue;
                        }
                        let (legacy_limit, _, _) = Profile::Full.settings(device.role);
                        let wide_viewport = (size[0].max(size[1]) > legacy_limit).then_some(size);
                        if desktop_viewport == wide_viewport { continue; }
                        desktop_viewport = wide_viewport;
                        next_frame = Instant::now();
                        last_content = None;
                        last_present = None;
                    }
                    ClientMessage::Ping { id, bytes, bandwidth_probe } if channel == Channel::Fast => {
                        signal = Instant::now();
                        if probe_response.elapsed() >= Duration::from_millis(300) {
                            probe_response = signal;
                            let padding = if bandwidth_probe { 12 } else { bytes.min(1100) };
                            send(&channels.fast, json!({"type":"pong","id":id,"padding":".".repeat(usize::from(padding))}));
                            let reading = viewport_changed.is_some_and(|at| {
                                signal.saturating_duration_since(at) < Duration::from_millis(650)
                            }) && detail_request.is_some_and(|view: DetailRequest| {
                                view.progressive && view.zoomed &&
                                    (view.narrow_link(profile.patch_bandwidth) || feedback.rtt >= 160)
                            });
                            if bandwidth_probe && !reading {
                                // The combined payload is larger than one SCTP datagram.
                                let padding = ".".repeat(760);
                                for part in 0..2 {
                                    send(&channels.fast, json!({"type":"bandwidth_probe","id":id,"part":part,"padding":padding}));
                                }
                            }
                        }
                    }
                    ClientMessage::Feedback { sequence, bitrate, measured, rtt, loss, age } if channel == Channel::Fast => {
                        if sequence.zip(feedback.sequence).is_some_and(|(new, last)| new <= last) {
                            continue;
                        }
                        feedback = Sample { received: Some(Instant::now()), sequence,
                            bitrate: bitrate.min(8_000_000), measured, rtt: rtt.min(10_000),
                            loss: loss.clamp(0.0, 100.0), age: age.min(10_000) };
                        feedback_changed = true;
                    }
                    ClientMessage::Focus { x, y, pinned: enabled, detail } if channel == Channel::Control || compact => {
                        if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
                            let focus = enabled.then_some((x, y));
                            let previous_size = detail_request.and_then(DetailRequest::rendered);
                            let view = detail.filter(|request| {
                                (device.role == Role::View || supports_fit_handoff) && request.valid()
                            });
                            if let Some(view) = view.filter(|request| request.progressive) {
                                if detail_request.is_some_and(|old| old.id >= view.id) {
                                    continue;
                                }
                                viewport_changed = Some(Instant::now());
                                settled_viewport = (channel == Channel::Fast).then_some(view.id);
                                tracing::trace!(target: "rill_host::patches", request = view.id, fast = u8::from(channel == Channel::Fast), "viewport received");
                            }
                            detail_request = view;
                            if focus != pinned || previous_size != detail_request.and_then(DetailRequest::rendered) {
                                pinned = focus;
                                next_frame = Instant::now();
                                last_content = None;
                                last_present = None;
                            }
                        }
                    }
                    ClientMessage::PatchAck { id, detail } if channel == Channel::Control => {
                        if detail.is_some() { patches.receipt(id, detail); } else { patches.acknowledge(id); }
                    },
                    ClientMessage::Input { revision, serial, command } if device.role == Role::Control => {
                        if !channel.carries_input(&command) {
                            continue;
                        }
                        let mut leases = rill.leases.lock().unwrap();
                        if gate.closed() || !leases.controls(&device, &id) || signal.elapsed() > Duration::from_millis(2400) {
                            continue;
                        }
                        if matches!(command, Input::Release) {
                            // A late unordered move must not undo the release boundary.
                            channel.accept_input_serial(&mut input_serial, serial);
                            leases.held.release();
                            continue;
                        }
                        let target = geometry.ok_or(InputResult::CaptureUnavailable).and_then(|display| {
                            if input_revision != revision || (await_overview && !patches.overview_acked()) {
                                return Err(InputResult::DisplayChanged);
                            }
                            match rill.screen.current().filter(|frame| frame.captured.elapsed() < Duration::from_secs(1)) {
                                Some(frame) if frame.geometry == display => Ok(display),
                                Some(_) => Err(InputResult::DisplayChanged),
                                None => Err(InputResult::CaptureUnavailable),
                            }
                        });
                        if let Input::Click { x, y, button } = command {
                            let target = target.and_then(|display| {
                                if pending_clicks.len() < 8 { Ok(display) } else { Err(InputResult::InputUnavailable) }
                            });
                            if let Ok(display) = target {
                                channel.accept_input_serial(&mut input_serial, serial);
                                let mut receipt = leases.held.apply_click(x, y, button, display, rill.synthetic);
                                if rill.synthetic {
                                    let result = receipt.try_recv().unwrap_or(InputResult::InputUnavailable);
                                    if result == InputResult::Applied && button == 0 { rill.screen.click_test_target(display, x, y); }
                                    send_click_result(&channels.control, serial, result);
                                } else {
                                    pending_clicks.push((serial, receipt, Instant::now()));
                                }
                                leases.last_input = Some(Instant::now());
                                last_activity = Some(((x, y), Instant::now()));
                                next_frame = Instant::now();
                            } else if let Err(failure) = target {
                                send_click_result(&channels.control, serial, failure);
                            }
                            continue;
                        }
                        if let Input::Text { text } = command {
                            if let Some(display) = target.ok().filter(|_| serial > text_serial && pending_text.is_none()) {
                                pending_text = Some((serial, leases.held.apply_text(text, display, rill.synthetic), Instant::now()));
                            } else {
                                send(&channels.control, json!({"type":"text_result", "serial":serial, "applied":false}));
                            }
                            text_serial = text_serial.max(serial);
                            continue;
                        }
                        if let Ok(display) = target {
                            if channel.accept_input_serial(&mut input_serial, serial) {
                                leases.held.apply(command.clone(), display, rill.synthetic);
                                leases.last_input = Some(Instant::now());
                                if let Input::Button { x, y, button: 0, down: true } = command {
                                    rill.screen.click_test_target(display, x, y);
                                }
                                match command {
                                    Input::Button { x, y, down: true, .. } | Input::Scroll { x, y, .. } => {
                                        last_activity = Some(((x, y), Instant::now()));
                                        next_frame = Instant::now();
                                    }
                                    Input::Key { down: true, .. } => {
                                        let now = Instant::now();
                                        if let Some(point) = rill.screen.current().and_then(|frame| frame.activity) {
                                            last_activity = Some((point, now));
                                        }
                                        next_frame = now;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                pending_clicks.retain_mut(|(serial, receipt, started)| {
                    let result = match receipt.try_recv() {
                        Ok(result) => result,
                        Err(oneshot::error::TryRecvError::Empty) if started.elapsed() < Duration::from_secs(3) => return true,
                        Err(_) => InputResult::InputUnavailable,
                    };
                    send_click_result(&channels.control, *serial, result);
                    false
                });
                if let Some((serial, receipt, started)) = &mut pending_text {
                    let applied = match receipt.try_recv() {
                        Ok(result) => Some(result == InputResult::Applied),
                        Err(oneshot::error::TryRecvError::Empty) if started.elapsed() < Duration::from_secs(4) => None,
                        Err(_) => Some(false),
                    };
                    if let Some(applied) = applied {
                        send(&channels.control, json!({"type":"text_result", "serial":*serial, "applied":applied}));
                        pending_text = None;
                    }
                }
                let failed = matches!(pc.connection_state(), PeerConnectionState::Failed | PeerConnectionState::Closed);
                let never_connected = now.duration_since(start) > Duration::from_secs(16)
                    && channels.control.state() != DataChannelState::Open;
                if failed || never_connected || signal.elapsed() > Duration::from_secs(20) {
                    break;
                }
                let active = {
                    let mut leases = rill.leases.lock().unwrap();
                    // A missed upstream probe must not strand a read-only viewer whose
                    // downlink is still alive. Its lease ends on deactivation or peer timeout.
                    if device.role == Role::Control && signal.elapsed() > Duration::from_millis(2600) {
                        leases.release(&device, &id);
                    }
                    leases.active(&device, &id)
                };
                if active != path_live {
                    path_live = active;
                    if active {
                        rill.screen.viewers.fetch_add(1, Ordering::Relaxed);
                        geometry = None;
                        next_frame = now;
                    } else {
                        rill.screen.viewers.fetch_sub(1, Ordering::Relaxed);
                        configured = Profile::Patches;
                        configured_video = configured.settings(device.role);
                        set_sender(&sender, configured, configured_video);
                        video_since = None;
                        continue;
                    }
                }
                if !active { continue; }
                {
                    let displays = rill.screen.displays.borrow();
                    let selected = rill.screen.selection(&displays);
                    let desktop_ready = !rill.screen.input_paused.load(Ordering::Relaxed);
                    if announced_displays.as_ref().is_none_or(|(old_displays, old_selected, old_ready)| {
                        *old_displays != *displays || *old_selected != selected || *old_ready != desktop_ready
                    }) && send(&channels.control, json!({
                        "type":"displays", "displays":*displays, "selected":selected,
                        "can_select": device.role == Role::Control,
                        "desktop_ready": desktop_ready,
                    })) {
                        announced_displays = Some((displays.clone(), selected, desktop_ready));
                    }
                }
                let buffered = channels.pixels.buffered_amount() as usize;
                if let Some(deadline) = startup_deadline {
                    if !(feedback.fresh(now) && feedback.measured) && now < deadline { continue; }
                    startup_deadline = None;
                    bitrate = feedback.capacity(now, rill.cap_bps);
                    profile.start(bitrate, feedback.loss, feedback.rtt);
                    feedback_changed = false;
                    video_loss = 0.0;
                    next_stats = now + Duration::from_secs(1);
                } else if now >= next_stats {
                    next_stats = now + Duration::from_secs(1);
                    let current_video = video_since.is_some_and(|since| now.duration_since(since) >= Duration::from_secs(3));
                    video_loss = if current_video { sample_video_loss(&pc).await } else { 0.0 };
                    bitrate = feedback.capacity(now, rill.cap_bps);
                    let loss = feedback.loss.max(video_loss);
                    if loss >= 5.0 || buffered > 3500 { patches.back_off(); }
                    profile.update(bitrate, loss, feedback.rtt.max(feedback.age), buffered);
                    feedback_changed = false;
                } else if feedback_changed {
                    bitrate = feedback.capacity(now, rill.cap_bps);
                    profile.back_off(bitrate, feedback.loss.max(video_loss), feedback.rtt.max(feedback.age), buffered);
                    feedback_changed = false;
                }
                let captured = rill.screen.current();
                let current = captured.filter(|frame| frame.captured.elapsed() < Duration::from_secs(2));
                let Some(frame) = current else {
                    let interrupted = geometry.take().is_some();
                    if interrupted && device.role == Role::Control {
                        let mut leases = rill.leases.lock().unwrap();
                        if leases.controls(&device, &id) { leases.held.release(); }
                    }
                    if interrupted || last_status.is_none_or(|sent: Instant| sent.elapsed() >= Duration::from_secs(1)) {
                        send(&channels.control, json!({"type":"waiting"}));
                        last_status = Some(now);
                    }
                    continue;
                };
                let fresh_geometry = geometry != Some(frame.geometry);
                let source_changed = previous_display.is_some_and(|previous| previous != frame.geometry);
                if fresh_geometry {
                    input_revision = input_revision.wrapping_add(1).max(1);
                    if device.role == Role::Control {
                        let mut leases = rill.leases.lock().unwrap();
                        if leases.controls(&device, &id) { leases.held.release(); }
                    }
                    if source_changed {
                        // A video frame has no source revision. First require receipt
                        // of a patch overview carrying the new source generation.
                        await_overview = true;
                        fast_fit_since = None;
                        pinned = None;
                        detail_request = None;
                        viewport_changed = None;
                        settled_viewport = None;
                        last_activity = None;
                        motion = ScreenMotion::default();
                    }
                    previous_display = Some(frame.geometry);
                } else if await_overview && patches.overview_acked() {
                    await_overview = false;
                }
                let quick_updates = patch_window > 1 && (device.role == Role::View || supports_fit_handoff);
                if cursor_sample != frame.cursor {
                    cursor_sample = frame.cursor;
                    cursor_seq += 1;
                }
                let steady_video = !await_overview && profile.current == Profile::Full;
                let detailed_viewport = detail_request.filter(|request| request.retain && request.zoomed).map(DetailRequest::viewport);
                let moving = quick_updates && !steady_video && motion.needs_video(&frame, now, detailed_viewport);
                let copying = moving && detail_request.is_some_and(|r| r.pipeline && r.cache) && patches.move_hinted(&frame);
                let fast_fit = !steady_video && !await_overview && quick_updates && profile.current >= Profile::Balanced
                    && pinned.is_none() && !detail_request.is_some_and(|view| view.zoomed);
                let fit_detail = detail_request.filter(|view| {
                    fast_fit && supports_fit_handoff && view.rendered().is_some()
                });
                // Keep the native tile stream alive while reading a zoomed area. Re-entering
                // video for each burst of motion discards the cached detail across the whole view.
                let zoom_detail = detail_request.filter(|view| {
                    !steady_video && quick_updates && supports_fit_handoff && view.zoomed && view.rendered().is_some()
                });
                let handoff_detail = zoom_detail.or(fit_detail);
                let was_holding_video = hold_video_until.is_some();
                if fresh_geometry || !fast_fit {
                    fast_fit_since = None;
                    fit_handoff_failed = false;
                }
                if let Some(deadline) = hold_video_until {
                    if fresh_geometry || handoff_detail.is_none()
                        || handoff_detail.is_some_and(|view| patches.fit_refined(&frame, view)) {
                        hold_video_until = None;
                    } else if now >= deadline {
                        hold_video_until = None;
                        fit_handoff_failed = true;
                    }
                }
                let unzoomed_video = if fast_fit {
                    let since = *fast_fit_since.get_or_insert(now);
                    // Bootstrap with video, then let a quiet screen refine with native tiles.
                    fit_detail.is_none() || fit_handoff_failed || now.duration_since(since) < Duration::from_secs(2)
                        || (moving && (configured != Profile::Patches || was_holding_video))
                } else {
                    false
                };
                let desired = if steady_video {
                    Profile::Full
                } else if await_overview || zoom_detail.is_some()
                    || quick_updates && !unzoomed_video && (!moving || copying) {
                    Profile::Patches
                } else { profile.current };
                let legacy_limit = Profile::Full.settings(device.role).0;
                let wide_threshold = if configured_video.0 > legacy_limit { 5_000_000 } else { 6_000_000 };
                let mobile_viewport = if supports_fit_handoff && bitrate >= wide_threshold {
                    detail_request.and_then(DetailRequest::rendered)
                } else {
                    None
                };
                let settings = video_settings(desired, device.role, desktop_viewport.or(mobile_viewport));
                let mode_changed = configured != desired;
                if fresh_geometry || mode_changed {
                    epoch = epoch.wrapping_add(1).max(1);
                    geometry = Some(frame.geometry);
                    patches.reset(source_changed);
                    next_frame = now;
                    last_present = None;
                    last_content = None;
                    last_cursor = None;
                    next_cursor = now;
                    if mode_changed {
                        hold_video_until = (!fresh_geometry && handoff_detail.is_some() && desired == Profile::Patches)
                            .then(|| now + Duration::from_secs(4));
                        video_since = (desired != Profile::Patches).then_some(now);
                        video_loss = 0.0;
                    }
                    if desired > configured {
                        let (_, _, maximum) = settings;
                        // Seed WebRTC's independent startup estimate from the measured link.
                        // Keep its floor unset so it can still react to congestion.
                        let start = (bitrate * 4 / 5).min(maximum);
                        let _ = pc.set_bitrate(BitrateSettings {
                            start_bitrate_bps: Some(u64::from(start)),
                            ..Default::default()
                        });
                    }
                    configured = desired;
                }
                if fresh_geometry || mode_changed || configured_video != settings {
                    configured_video = settings;
                    set_sender(&sender, configured, configured_video);
                    next_frame = now;
                    last_present = None;
                    last_content = None;
                }
                let hold_video = hold_video_until.is_some();
                if fresh_geometry || mode_changed || hold_video != was_holding_video
                    || last_status.is_none_or(|sent| sent.elapsed() >= Duration::from_millis(730)) {
                    let (width, height) = Patches::dimensions(&frame);
                    send(&channels.control, json!({
                        "type":"status", "mode":if configured == Profile::Patches { StreamMode::Patches } else { StreamMode::Video },
                        "generation":epoch, "revision":input_revision, "width":width, "height":height,
                        "source_width":frame.geometry.width, "source_height":frame.geometry.height,
                        "display":crate::screen::source_id(frame.geometry.source),
                        "tile_cache":true,"detail_pipeline":true,"keep_view_lease":device.role == Role::View,
                        "compact_focus":device.role == Role::View || supports_fit_handoff, "text_input":true,
                        "ordered_drag":device.role == Role::Control,"click_receipt":device.role == Role::Control,
                        "native_cursor":cfg!(windows) && !rill.synthetic,
                        "hold_video":hold_video,
                        "bitrate":bitrate, "rtt":feedback.rtt, "cursor":frame.cursor, "cursor_seq":cursor_seq,
                    }));
                    last_status = Some(now);
                }
                let enhanced = detail_request.is_some_and(|r| r.cache && r.retain && r.pipeline);
                let cursor_budget = (bitrate / 10).clamp(1_200, 16_000);
                if supports_cursor_shape && sent_cursor_shape != frame.cursor_shape
                    && send(&channels.control, json!({"type":"cursor_shape", "shape":frame.cursor_shape.as_deref()})) {
                    sent_cursor_shape = frame.cursor_shape.clone();
                }
                if (enhanced || supports_cursor_shape) && now >= next_cursor && frame.cursor != last_cursor && channels.fast.buffered_amount() < 512 {
                    let coord = |v: f32| (v.clamp(0.,1.) * 65534.).round() as u16;
                    let (x,y) = frame.cursor.map(|(x,y)| (coord(x),coord(y))).unwrap_or((65535,65535));
                    let mut packet = [0u8;16];
                    packet[..4].copy_from_slice(&epoch.to_le_bytes());
                    packet[4..12].copy_from_slice(&cursor_seq.to_le_bytes());
                    packet[12..14].copy_from_slice(&x.to_le_bytes());
                    packet[14..].copy_from_slice(&y.to_le_bytes());
                    if channels.fast.send(&packet,true).is_ok() {
                        last_cursor = frame.cursor;
                        next_cursor = now + Duration::from_millis(u64::from((640_000/cursor_budget).max(32)));
                    }
                } else if !enhanced && bitrate >= 96_000 && now >= next_cursor && frame.cursor != last_cursor {
                    send(&channels.fast, json!({"type":"cursor", "generation":epoch, "cursor":frame.cursor, "cursor_seq":cursor_seq}));
                    last_cursor = frame.cursor;
                    next_cursor = now + Duration::from_millis(u64::from((24_000_000 / bitrate).max(32)));
                }
                if now < next_frame { continue; }
                let (max_width, fps, _) = configured_video;
                let desktop_fit = desktop_viewport.filter(|_| configured == Profile::Full);
                let focus = pinned.or_else(|| last_activity.filter(|(_, since)| since.elapsed() <= Duration::from_secs(2)).map(|value| value.0))
                    .or(frame.cursor).or(frame.activity).unwrap_or((0.5, 0.5));
                if configured == Profile::Patches {
                    let quick = quick_updates && profile.current != Profile::Patches;
                    let ceiling = if zoom_detail.is_some() && profile.current >= Profile::Balanced { 1_600_000 } else { 480_000 };
                    let budget = if quick { (bitrate * 65 / 100).clamp(100_000, ceiling) } else { profile.patch_bandwidth };
                    let settling = viewport_changed.is_some_and(|at| {
                        now.saturating_duration_since(at) < Duration::from_millis(700)
                    }) && detail_request.is_some_and(|view| view.progressive && view.zoomed);
                    // A stale fast-link estimate can enqueue hundreds of milliseconds of
                    // old detail just as a higher-latency path receives a new viewport.
                    let budget = if settling && feedback.rtt >= 160 {
                        budget.min(profile.patch_bandwidth).min(36_000)
                    } else { budget };
                    let budget = if enhanced && now < next_cursor { budget.saturating_sub(cursor_budget).max(6_000) } else { budget };
                    let window = if detail_request.is_some_and(|request| request.retain) { 1 } else { patch_window };
                    let queued_bytes = channels.pixels.buffered_amount();
                    let narrow = detail_request.is_some_and(|view| view.narrow_link(budget));
                    let queue_limit = if narrow { 1 } else { 3500 };
                    if queued_bytes < queue_limit {
                        let encode_started = Instant::now();
                        patches.update_viewport(&frame, detail_request);
                        let ready = patches.ready(now, feedback.rtt, window) || (enhanced && patches.followup_due(now));
                        let strip = detail_request.filter(|_| queued_bytes < 512)
                            .and_then(|view| {
                                // A settled viewport can jump old pacing debt once the
                                // local pixel queue is empty. Its bytes still delay the next tile.
                                let urgent = queued_bytes == 0 && settled_viewport == Some(view.id);
                                patches.reading_strip(&frame, view, epoch, budget, now, urgent)
                            });
                        // Fit refinement covers the whole visible viewport instead of just the focused window.
                        let patch_detail = fit_detail.map(|view| DetailRequest { zoomed: true, progressive: false, ..view })
                            .or(detail_request);
                        let payload = strip.or_else(|| if ready { patches.next(&frame, focus, epoch, budget, quick_updates, patch_detail) } else { None });
                        if let Some(payload) = payload {
                            let queued = channels.pixels.send(&payload, true).is_ok();
                            tracing::trace!(generation=epoch, id=u32::from_le_bytes(payload[4..8].try_into().unwrap()), kind=payload[24], bytes=payload.len(), encode_and_queue_us=encode_started.elapsed().as_micros() as u64, capture_age_ms=frame.captured.elapsed().as_millis() as u64, queued, "pixel update");
                        }
                    }
                    next_frame = now + Duration::from_millis(if quick || enhanced { 16 } else { 72 });
                } else {
                    if last_present != Some(frame.captured) {
                        last_present = Some(frame.captured);
                        let content = Some(frame.damage.as_ref().map(|d| d.serial).unwrap_or_else(|| {
                            let mut hash = DefaultHasher::new();
                            frame.pixels.as_raw().hash(&mut hash);
                            hash.finish()
                        }));
                        // Keep a sparse refresh for quiet screens and resume at full cadence on a change.
                        if content != last_content || last_video.is_none_or(|sent| sent.elapsed() >= Duration::from_millis(400)) {
                            let pinned_region = pinned.map(|point| Region::around(point, 0.2, 0.2));
                            let zoomed_view = detail_request.filter(|r| r.zoomed && r.rendered().is_some());
                            let regions = if configured == Profile::Full || fast_fit {
                                [None; 3]
                            } else if let Some(view) = zoomed_view {
                                [Some(view.viewport()), None, None]
                            } else if device.role == Role::View {
                                [detail_request.filter(|request| request.zoomed).map(DetailRequest::viewport).or(pinned_region),
                                    frame.focused_window, frame.mouse_radius()]
                            } else {
                                [pinned_region.or_else(|| (configured == Profile::Economy).then(|| Region::around(focus, 0.2, 0.2))), None, None]
                            };
                            let desktop_fit = desktop_fit.map(|size| (size, Profile::Full.settings(device.role).0));
                            video.capture_frame(&to_video(&frame, max_width, &regions, detail_request, desktop_fit, &mut rgba));
                            last_content = content;
                            last_video = Some(now);
                        }
                    }
                    let period = Duration::from_secs_f64(1.0 / f64::from(fps));
                    next_frame += period;
                    if next_frame <= now { next_frame = now + period; }
                }
            }
        }
    }
    if path_live {
        rill.screen.viewers.fetch_sub(1, Ordering::Relaxed);
    }
    rill.leases.lock().unwrap().release(&device, &id);
    pc.close();
}

fn video_settings(profile: Profile, role: Role, desktop_viewport: Option<[u32; 2]>) -> (u32, u32, u32) {
    let (limit, fps, rate) = profile.settings(role);
    let edge = desktop_viewport.map_or(0, |[w, h]| w.max(h));
    match edge {
        1921.. if profile == Profile::Full => (2560, fps, 5_500_000),
        _ if profile == Profile::Full && edge > limit => (1920, fps, 4_000_000),
        _ => (limit, fps, rate),
    }
}

fn set_sender(sender: &RtpSender, profile: Profile, (_, fps, rate): (u32, u32, u32)) {
    let mut params = sender.parameters();
    params.set_degradation_preference(DegradationPreference::MaintainResolution);
    for encoding in &mut params.encodings {
        encoding.active = profile != Profile::Patches;
        encoding.max_framerate = Some(fps as f64);
        encoding.max_bitrate = Some(u64::from(rate));
    }
    let _ = sender.set_parameters(params);
}

async fn sample_video_loss(pc: &PeerConnection) -> f64 {
    // The sender's bandwidth estimate depends on the current media profile and can
    // stay low on quiet screens. Capacity comes from the viewer's data-channel probes.
    let mut loss = 0.0_f64;
    if let Ok(stats) = pc.get_stats().await {
        for stat in &stats {
            if let RtcStats::RemoteInboundRtp(report) = stat {
                loss = loss.max(report.remote_inbound.fraction_lost * 100.0);
            }
        }
    }
    loss
}

fn to_video(
    frame: &Frame,
    maximum: u32,
    regions: &[Option<Region>],
    detail: Option<DetailRequest>,
    desktop_fit: Option<([u32; 2], u32)>,
    rgba: &mut Vec<u8>,
) -> VideoFrame<I420Buffer> {
    let detail_size = detail.and_then(DetailRequest::rendered);
    let rendered = detail_size.or(desktop_fit.map(|(size, _)| size));
    let fit = |limit, size| patches::fit_viewer(frame.geometry.width, frame.geometry.height, limit, size);
    let (mut width, mut height) = fit(maximum, rendered);
    if let Some((_, baseline)) = desktop_fit.filter(|_| detail_size.is_none()) {
        // A tall or narrow viewport can have a large edge but little room for the source aspect.
        let (min_width, min_height) = fit(maximum.min(baseline), None);
        width = width.max(min_width);
        height = height.max(min_height);
    }
    let covers_screen = regions.iter().flatten().any(|region| {
        region.left == 0.0 && region.top == 0.0 && region.right == 1.0 && region.bottom == 1.0
    });
    let soften_background = width >= 80 && height >= 80 && regions.iter().any(Option::is_some) && !covers_screen;
    let source_size = frame.pixels.dimensions();
    if !soften_background && near_native_scale(source_size, (width, height)) {
        let mut source = rgb_to_i420(&frame.pixels, rgba);
        let buffer = if source_size == (width, height) {
            source
        } else {
            source.scale(width as i32, height as i32)
        };
        return VideoFrame::new(VideoRotation::VideoRotation0, buffer);
    }

    let zoomed_view = rendered.is_some() && detail.is_some_and(|r| r.zoomed);
    let rgb = if frame.pixels.dimensions() == (width, height) {
        Cow::Borrowed(frame.pixels.as_ref())
    } else {
        Cow::Owned(resize(
            frame.pixels.as_ref(),
            width,
            height,
            FilterType::Triangle,
        ))
    };
    if !soften_background {
        return VideoFrame::new(VideoRotation::VideoRotation0, rgb_to_i420(&rgb, rgba));
    }
    let (w, h) = if zoomed_view {
        patches::fit(width, height, 96)
    } else {
        (width / 2, height / 2)
    };
    let reduced = resize(rgb.as_ref(), w, h, FilterType::Triangle);
    let mut background = resize(&reduced, width, height, FilterType::Triangle);
    for region in regions.iter().flatten() {
        let left = (region.left * width as f32) as u32;
        let top = (region.top * height as f32) as u32;
        let right = (region.right * width as f32).ceil() as u32;
        let bottom = (region.bottom * height as f32).ceil() as u32;
        let foreground = crop_imm(rgb.as_ref(), left, top, right - left, bottom - top).to_image();
        overlay(&mut background, &foreground, i64::from(left), i64::from(top));
    }
    VideoFrame::new(VideoRotation::VideoRotation0, rgb_to_i420(&background, rgba))
}

fn near_native_scale(source: (u32, u32), encoded: (u32, u32)) -> bool {
    // Stronger native downscales can lose small glyph strokes. Keep the RGB
    // triangle filter below 90% of the source size on either axis.
    u64::from(encoded.0) * 10 >= u64::from(source.0) * 9
        && u64::from(encoded.1) * 10 >= u64::from(source.1) * 9
}

#[test]
fn native_scaler_is_limited_to_near_source_resolution() {
    assert!(near_native_scale((1920, 1080), (1920, 1080)));
    assert!(near_native_scale((1920, 1080), (1768, 992)));
    assert!(!near_native_scale((1920, 1080), (1080, 604)));
    assert!(!near_native_scale((1920, 1080), (1768, 950)));
}

fn rgb_to_i420(rgb: &image::RgbImage, rgba: &mut Vec<u8>) -> I420Buffer {
    let (width, height) = rgb.dimensions();
    rgba.clear();
    rgba.reserve(width as usize * height as usize * 4);
    rgba.extend(
        rgb.pixels()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255]),
    );
    let mut i420 = I420Buffer::new(width, height);
    let (y_stride, u_stride, v_stride) = i420.strides();
    let (y, u, v) = i420.data_mut();
    abgr_to_i420(
        rgba,
        width * 4,
        y,
        y_stride,
        u,
        u_stride,
        v,
        v_stride,
        width as i32,
        height as i32,
    );
    i420
}
