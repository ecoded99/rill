const dgram = require("node:dgram");
const { spawn } = require("node:child_process");
const { createInterface } = require("node:readline");
const { mkdirSync, mkdtempSync } = require("node:fs");
const { join, resolve } = require("node:path");
const { networkInterfaces } = require("node:os");
const { setTimeout: pause } = require("node:timers/promises");
const workspace = resolve(__dirname, "..");
const { chromium } = require(require.resolve("playwright", { paths: [join(workspace, "desktop")] }));

const suite = process.argv[2] ?? "network";
if (!["network", "freshness", "permissions"].includes(suite)) {
  throw Error("Choose network, freshness, or permissions.");
}
const direct = suite !== "network";
const viewOnly = suite === "permissions";
const interfaces = Object.values(networkInterfaces()).flat()
  .filter(nic => nic?.family === "IPv4" && !nic.internal && !nic.address.startsWith("169.254."));
const address = process.env.RILL_TEST_IP
  ?? interfaces.find(nic => /^(192\.168\.|10\.|172\.(1[6-9]|2\d|3[01])\.)/.test(nic.address))?.address
  ?? interfaces[0]?.address;
if (!address) throw Error("Set RILL_TEST_IP to a local IPv4 address.");
const hostPort = Number(process.env.RILL_TEST_PORT ?? (viewOnly ? 35826 : direct ? 35823 : 35822));
if (!Number.isInteger(hostPort) || hostPort < 1024 || hostPort > 65535) throw Error("Invalid test port.");
const ports = { host: hostPort, web: 5173 };
const shape = { bps: 128_000, delay: 150, loss: 0.02, down: false, epoch: 0 };
let seed = 43195;
const measurements = { received: 0, sent: 0, ignored: 0, lost: 0, queuedOut: 0, viewerBytes: 0 };

function lossRandom() {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return seed / 4294967296;
}

async function boundSocket() {
  const udp = dgram.createSocket("udp4");
  await new Promise((done, reject) => {
    udp.once("error", reject);
    udp.bind({ address, port: 0 }, done);
  });
  return udp;
}

function forward(input, output, target, source, downstream = false) {
  let freeAt = 0;
  input.on("message", (packet, info) => {
    measurements.received++;
    if (shape.down) return;
    const real = target();
    const expected = source();
    if (!real || !expected || info.port !== expected.port || info.address !== expected.address) {
      measurements.ignored++;
      return;
    }
    if (lossRandom() < shape.loss) {
      measurements.lost++;
      return;
    }
    const now = performance.now();
    if (freeAt - now > 450) {
      measurements.queuedOut++;
      return;
    }
    const then = shape.epoch;
    freeAt = Math.max(freeAt, now) + (packet.length + 28) * 8000 / shape.bps;
    const transit = setTimeout(() => {
      if (!shape.down && shape.epoch === then) {
        output.send(packet, real.port, real.address);
        measurements.sent++;
        if (downstream) measurements.viewerBytes += packet.length + 28;
      }
    }, freeAt - now + shape.delay);
    transit.unref();
  });
}

function startHost(invite, extra = []) {
  const build = process.env.CARGO_TARGET_DIR ?? join(workspace, "target");
  const exe = process.env.RILL_TEST_HOST_EXE ?? join(build, "release", "rill-host.exe");
  const runs = join(workspace, ".rill-test");
  mkdirSync(runs, { recursive: true });
  const state = mkdtempSync(join(runs, "network-"));
  const host = spawn(exe, ["--synthetic", "--port", String(ports.host), "--state", state, invite, ...extra], {
    windowsHide: true, stdio: ["ignore", "pipe", "ignore"],
  });
  const code = new Promise((done, fail) => {
    const lines = createInterface({ input: host.stdout });
    lines.on("line", line => { if (line.startsWith("rill1.")) done(line); });
    host.once("error", fail);
    host.once("exit", code => fail(Error("Test host exited with code " + code)));
  });
  return { host, code };
}

function patchMode(page, limit = 30_000, maxRate) {
  return page.waitForFunction(maximum => {
    const canvas = document.getElementById("patch-canvas");
    const route = document.getElementById("route").textContent;
    const rate = Number(route.match(/(\d+) kbps/)?.[1]);
    return !document.getElementById("waiting").hidden ? false :
      !canvas.hidden && canvas.width >= 480 && (!maximum || rate <= maximum);
  }, maxRate, { timeout: limit });
}

function marker() {
  const canvas = document.getElementById("patch-canvas");
  const [red, green] = canvas.getContext("2d").getImageData(279, 39, 1, 1).data;
  return green > red;
}

async function clickMarker(page) {
  const box = await page.locator("#surface").boundingBox();
  const initial = await page.evaluate(marker);
  const start = performance.now();
  await page.mouse.click(box.x + box.width * .58125, box.y + box.height * .145);
  const changed = await page.waitForFunction(initial => {
    const canvas = document.getElementById("patch-canvas");
    const [red, green] = canvas.getContext("2d").getImageData(279, 39, 1, 1).data;
    return !canvas.hidden && (green > red) !== initial;
  }, initial, { timeout: 8000 }).catch(() => null);
  return changed ? Math.round(performance.now() - start) : null;
}

async function benchmarkLink(page) {
  Object.assign(shape, { bps: 128_000, delay: 150, loss: 0.02 });
  await patchMode(page, 30_000, 175);
  console.log(JSON.stringify({ benchmark: "128 kbps", route: await page.locator("#route").textContent() }));
  const bytesBefore = measurements.viewerBytes;
  const measuredFrom = performance.now();
  const actionCount = Number(process.env.RILL_TEST_ACTIONS ?? 100);
  if (!Number.isInteger(actionCount) || actionCount < 1 || actionCount > 100) throw Error("Invalid action count.");
  const times = [];
  for (let attempt = 0; attempt < actionCount; ++attempt) {
    times.push(await clickMarker(page));
    if ((attempt + 1) % 25 === 0) {
      console.log(JSON.stringify({ checked: attempt + 1, withinTwoSeconds: times.filter(ms => ms !== null && ms <= 2000).length }));
    }
    await pause(75);
  }
  const sorted = times.filter(ms => ms !== null).sort((a, b) => a - b);
  const passed = times.filter(ms => ms !== null && ms <= 2000).length;
  const deliveredKbps = (measurements.viewerBytes - bytesBefore) * 8 / (performance.now() - measuredFrom);
  console.log(JSON.stringify({ actions: actionCount, passed, missed: actionCount - sorted.length,
    median: sorted[Math.ceil(actionCount / 2) - 1], p95: sorted[Math.ceil(actionCount * .95) - 1],
    worst: sorted.at(-1), deliveredKbps: Math.round(deliveredKbps), datagrams: measurements }));
  shape.bps = 32_000;
  await pause(4000);
  // The proxy sets the link rate. The client's separate capacity estimate can lag the transition.
  await patchMode(page, 20_000);
  const at32KbpsMs = await clickMarker(page);
  console.log(JSON.stringify({ at32KbpsMs, route: await page.locator("#route").textContent() }));
  const peersBeforeOutage = await page.evaluate(() => window.rillLabPeers.length);
  const outageAt = performance.now();
  shape.down = true;
  shape.epoch++;
  await page.locator("#waiting").waitFor({ state: "visible", timeout: 4900 });
  // Include the time the path was still considered viable in the total outage.
  await pause(5000 - (performance.now() - outageAt));
  shape.down = false;
  const upAt = performance.now();
  try {
    // Recovery requires a fresh image. The adaptive host can resume with patches or video.
    await page.locator("#waiting").waitFor({ state: "hidden", timeout: 8000 });
  } catch (error) {
    const status = await page.locator("#waiting").textContent();
    const route = await page.locator("#route").textContent();
    const ice = await page.evaluate(() => window.rillLabPeers.map(peer => peer.iceConnectionState));
    throw new Error(`No fresh image after eight seconds: ${status} (${route}, ICE ${ice.join(", ")})`, { cause: error });
  }
  const afterOutageMs = Math.round(performance.now() - upAt);
  const peersAfterOutage = await page.evaluate(() => window.rillLabPeers.length);
  console.log(JSON.stringify({ afterOutageMs, redialed: peersAfterOutage > peersBeforeOutage,
    route: await page.locator("#route").textContent() }));
  Object.assign(shape, { bps: 1_000_000, delay: 10, loss: 0.0 });
  const upRateAt = performance.now();
  await page.waitForFunction(() => {
    const video = document.getElementById("remote-video");
    return !video.hidden && video.currentTime > 0 && document.getElementById("waiting").hidden;
  }, undefined, { timeout: 35_000 });
  const upgradeToVideoMs = Math.round(performance.now() - upRateAt);
  console.log(JSON.stringify({ at32KbpsMs, afterOutageMs, upgradeToVideoMs }));
  if (passed < actionCount * .95 || at32KbpsMs === null || at32KbpsMs > 8000 || afterOutageMs > 8000) {
    throw Error("The weak-link benchmark missed its acceptance target");
  }
}

async function main() {
  const toHost = await boundSocket();
  const toViewer = await boundSocket();
  let hostTarget, viewerTarget;
  forward(toHost, toViewer, () => hostTarget, () => viewerTarget);
  forward(toViewer, toHost, () => viewerTarget, () => hostTarget, true);
  const local = startHost(viewOnly ? "--view-invite" : "--control-invite", direct ? ["--cap-kbps", "128"] : []);
  let browser;
  try {
    const invitation = await local.code;
    browser = await chromium.launch({
      channel: "msedge",
      args: ["--disable-features=WebRtcHideLocalIpsWithMdns"],
    });
    const page = await browser.newPage();
    await page.exposeFunction("rillLabEndpoint", (side, real) => {
      if (side === "host") hostTarget = real;
      if (side === "viewer") viewerTarget = real;
    });
    await page.addInitScript(({ ip, hostPort, viewerPort, direct }) => {
      const Rtc = window.RTCPeerConnection;
      window.rillLabPeers = [];
      window.rillLabChannels = {};
      const rewrite = (sdp, side) => {
        if (direct) return sdp;
        const port = side === "host" ? hostPort : viewerPort;
        let target;
        const edited = sdp.split("\r\n").flatMap(line => {
          if (!line.startsWith("a=candidate:")) return [line];
          const chunks = line.split(" ");
          if (chunks[2].toLowerCase() !== "udp" || chunks[4] !== ip) return [];
          target ??= Number(chunks[5]);
          if (target !== Number(chunks[5])) return [];
          chunks[5] = String(port);
          return [chunks.join(" ")];
        }).join("\r\n");
        if (target) void window.rillLabEndpoint(side, { address: ip, port: target });
        return edited;
      };
      window.RTCPeerConnection = class extends Rtc {
        constructor(config) {
          super(config);
          window.rillLabPeers.push(this);
          this.addEventListener("datachannel", event => { window.rillLabChannels[event.channel.label] = event.channel; });
        }
        setRemoteDescription(description) {
          return super.setRemoteDescription({ type: description.type, sdp: rewrite(description.sdp, "host") });
        }
        get localDescription() {
          const description = super.localDescription;
          if (!description) return null;
          return { type: description.type, sdp: rewrite(description.sdp, "viewer") };
        }
      };
    }, { ip: address, hostPort: toHost.address().port, viewerPort: toViewer.address().port, direct });
    await page.goto("http://127.0.0.1:" + ports.web);
    await page.locator("#empty-pair").click();
    await page.locator("#pair-code").fill(invitation);
    await page.locator("#confirm-pair").click();
    const attached = await page.waitForFunction(() => {
      const screen = document.getElementById("patch-canvas");
      const video = document.getElementById("remote-video");
      return !document.getElementById("surface").hidden && (!screen.hidden || video.currentTime > 0);
    }, undefined, { timeout: 15_000 }).catch(() => null);
    const observed = await page.evaluate(async () => {
      const pairs = [];
      for (const peer of window.rillLabPeers) {
        const stats = await peer.getStats();
        for (const pair of stats.values()) {
          if (pair.type === "candidate-pair" && pair.nominated) {
            const candidate = stats.get(pair.remoteCandidateId);
            const local = stats.get(pair.localCandidateId);
            pairs.push({ transport: candidate?.protocol, port: candidate?.port, localPort: local?.port,
              state: pair.state, rtt: pair.currentRoundTripTime, rx: pair.bytesReceived, tx: pair.bytesSent });
          }
        }
      }
      return { pairs, ice: window.rillLabPeers.map(peer => [peer.iceConnectionState, peer.connectionState]),
        channels: Object.keys(window.rillLabChannels), route: document.getElementById("route").textContent,
        status: document.getElementById("remote-status").textContent };
    });
    const throughShim = observed.pairs.some(pair => pair.port === toHost.address().port);
    console.log(JSON.stringify({ attached: !!attached, throughShim, ...observed, datagrams: measurements,
      hostPort: hostTarget?.port, viewerPort: viewerTarget?.port }));
    if (!attached || (!direct && !throughShim)) throw Error("The viewer did not establish the requested media path");
    if (viewOnly) {
      await patchMode(page);
      const color = await page.evaluate(marker);
      await page.evaluate(async () => {
        const control = window.rillLabChannels.control;
        const revision = await new Promise(resolve => {
          const observe = event => {
            const packet = JSON.parse(event.data);
            if (packet.type !== "status") return;
            control.removeEventListener("message", observe);
            resolve(packet.revision);
          };
          control.addEventListener("message", observe);
        });
        const click = { type: "input", revision, event: "button", x: .58125, y: .145, button: 0 };
        control.send(JSON.stringify({ ...click, serial: 1, down: true }));
        control.send(JSON.stringify({ ...click, serial: 2, down: false }));
      });
      await pause(2300);
      const inputDenied = (await page.evaluate(marker)) === color;
      const another = await browser.newPage();
      await another.goto("http://127.0.0.1:" + ports.web);
      await another.locator("#empty-pair").click();
      await another.locator("#pair-code").fill(invitation);
      await another.locator("#confirm-pair").click();
      const rejected = await another.waitForFunction(() => document.getElementById("pair-error").textContent.length > 0);
      console.log(JSON.stringify({ viewOnlyInputDenied: inputDenied, inviteReuseRejected: !!rejected }));
      if (!inputDenied || !rejected) throw Error("Device access did not match its grant");
      return;
    }
    if (suite === "network") {
      await benchmarkLink(page);
      return;
    }
    const stale = await page.evaluate(async () => {
      const control = window.rillLabChannels.control;
      const status = await new Promise(resolve => {
        const capture = event => {
          const packet = JSON.parse(event.data);
          if (packet.type === "status") {
            control.removeEventListener("message", capture);
            resolve(packet);
          }
        };
        control.addEventListener("message", capture);
      });
      control.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ type: "waiting" }) }));
      const wasStale = !document.getElementById("waiting").hidden;
      control.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ ...status, generation: status.generation + 1 }) }));
      return { wasStale, stillWaitingForPixels: !document.getElementById("waiting").hidden };
    });
    console.log(JSON.stringify(stale));
    if (!stale.wasStale || !stale.stillWaitingForPixels) throw Error("The viewer claimed it was live before new pixels arrived");
  } finally {
    shape.down = true;
    shape.epoch++;
    await browser?.close();
    local.host.kill();
    toHost.close();
    toViewer.close();
  }
}

main().catch(error => {
  console.error(error.message.replace(/rill1\.[A-Za-z0-9_-]+/g, "<test invitation>"));
  process.exitCode = 1;
});
