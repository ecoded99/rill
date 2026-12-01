import { request, type Remote, type Route } from "./protocol";
import { NerdStatsSampler, type NerdStats, type Recovery, type StreamMode } from "./nerd-stats";

export type Status = {
  type: "status"; mode: "video" | "patches"; generation: number;
  revision: number; width: number; height: number; bitrate: number; rtt: number;
  cursor: [number, number] | null;
  display?: string;
};

export type DisplayChoice = { id: string; label: string; primary?: boolean };
export type DisplayCatalog = { displays: DisplayChoice[]; selected: string | null; can_select: boolean };

export type SessionEvents = {
  route(peer: Route | null): void;
  track(stream: MediaStream): void;
  status(info: Status): void;
  displays(catalog: DisplayCatalog | null): void;
  cursor(generation: number, position: Status["cursor"]): void;
  patch(data: ArrayBuffer, ack: (id: number) => void): void;
  warning(message: string): void;
  stats(info: NerdStats): void;
  age(): number;
  videoViewport(): [number, number] | null;
};

type Offer = { session: string; sdp: string; ice_servers: RTCIceServer[] };
type Probe = { sent: number; bytes: number };
type BandwidthProbe = { id: number; sent: number; first: number };

export class RemoteSession {
  private readonly paths: Path[];
  private active: Path | null = null;
  private timer: number;
  private wins = 0;
  private winner: Path | null = null;
  private lease = Date.now() * 1000;
  private lastSwitch = -Infinity;
  private closed = false;
  private focus = { x: 0.5, y: 0.5, pinned: false };
  private inputSerial = 0;
  private lastPointerMove = -Infinity;
  private pointerMoveTimer: number | undefined;
  private pendingPointerMove: { point: { x: number; y: number }; ordered: boolean } | undefined;
  private revision = 0;
  private displayCatalog: DisplayCatalog | null = null;
  private sentVideoViewport: [number, number] | null = null;
  private recovery: Recovery = "initial";
  private recoveryDeadline: number | null = null;
  private statsSampler: NerdStatsSampler | null = null;
  private statsPending = false;
  private nextStatsAt = 0;
  private streamMode: StreamMode | null = null;
  private streamGeneration: number | null = null;

  constructor(private host: Remote, private events: SessionEvents) {
    this.paths = host.routes.map(route => new Path(host, route, this));
    for (const path of this.paths) void path.open();
    this.timer = window.setInterval(() => this.tick(), 850);
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.statsSampler = null;
    clearInterval(this.timer);
    this.clearPointerMove();
    this.active?.send("control", { type: "deactivate" });
    for (const path of this.paths) path.close();
    this.active = null;
  }

  input(event: object): void {
    this.clearPointerMove();
    this.sendInput("control", event);
  }

  movePointer(point: { x: number; y: number }, ordered: boolean): void {
    if (this.host.role !== "control" || !this.active?.viable || !this.revision) return;
    this.pendingPointerMove = { point, ordered };
    if (this.pointerMoveTimer !== undefined) return;
    const delay = this.lastPointerMove + 40 - performance.now();
    if (delay <= 0) this.flushPointerMove();
    else this.pointerMoveTimer = window.setTimeout(() => this.flushPointerMove(), delay);
  }

  private flushPointerMove(): void {
    const move = this.pendingPointerMove;
    this.clearPointerMove();
    if (!move) return;
    this.lastPointerMove = performance.now();
    this.sendInput(move.ordered ? "control" : "fast", { event: "move", ...move.point });
  }

  private clearPointerMove(): void {
    window.clearTimeout(this.pointerMoveTimer);
    this.pointerMoveTimer = undefined;
    this.pendingPointerMove = undefined;
  }

  private sendInput(channel: "control" | "fast", event: object): void {
    if (this.host.role !== "control" || !this.active?.viable || !this.revision) return;
    this.active.send(channel, {
      type: "input", revision: this.revision, serial: ++this.inputSerial, ...event,
    });
  }

  selectDisplay(id: string): void {
    if (this.host.role === "control" && this.active?.viable && this.displayCatalog?.can_select
      && this.displayCatalog.displays.some(display => display.id === id)) {
      this.active.send("control", { type: "select_display", id });
    }
  }

  setFocus(x: number, y: number, pinned: boolean): void {
    this.focus = { x, y, pinned };
    this.active?.send("control", { type: "focus", ...this.focus });
  }

  pictureDisplayed(): void {
    this.recovery = "playing";
    this.recoveryDeadline = null;
  }

  setStatsVisible(visible: boolean): void {
    if (this.closed || visible === (this.statsSampler !== null)) return;
    this.statsSampler = visible ? new NerdStatsSampler() : null;
    if (visible) {
      this.events.stats(this.statsState());
      void this.pollStats();
    }
  }

  private statsState(): NerdStats {
    return { mode: this.streamMode, recovery: this.recovery };
  }

  private setStreamMode(mode: unknown, generation: number | null): void {
    const next = mode === "video" || mode === "patches" ? mode : null;
    if (this.streamMode === next && this.streamGeneration === generation) return;
    this.streamMode = next;
    this.streamGeneration = generation;
    if (this.statsSampler) {
      this.statsSampler.resetVideo();
      this.events.stats(this.statsState());
    }
  }

  private async pollStats(): Promise<void> {
    const sampler = this.statsSampler;
    if (!sampler || this.statsPending || performance.now() < this.nextStatsAt) return;
    this.nextStatsAt = performance.now() + 2500;
    const path = this.active;
    const peer = path?.connection;
    if (!peer) {
      this.events.stats(this.statsState());
      return;
    }
    const generation = this.streamGeneration;
    const mode = this.streamMode;
    const current = () => this.statsSampler === sampler && this.active === path && path.connection === peer &&
      this.streamGeneration === generation && this.streamMode === mode;
    this.statsPending = true;
    try {
      const report = await peer.getStats();
      if (current()) this.events.stats(sampler.read(report, this.statsState()));
    } catch {
      if (current()) this.events.stats(this.statsState());
    } finally {
      this.statsPending = false;
    }
  }

  onMessage(path: Path, message: string | ArrayBuffer): void {
    if (typeof message === "string") {
      const value = JSON.parse(message);
      if (value.type === "pong") {
        path.pong(value.id, value.padding?.length ?? 0);
        this.choose();
      } else if (value.type === "bandwidth_probe") {
        if (path.measureBandwidth(value.id, value.part, value.padding?.length ?? 0)) {
          path.feedback(path === this.active ? this.events.age() : 0);
        }
      } else if (path === this.active && value.type === "displays" && Array.isArray(value.displays)) {
        this.displayCatalog = value as DisplayCatalog;
        this.events.displays(this.displayCatalog);
      } else if (path === this.active && value.type === "status") {
        if (this.revision !== value.revision) this.clearPointerMove();
        this.revision = value.revision;
        this.setStreamMode(value.mode, value.generation);
        this.events.status(value as Status);
        this.reportVideoViewport();
        if (this.recovery === "waiting") this.recoveryDeadline ??= performance.now() + 4000;
      } else if (path === this.active && value.type === "cursor") {
        this.events.cursor(value.generation, value.cursor);
      } else if (path === this.active && value.type === "waiting") {
        this.clearPointerMove();
        this.revision = 0;
        this.recoveryDeadline = null;
        this.setStreamMode(null, null);
        this.events.warning("Waiting for the host display…");
      }
    } else if (path === this.active) {
      this.events.patch(message, id => path.send("control", { type: "patch_ack", id }));
    }
  }

  onTrack(path: Path): void {
    if (path === this.active && path.stream) this.events.track(path.stream);
  }

  private tick(): void {
    for (const path of this.paths) path.ping();
    this.choose();
    // Control connectivity can recover while the media association stays stalled.
    // Redial once after the resumed host reports capture but no fresh picture arrives.
    if (this.active && this.recoveryDeadline !== null && performance.now() >= this.recoveryDeadline) {
      this.recovery = "redialed";
      this.active.reset();
      this.choose();
    }
    if (this.active) {
      this.reportVideoViewport();
      this.active.feedback(this.events.age());
    } else if (this.paths.every(path => path.problem)) {
      this.events.warning(this.paths.map(path => path.problem).filter(Boolean)[0] ?? "Looking for the host…");
    }
    void this.pollStats();
  }

  private reportVideoViewport(): void {
    if (!this.active?.viable) return;
    const size = this.events.videoViewport();
    if (!size || (size[0] === this.sentVideoViewport?.[0] && size[1] === this.sentVideoViewport?.[1])) return;
    if (this.active.send("control", { type: "video_viewport", size })) this.sentVideoViewport = size;
  }

  choose(): void {
    if (this.closed) return;
    const ready = this.paths.filter(path => path.viable).sort((a, b) => a.score - b.score);
    const best = ready[0] ?? null;
    if (!this.active?.viable) {
      if (best || this.active) this.switch(best);
      return;
    }
    if (!best || best === this.active || best.samples < 3 || best.score > this.active.score * 0.75) {
      this.wins = 0;
      this.winner = null;
      return;
    }
    // Only count distinct measurements from the alternative path.
    if (best.measurement === best.counted) return;
    best.counted = best.measurement;
    this.wins = best === this.winner ? this.wins + 1 : 1;
    this.winner = best;
    if (this.wins >= 3 && performance.now() - this.lastSwitch >= 4000) this.switch(best);
  }

  private switch(path: Path | null): void {
    this.clearPointerMove();
    // The host expires an unreachable lease. A queued deactivation can delay activation on recovery.
    if (this.active?.viable) this.active.send("control", { type: "deactivate" });
    this.active = path;
    this.revision = 0;
    this.displayCatalog = null;
    this.events.displays(null);
    this.sentVideoViewport = null;
    this.recoveryDeadline = null;
    if (this.recovery === "playing") this.recovery = "waiting";
    this.streamMode = null;
    this.streamGeneration = null;
    if (this.statsSampler) {
      this.statsSampler = new NerdStatsSampler();
      this.events.stats(this.statsState());
    }
    this.wins = 0;
    this.winner = null;
    this.lastSwitch = performance.now();
    this.events.route(path?.route ?? null);
    if (path) {
      path.send("control", { type: "activate", serial: ++this.lease, independent_patches: true });
      this.reportVideoViewport();
      path.send("control", { type: "focus", ...this.focus });
      if (path.stream) this.events.track(path.stream);
    }
  }
}

class Path {
  private pc: RTCPeerConnection | null = null;
  private channels: Record<string, RTCDataChannel> = {};
  private pending = new Map<number, Probe>();
  private bandwidthProbe: BandwidthProbe | null = null;
  private measuredAt = -Infinity;
  private lastCapacityProbe = -Infinity;
  private feedbackSequence = 0;
  private small = 0;
  private big = 0;
  private last = -Infinity;
  private lastPing = -Infinity;
  private deadline = 0;
  private started = 0;
  private opening = false;
  private stopped = false;
  private recent: boolean[] = [];
  private losses = 0;
  sequence = 0;
  measurement = 0;
  counted = 0;
  samples = 0;
  stream: MediaStream | null = null;
  problem = "";
  rtt = 0;
  bitrate = 350_000;

  constructor(private host: Remote, readonly route: Route, private session: RemoteSession) {}

  get connection(): RTCPeerConnection | null { return this.pc; }
  get loss(): number { return this.losses / Math.max(16, this.recent.length) * 100; }
  get measured(): boolean { return performance.now() - this.measuredAt < 16_000; }
  get viable(): boolean {
    return this.channels.control?.readyState === "open" && performance.now() - this.last < 2700;
  }
  get score(): number { return this.rtt + 32_768_000 / this.bitrate + this.loss * 12; }

  async open(): Promise<void> {
    if (this.opening || this.pc || this.stopped) return;
    this.opening = true;
    this.started = performance.now();
    this.problem = "";
    try {
      const offer = await request<Offer>(this.host, this.route, "offer", {});
      if (this.stopped) return;
      const pc = new RTCPeerConnection({
        iceServers: offer.ice_servers,
        iceTransportPolicy: this.route.kind === "kamatera" ? "relay" : "all",
        bundlePolicy: "max-bundle",
      });
      this.pc = pc;
      pc.ontrack = event => {
        this.stream = event.streams[0] ?? new MediaStream([event.track]);
        this.session.onTrack(this);
      };
      pc.ondatachannel = event => {
        const channel = event.channel;
        this.channels[channel.label] = channel;
        channel.binaryType = "arraybuffer";
        channel.onmessage = packet => {
          try { this.session.onMessage(this, packet.data); } catch { /* Ignore malformed status. */ }
        };
        channel.onopen = () => this.ping();
      };
      pc.onconnectionstatechange = () => {
        if (this.pc === pc && ["closed", "failed"].includes(pc.connectionState)) this.reset();
      };
      await pc.setRemoteDescription({ type: "offer", sdp: offer.sdp });
      await pc.setLocalDescription(await pc.createAnswer());
      await Promise.race([
        new Promise<void>(resolve => {
          if (pc.iceGatheringState === "complete") resolve();
          pc.addEventListener("icegatheringstatechange", () => {
            if (pc.iceGatheringState === "complete") resolve();
          });
        }),
        new Promise(resolve => setTimeout(resolve, 1600)),
      ]);
      if (this.stopped || this.pc !== pc || !pc.localDescription) return;
      await request(this.host, this.route, "answer", { session: offer.session, sdp: pc.localDescription.sdp });
    } catch (error) {
      this.problem = error instanceof Error ? error.message : "Looking for the host…";
      this.reset();
    } finally {
      this.opening = false;
    }
  }

  send(label: string, data: object): boolean {
    const channel = this.channels[label];
    if (channel?.readyState !== "open") return false;
    if (label === "fast" && channel.bufferedAmount >= 2400) return false;
    if (label === "control" && channel.bufferedAmount >= 8192) {
      // Restart a congested control path so the host releases held inputs.
      this.reset();
      return false;
    }
    try {
      channel.send(JSON.stringify(data));
      return true;
    } catch {
      if (label === "control") this.reset();
      return false;
    }
  }

  feedback(age: number): void {
    this.send("fast", { type: "feedback", sequence: ++this.feedbackSequence,
      bitrate: Math.round(this.bitrate), measured: this.measured,
      rtt: Math.round(this.rtt), loss: this.loss, age });
  }

  ping(): void {
    const now = performance.now();
    if (this.stopped) return;
    if (!this.pc) {
      if (now > this.deadline) void this.open();
      return;
    }
    // Allow a short outage plus a probe round trip before replacing a previously healthy connection.
    if ((this.last === -Infinity && now - this.started > 13_000) || (this.last > 0 && now - this.last > 8500)) {
      this.reset();
      return;
    }
    if (this.channels.fast?.readyState !== "open" || now - this.lastPing < 420) return;
    this.lastPing = now;
    for (const [id, probe] of this.pending) {
      if (now - probe.sent >= 2400) {
        this.pending.delete(id);
        this.record(false);
      }
    }
    const id = ++this.sequence;
    const interval = !this.measured ? 1600 : this.bitrate <= 96_000 ? 3400 : 2400;
    const bandwidthProbe = now - this.lastCapacityProbe >= interval;
    const bytes = bandwidthProbe ? 940 : 12;
    if (bandwidthProbe) {
      this.bandwidthProbe = { id, sent: now, first: 0 };
      this.lastCapacityProbe = now;
    }
    this.pending.set(id, { sent: now, bytes });
    this.send("fast", { type: "ping", id, bytes, bandwidth_probe: bandwidthProbe });
  }

  pong(id: number, padding: number): void {
    const probe = this.pending.get(id);
    if (!probe) return;
    this.pending.delete(id);
    const arrived = performance.now();
    if (this.last > 0 && arrived - this.last >= 2700) {
      this.recent = [];
      this.pending.clear();
      this.measuredAt = -Infinity;
      this.lastCapacityProbe = -Infinity;
      this.rtt = 0;
    }
    this.last = arrived;
    this.samples++;
    this.measurement = id;
    this.record(true);
    const elapsed = this.last - probe.sent;
    this.rtt = this.rtt ? this.rtt * 0.65 + elapsed * 0.35 : elapsed;
    if (!this.measured) {
      if (padding > 900) this.big = this.big ? this.big * 0.5 + elapsed * 0.5 : elapsed;
      else if (probe.bytes <= 900) this.small = this.small ? this.small * 0.6 + elapsed * 0.4 : elapsed;
      if (this.small && this.big) this.bitrate = this.probeRate(928, this.big - this.small);
    }
  }

  measureBandwidth(id: number, part: number, bytes: number): boolean {
    const probe = this.bandwidthProbe;
    const now = performance.now();
    if (probe?.id !== id || now - probe.sent > 2400 || bytes !== 760) return false;
    if (part === 0) {
      probe.first = now;
    } else if (part === 1 && probe.first) {
      const estimate = this.probeRate(bytes, now - probe.first);
      this.bitrate = this.measured && estimate > this.bitrate ? (estimate + this.bitrate) / 2 : estimate;
      this.measuredAt = now;
      this.bandwidthProbe = null;
      return true;
    }
    return false;
  }

  private probeRate(bytes: number, gap: number): number {
    return Math.max(12_000, Math.min(7_000_000, bytes * 8000 / Math.max(1.2, gap)));
  }

  close(): void {
    this.stopped = true;
    this.reset();
  }

  private record(answered: boolean): void {
    this.recent.push(answered);
    if (this.recent.length > 24) this.recent.shift();
    this.losses = this.recent.filter(answer => !answer).length;
  }

  reset(): void {
    const pc = this.pc;
    this.pc = null;
    this.stream = null;
    this.channels = {};
    this.pending.clear();
    this.bandwidthProbe = null;
    this.measuredAt = -Infinity;
    this.lastCapacityProbe = -Infinity;
    this.last = -Infinity;
    this.lastPing = -Infinity;
    this.samples = 0;
    this.small = this.big = this.rtt = 0;
    this.bitrate = 350_000;
    this.losses = 0;
    this.recent = [];
    this.deadline = performance.now() + 1250;
    pc?.close();
  }
}
