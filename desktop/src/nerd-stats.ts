export type StreamMode = "video" | "patches";
export type Recovery = "initial" | "playing" | "waiting" | "redialed";

export type NerdStats = {
  mode: StreamMode | null;
  recovery: Recovery;
  path?: "Direct ICE" | "TURN relay";
  rttMs?: number;
  receiveKbps?: number;
  videoLoss?: number;
  videoSize?: [number, number];
  decodedFps?: number;
  droppedFrames?: number;
};

type Sample = { id: string; timestamp: number };
type TrafficSample = Sample & { pairId?: string; bytes?: number };
type VideoSample = Sample & { pairId?: string; received?: number; lost?: number; decoded?: number };

function number(value: unknown, minimum = 0): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value >= minimum ? value : undefined;
}

function delta(value?: number, previous?: number): number | undefined {
  if (value !== undefined && previous !== undefined && value >= previous) return value - previous;
}

function direct(type: unknown): boolean {
  return type === "host" || type === "srflx" || type === "prflx";
}

export class NerdStatsSampler {
  private traffic?: TrafficSample;
  private video?: VideoSample;

  resetVideo(): void { this.video = undefined; }

  read(report: RTCStatsReport, stats: NerdStats): NerdStats {
    const entries = [...report.values()];
    const inbound = entries.find(entry => entry.type === "inbound-rtp" &&
      (entry.kind ?? entry.mediaType) === "video");
    const transports = entries.filter(entry => entry.type === "transport");
    const transport = transports.find(entry => entry.id === inbound?.transportId) ??
      (transports.length === 1 ? transports[0] : undefined);
    const pairId = transport?.selectedCandidatePairId;
    const pair = typeof pairId === "string" ? report.get(pairId) : undefined;
    if (pair?.type === "candidate-pair") {
      const rtt = number(pair.currentRoundTripTime);
      if (rtt !== undefined) stats.rttMs = rtt * 1000;
      const local = report.get(pair.localCandidateId)?.candidateType;
      const remote = report.get(pair.remoteCandidateId)?.candidateType;
      if (local === "relay" || remote === "relay") stats.path = "TURN relay";
      else if (direct(local) && direct(remote)) stats.path = "Direct ICE";
    }

    const traffic = transport && {
      id: transport.id, timestamp: transport.timestamp, pairId, bytes: number(transport.bytesReceived),
    };
    const previousTraffic = this.traffic;
    this.traffic = traffic;
    const samePath = traffic && previousTraffic && traffic.id === previousTraffic.id && traffic.pairId === previousTraffic.pairId;
    if (samePath) {
      const elapsed = traffic.timestamp - previousTraffic.timestamp;
      const bytes = delta(traffic.bytes, previousTraffic.bytes);
      if (elapsed > 0 && bytes !== undefined) stats.receiveKbps = bytes * 8 / elapsed;
    }

    const previousVideo = this.video;
    this.video = undefined;
    if (stats.mode !== "video" || !inbound) return stats;
    const video = {
      id: inbound.id, timestamp: inbound.timestamp, pairId, received: number(inbound.packetsReceived),
      lost: number(inbound.packetsLost, -Infinity), decoded: number(inbound.framesDecoded),
    };
    this.video = video;
    const width = number(inbound.frameWidth, 1);
    const height = number(inbound.frameHeight, 1);
    if (width !== undefined && height !== undefined) stats.videoSize = [width, height];
    stats.droppedFrames = number(inbound.framesDropped);
    if (previousVideo && previousVideo.id === video.id && previousVideo.pairId === video.pairId &&
      video.timestamp > previousVideo.timestamp) {
      const elapsed = video.timestamp - previousVideo.timestamp;
      const decoded = delta(video.decoded, previousVideo.decoded);
      if (decoded !== undefined) stats.decodedFps = decoded * 1000 / elapsed;
      const received = delta(video.received, previousVideo.received);
      const lost = delta(video.lost, previousVideo.lost);
      if (received !== undefined && lost !== undefined && received + lost > 0) {
        stats.videoLoss = lost * 100 / (received + lost);
      }
    }
    return stats;
  }
}

const RecoveryLabels: Record<Recovery, string> = {
  initial: "Connecting", playing: "Playing", waiting: "Waiting for picture", redialed: "Reconnecting",
};

export function statsRows(stats: NerdStats): [string, string | undefined][] {
  return [
    ["Mode", stats.mode === "video" ? "Video" : stats.mode === "patches" ? "Patches" : undefined],
    ["Path", stats.path],
    ["Recovery", stats.recovery === "playing" && stats.mode === null ? RecoveryLabels.waiting : RecoveryLabels[stats.recovery]],
    ["ICE RTT", stats.rttMs === undefined ? undefined : `${Math.round(stats.rttMs)} ms`],
    ["Receive rate", stats.receiveKbps === undefined ? undefined : `${Math.round(stats.receiveKbps)} kbps`],
    ["Video packet loss", stats.videoLoss === undefined ? undefined : `${stats.videoLoss.toFixed(1)}%`],
    ["Decoded size", stats.videoSize?.join(" × ")],
    ["Decoded FPS", stats.decodedFps?.toFixed(1)],
    ["Dropped frames", stats.droppedFrames?.toString()],
  ];
}
