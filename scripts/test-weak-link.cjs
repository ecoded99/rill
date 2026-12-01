const assert = require("node:assert/strict");
const dgram = require("node:dgram");
const { spawn } = require("node:child_process");
const { createInterface } = require("node:readline");
const { mkdirSync, mkdtempSync, realpathSync, renameSync, unlinkSync, writeFileSync } = require("node:fs");
const { join, resolve } = require("node:path");
const { networkInterfaces, tmpdir } = require("node:os");
const { setTimeout: pause } = require("node:timers/promises");
const checkLabFirewall = require("./check-lab-firewall.cjs");
const workspace = resolve(__dirname, "..");
const { chromium } = require(require.resolve("playwright", { paths: [join(workspace, "desktop")] }));

const suite = process.argv[2] ?? "network";
if (!["network", "freshness", "permissions", "startup", "startup-control", "startup-touchpad", "multi-monitor", "multi-monitor-view"].includes(suite)) {
  throw Error("Choose network, freshness, permissions, startup, startup-control, startup-touchpad, multi-monitor, or multi-monitor-view.");
}
const touchpad = suite === "startup-touchpad";
const wideDesktop = suite === "startup-control";
const startup = suite === "startup" || wideDesktop || touchpad;
const fixtureWidth = wideDesktop ? 2560 : 1920;
const direct = suite !== "network" && !startup;
const monitors = suite === "multi-monitor" || suite === "multi-monitor-view";
const viewOnly = suite === "permissions" || suite === "multi-monitor-view";
const hostPort = Number(process.env.RILL_TEST_PORT ?? (viewOnly ? 35826 : direct ? 35823 : 35822));
if (!Number.isInteger(hostPort) || hostPort < 1024 || hostPort > 65535) throw Error("Invalid test port.");
const ports = { host: hostPort };
const webOrigin = process.env.RILL_TEST_WEB_ORIGIN ?? "http://127.0.0.1:5173";
const shape = { bps: 128_000, delay: 150, loss: 0.02, down: false, epoch: 0 };
if (startup) Object.assign(shape, { bps: 8_000_000, delay: 5, loss: 0 });
let seed = 43195;
const measurements = { received: 0, sent: 0, ignored: 0, lost: 0, queuedOut: 0, viewerBytes: 0 };

function lossRandom() {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return seed / 4294967296;
}

function labAddress() {
  const interfaces = Object.values(networkInterfaces()).flat()
    .filter(nic => nic?.family === "IPv4" && !nic.internal && !nic.address.startsWith("169.254."));
  const address = process.env.RILL_TEST_IP
    ?? interfaces.find(nic => /^(192\.168\.|10\.|172\.(1[6-9]|2\d|3[01])\.)/.test(nic.address))?.address
    ?? interfaces[0]?.address;
  if (!address) throw Error("Set RILL_TEST_IP to a local IPv4 address.");
  return address;
}

async function boundSocket(address) {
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

function startHost(exe, invite, extra = [], fixture) {
  const runs = monitors ? tmpdir() : join(workspace, ".rill-test");
  mkdirSync(runs, { recursive: true });
  const state = mkdtempSync(join(runs, "network-"));
  const env = { ...process.env };
  const topology = monitors ? join(state, "second-monitor") : undefined;
  if (topology) {
    delete env.RILL_SYNTHETIC_FRAME;
    env.RILL_SYNTHETIC_MONITORS = topology;
    writeFileSync(topology, "");
  }
  if (fixture) {
    env.RILL_SYNTHETIC_FRAME = join(state, "stripes.webp");
    writeFileSync(env.RILL_SYNTHETIC_FRAME, Buffer.from(fixture.split(",")[1], "base64"));
  }
  const host = spawn(exe, ["--synthetic", "--port", String(ports.host), "--state", state, invite, ...extra], {
    env, windowsHide: true, stdio: ["ignore", "pipe", "ignore"],
  });
  const code = new Promise((done, fail) => {
    const lines = createInterface({ input: host.stdout });
    lines.on("line", line => { if (line.startsWith("rill1.")) done(line); });
    host.once("error", fail);
    host.once("exit", code => fail(Error("Test host exited with code " + code)));
  });
  return { host, code, topology, fixturePath: fixture ? env.RILL_SYNTHETIC_FRAME : undefined };
}

function patchMode(page, limit = 30_000, maxRate) {
  return page.waitForFunction(maximum => {
    const canvas = document.getElementById("patch-canvas");
    const rate = Math.round(window.rillLabStatus?.bitrate / 1000);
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
  const slowedAt = performance.now();
  shape.bps = 32_000;
  await patchMode(page, 20_000, 55);
  const adaptTo32KbpsMs = Math.round(performance.now() - slowedAt);
  const at32KbpsMs = await clickMarker(page);
  console.log(JSON.stringify({ adaptTo32KbpsMs, at32KbpsMs, route: await page.locator("#route").textContent() }));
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

function stripeFixture({ width, inverted = false }) {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = width * 9 / 16;
  const context = canvas.getContext("2d");
  context.fillStyle = inverted ? "#ddd" : "#222";
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.fillStyle = inverted ? "#222" : "#ddd";
  for (let x = 0; x < canvas.width; x += 8) context.fillRect(x, 0, 4, canvas.height);
  return canvas.toDataURL("image/webp", 1);
}

function recordFirstPicture(sourceWidth) {
  const waiting = document.getElementById("waiting");
  const patches = document.getElementById("patch-canvas");
  const video = document.getElementById("remote-video");
  window.rillLabReadPicture = () => {
    if (!window.rillLabActivatedAt || !waiting.hidden || document.getElementById("surface").hidden) return;
    const isPatch = !patches.hidden;
    const source = isPatch ? patches : video;
    const width = isPatch ? patches.width : video.videoWidth;
    const height = isPatch ? patches.height : video.videoHeight;
    if (!width || !height) return;
    const canvas = document.createElement("canvas");
    canvas.width = sourceWidth;
    canvas.height = 1;
    const context = canvas.getContext("2d");
    context.drawImage(source, 0, Math.floor(height / 2), width, 1, 0, 0, sourceWidth, 1);
    const pixels = context.getImageData(0, 0, sourceWidth, 1).data;
    let contrast = 0;
    for (let x = 64; x < sourceWidth - 64; x += 8) contrast += pixels[(x + 1) * 4] - pixels[(x + 5) * 4];
    return { mode: isPatch ? "patches" : "video", width, height,
      contrast: Math.round(contrast / ((sourceWidth - 128) / 8)), ms: Math.round(performance.now() - window.rillLabActivatedAt) };
  };
  const observer = new MutationObserver(() => {
    const first = window.rillLabReadPicture();
    if (!first) return;
    window.rillLabFirstPicture = first;
    observer.disconnect();
  });
  observer.observe(waiting, { attributes: true, attributeFilter: ["hidden"] });
}

async function monitorPicture(page, id) {
  await page.waitForFunction(source => {
    const canvas = document.getElementById("patch-canvas");
    return window.rillLabStatus?.display === source
      && !canvas.hidden && !document.getElementById("surface").hidden
      && document.getElementById("waiting").hidden;
  }, id, { timeout: 12_000 });
  return page.evaluate(() => window.rillLabStatus);
}

async function monitorCases(page, topology) {
  const picker = page.locator("#viewer-display");
  const initial = await monitorPicture(page, "0");
  const catalog = await page.evaluate(() => window.rillLabDisplays);
  assert.equal(await picker.inputValue(), "0");
  assert.deepEqual(catalog.displays.map(({ id, left, top, width, height, primary }) =>
    [id, left, top, width, height, primary]), [
    ["0", 0, 0, 640, 360, true],
    ["1", -320, 70, 320, 290, false],
    ["all", -320, 0, 960, 360, false],
  ]);
  assert.equal(catalog.can_select, !viewOnly);
  assert.equal(await picker.isDisabled(), viewOnly);

  async function rawSelect(channel, id) {
    await page.evaluate(({ label, id }) => {
      window.rillLabChannels[label].send(JSON.stringify({ type: "select_display", id }));
    }, { label: channel, id });
    await pause(850);
    assert.equal((await monitorPicture(page, "0")).revision, initial.revision);
  }
  if (viewOnly) {
    await rawSelect("control", "all");
    console.log("View-only display selection denied by host");
    return;
  }

  await page.evaluate(() => {
    const fast = window.rillLabChannels.fast;
    const send = fast.send.bind(fast);
    const moves = [];
    window.rillLabMouseMoves = moves;
    fast.send = data => {
      const packet = JSON.parse(data);
      if (packet.type === "input" && packet.event === "move") moves.push(packet.x);
      send(data);
    };
    const surface = document.getElementById("surface");
    const rect = surface.getBoundingClientRect();
    for (const x of [.25, .5, .75]) {
      surface.dispatchEvent(new PointerEvent("pointermove", {
        pointerType: "mouse", button: -1,
        clientX: rect.left + rect.width * x, clientY: rect.top + rect.height / 2,
      }));
    }
  });
  await page.waitForFunction(() => window.rillLabMouseMoves.some(x => Math.abs(x - .75) < .01),
    undefined, { timeout: 2000 });
  const moves = await page.evaluate(() => window.rillLabMouseMoves);
  assert.equal(moves.length, 2, "a short burst of moves should send the first and last positions");
  await rawSelect("fast", "all");
  await rawSelect("control", "missing");

  await page.evaluate(() => { window.rillLabOldPatch = window.rillLabPatch; });
  await picker.selectOption("1");
  const second = await monitorPicture(page, "1");
  assert.notEqual(second.revision, initial.revision);
  assert.notEqual(second.generation, initial.generation);
  assert.equal(second.source_width, 320);
  assert.equal(second.source_height, 290);

  async function pixel(x, y) {
    return page.evaluate(([x, y]) => {
      const canvas = document.getElementById("patch-canvas");
      return Array.from(canvas.getContext("2d").getImageData(
        Math.floor(x * canvas.width), Math.floor(y * canvas.height), 1, 1).data);
    }, [x, y]);
  }

  const blue = await pixel(.2, .3);
  assert.ok(blue[2] > 170 && blue[0] < 80);
  await page.evaluate(() => window.rillLabChannels.pixels.dispatchEvent(
    new MessageEvent("message", { data: window.rillLabOldPatch })));
  await pause(200);
  assert.deepEqual(await pixel(.2, .3), blue, "a queued patch from the old source was painted");

  await picker.selectOption("all");
  const all = await monitorPicture(page, "all");
  assert.notEqual(all.revision, second.revision);
  assert.equal(all.source_width, 960);
  assert.equal(all.source_height, 360);
  assert.ok((await pixel(.15, .08)).slice(0, 3).every(channel => channel < 10), "composite hole is not black");
  assert.ok((await pixel(.15, .6))[2] > 170, "secondary monitor is absent from composite");

  const point = { x: (320 + 372) / 960, y: 52 / 360 };
  const before = await pixel(point.x, point.y);
  assert.ok(before[0] > before[1]);
  await page.evaluate(({ revision, point }) => {
    const send = (serial, down) => window.rillLabChannels.control.send(JSON.stringify({
      type: "input", revision, serial, event: "button", button: 0, down, ...point,
    }));
    send(90, true);
    send(91, false);
  }, { revision: second.revision, point });
  await pause(850);
  assert.deepEqual(await pixel(point.x, point.y), before, "the previous display revision accepted input");
  const box = await page.locator("#surface").boundingBox();
  await page.evaluate(() => {
    const { control } = window.rillLabChannels;
    window.rillLabDrag = [];
    const send = control.send.bind(control);
    control.send = data => {
      const packet = JSON.parse(data);
      if (packet.type === "input" && ["move", "button"].includes(packet.event)) window.rillLabDrag.push(packet);
      send(data);
    };
  });
  await page.mouse.move(box.x + box.width * point.x, box.y + box.height * point.y);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width + 2, box.y - 2);
  await page.waitForFunction(() => window.rillLabDrag.some(packet => packet.event === "move"));
  await page.mouse.up();
  const drag = await page.evaluate(() => window.rillLabDrag);
  assert.deepEqual(drag.map(packet => packet.event), ["button", "move", "button"]);
  assert.equal(drag[0].down, true);
  assert.equal(drag[2].down, false);
  assert.deepEqual(drag.slice(1).map(({ x, y }) => [x, y]), [[1, 0], [1, 0]]);
  await page.waitForFunction(({ x, y }) => {
    const canvas = document.getElementById("patch-canvas");
    const [red, green] = canvas.getContext("2d").getImageData(
      Math.floor(x * canvas.width), Math.floor(y * canvas.height), 1, 1).data;
    return green > red;
  }, point, { timeout: 8000 });

  async function confirmedClick(revision, serial) {
    return page.evaluate(({ revision, serial, point }) => new Promise((resolve, reject) => {
      const control = window.rillLabChannels.control;
      const timeout = setTimeout(() => { control.removeEventListener("message", observe); reject(Error("Click has no receipt")); }, 4000);
      function observe({ data }) {
        const packet = JSON.parse(data);
        if (packet.type !== "click_result" || packet.serial !== serial) return;
        clearTimeout(timeout);
        control.removeEventListener("message", observe);
        resolve({ applied: packet.applied, reason: packet.reason });
      }
      control.addEventListener("message", observe);
      control.send(JSON.stringify({ type: "input", event: "click", revision, serial, button: 0, ...point }));
    }), { revision, serial, point });
  }
  assert.deepEqual(await confirmedClick(second.revision, 92), { applied: false, reason: "display_changed" });
  assert.deepEqual(await confirmedClick(all.revision, 93), { applied: true, reason: null });
  await page.waitForFunction(({ x, y }) => {
    const canvas = document.getElementById("patch-canvas");
    const [red, green] = canvas.getContext("2d").getImageData(
      Math.floor(x * canvas.width), Math.floor(y * canvas.height), 1, 1).data;
    return red > green;
  }, point, { timeout: 8000 });

  await picker.selectOption("1");
  await monitorPicture(page, "1");
  unlinkSync(topology);
  const fallback = await monitorPicture(page, "0");
  assert.notEqual(fallback.revision, all.revision);
  assert.equal(await picker.inputValue(), "0");
  assert.equal(await picker.locator("option").count(), 1);
  writeFileSync(topology, "");
  await page.waitForFunction(() => document.getElementById("viewer-display").options.length === 3);
  assert.equal(await picker.inputValue(), "0");
  console.log("Monitor switching, composite gaps, revision fencing, and hotplug fallback passed");
}

async function main() {
  const build = process.env.CARGO_TARGET_DIR ?? join(workspace, "target");
  const exe = realpathSync(process.env.RILL_TEST_HOST_EXE ?? join(build, "release", "rill-host.exe"));
  checkLabFirewall(exe, direct ? undefined : realpathSync(process.execPath));
  let address, toHost, toViewer, hostTarget, viewerTarget;
  let local, browser;
  try {
    if (!direct) {
      address = labAddress();
      toHost = await boundSocket(address);
      toViewer = await boundSocket(address);
      forward(toHost, toViewer, () => hostTarget, () => viewerTarget);
      forward(toViewer, toHost, () => viewerTarget, () => hostTarget, true);
    }
    browser = await chromium.launch({
      channel: "msedge",
      headless: true,
      args: ["--disable-features=WebRtcHideLocalIpsWithMdns"],
    });
    const page = await browser.newPage(startup
      ? { viewport: wideDesktop ? { width: 3000, height: 1750 } : { width: 2048, height: 1220 } }
      : undefined);
    const requestFailures = [];
    page.on("console", message => {
      if (message.type() === "error") requestFailures.push(message.text().replace(/\/v1\/host\/[-_A-Za-z0-9]+/g, "/v1/host/<id>"));
    });
    page.on("requestfailed", request => requestFailures.push({
      method: request.method(), port: new URL(request.url()).port,
      reason: request.failure()?.errorText,
    }));
    page.on("response", response => {
      if (response.status() >= 400 && response.url().includes("/v1/host/")) {
        requestFailures.push({ method: response.request().method(), status: response.status() });
      }
    });
    const fixture = startup ? await page.evaluate(stripeFixture, { width: fixtureWidth }) : undefined;
    local = startHost(exe, viewOnly || suite === "startup" ? "--view-invite" : "--control-invite",
      direct ? ["--cap-kbps", "128"] : [], fixture);
    const invitation = await local.code;
    if (!direct) {
      await page.exposeFunction("rillLabEndpoint", (side, real) => {
        if (side === "host") hostTarget = real;
        if (side === "viewer") viewerTarget = real;
      });
    }
    const freshness = suite === "freshness";
    await page.addInitScript(({ ip, hostPort, viewerPort, direct, startup, monitors, freshness, touchpad }) => {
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
          this.addEventListener("datachannel", event => {
            const channel = event.channel;
            window.rillLabChannels[channel.label] = channel;
            if (channel.label === "control") {
              channel.addEventListener("message", ({ data }) => {
                const packet = JSON.parse(data);
                if (packet.type === "status") window.rillLabStatus = packet;
                if (packet.type === "displays") window.rillLabDisplays = packet;
              });
            }
            if (monitors && channel.label === "pixels") {
              channel.addEventListener("message", event => { window.rillLabPatch = event.data; });
            }
            if (freshness && channel.label === "fast") {
              channel.addEventListener("message", event => {
                if (window.rillLabPausePongs && typeof event.data === "string" && JSON.parse(event.data).type === "pong") {
                  event.stopImmediatePropagation();
                }
              });
            }
            if (startup && channel.label === "control") {
              const send = channel.send.bind(channel);
              channel.send = data => {
                const packet = JSON.parse(data);
                if (touchpad && (packet.type === "video_viewport" || packet.type === "focus")) return;
                if (packet.type === "activate") {
                  window.rillLabActivatedAt = performance.now();
                  if (touchpad) {
                    send(JSON.stringify({ ...packet, fit_handoff: true }));
                    send(JSON.stringify({ type: "focus", x: .5, y: .5, pinned: false, detail: {
                      id: 1, zoomed: false, retain: true, cache: true, pipeline: true, progressive: true,
                      render_size: [1280, 720], left: 0, top: 0, right: 1, bottom: 1,
                    } }));
                    return;
                  }
                }
                send(data);
              };
            }
          });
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
    }, { ip: address, hostPort: toHost?.address().port, viewerPort: toViewer?.address().port, direct, startup, monitors, freshness, touchpad });
    await page.goto(webOrigin);
    if (startup) await page.evaluate(recordFirstPicture, fixtureWidth);
    if (freshness) {
      await page.evaluate(() => {
        const status = document.getElementById("remote-status");
        window.rillLabStatusLabels = [];
        new MutationObserver(() => window.rillLabStatusLabels.push(status.textContent)).observe(status, { childList: true });
      });
      await page.locator("#empty-pair").press("Enter");
      assert.equal(await page.locator("#pair-code").evaluate(field => field === document.activeElement), true);
    } else {
      await page.locator("#empty-pair").click();
    }
    await page.locator("#pair-code").fill(invitation);
    if (freshness) await page.locator("#confirm-pair").press("Enter");
    else await page.locator("#confirm-pair").click();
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
        status: document.getElementById("remote-status").textContent,
        pairError: document.getElementById("pair-error").textContent || undefined };
    });
    const throughShim = Boolean(toHost && observed.pairs.some(pair => pair.port === toHost.address().port));
    console.log(JSON.stringify({ attached: !!attached, throughShim, ...observed, datagrams: measurements,
      hostPort: hostTarget?.port, viewerPort: viewerTarget?.port }));
    if (!attached || (!direct && !throughShim)) {
      console.error(JSON.stringify({ requestFailures }));
      throw Error("The viewer did not establish the requested media path");
    }
    if (startup) {
      await page.waitForFunction(() => window.rillLabFirstPicture, undefined, { timeout: 5000 });
      const first = await page.evaluate(() => window.rillLabFirstPicture);
      console.log(JSON.stringify({ first, role: suite === "startup" ? "view" : "control" }));
      const minimum = wideDesktop ? 2500 : touchpad ? 1280 : 1500;
      if (first.mode !== "video" || first.width < minimum || first.contrast < 30 || first.ms > 1500) {
        throw Error("The first visible frame missed the fast-link quality target");
      }
      if (touchpad) {
        assert.equal(first.width, 1280, "touchpad video must use the requested render size");
        const inverted = await page.evaluate(stripeFixture, { width: fixtureWidth, inverted: true });
        await page.evaluate(() => {
          const { control, pixels } = window.rillLabChannels;
          window.rillLabFastStatuses = [window.rillLabStatus].filter(Boolean);
          window.rillLabPatchGenerations = new Set();
          control.addEventListener("message", ({ data }) => {
            const packet = JSON.parse(data);
            if (packet.type === "status") window.rillLabFastStatuses.push(packet);
          });
          pixels.addEventListener("message", ({ data }) => {
            if (data.byteLength >= 4) window.rillLabPatchGenerations.add(new DataView(data).getUint32(0, true));
          });
        });
        // Leave Fit idle past the previous video-to-patch handoff window.
        await pause(2800);
        const fit = await page.evaluate(() => window.rillLabReadPicture());
        assert.equal(fit?.mode, "video", "a quiet fast link must stay in video");
        assert.equal(fit?.width, 1280, "the quiet fit picture must retain its render size");
        await page.evaluate(() => {
          const focus = new DataView(new ArrayBuffer(31));
          focus.setUint8(0, 82);
          focus.setUint8(1, 86);
          focus.setUint32(2, 2, true);
          focus.setUint8(6, 1);
          focus.setUint32(7, 1920, true);
          focus.setUint32(11, 1080, true);
          [.25, 0, .75, 1].forEach((value, index) => focus.setFloat32(15 + index * 4, value, true));
          window.rillLabChannels.fast.send(focus.buffer);
        });
        await page.waitForFunction(() => {
          const picture = window.rillLabReadPicture();
          return picture?.mode === "video" && picture.width === 1920 && picture.contrast > 100;
        }, undefined, { timeout: 7000 });
        for (let frame = 0; frame < 4; frame++) {
          const source = frame % 2 === 0 ? inverted : fixture;
          const pending = local.fixturePath + ".next";
          writeFileSync(pending, Buffer.from(source.split(",")[1], "base64"));
          renameSync(pending, local.fixturePath);
          await page.waitForFunction(inverted => {
            const picture = window.rillLabReadPicture();
            return picture?.mode === "video" && picture.width === 1920 &&
              (inverted ? -picture.contrast : picture.contrast) > 100;
          }, frame % 2 === 0, { timeout: 4000 });
          await pause(350);
        }
        await pause(1400);
        const observed = await page.evaluate(() => ({
          modes: window.rillLabFastStatuses.map(({ mode }) => mode),
          generations: [...new Set(window.rillLabFastStatuses.map(({ generation }) => generation))],
          settled: window.rillLabReadPicture(),
        }));
        assert.ok(observed.modes.length >= 3 && observed.modes.every(mode => mode === "video"), JSON.stringify(observed));
        assert.equal(observed.generations.length, 1, "motion and zoom must preserve the video generation");
        assert.ok(observed.settled?.width === 1920 && observed.settled.contrast > 100, JSON.stringify(observed));
        console.log(JSON.stringify({ steadyFastVideo: observed }));
      }
      if (wideDesktop) {
        await pause(2200);
        const settled = await page.evaluate(() => window.rillLabReadPicture());
        assert.ok(settled?.width >= minimum && settled.contrast > 100, "the settled 1440p image lost sharpness");
        console.log(JSON.stringify({ settled }));
      }
      const changedAt = performance.now();
      Object.assign(shape, { bps: 128_000, delay: 150, loss: 0.02 });
      if (touchpad) {
        // This browser advertises Android's capabilities to exercise host policy. Check the
        // wire fallback because the desktop canvas does not assemble Android detail packets.
        await page.waitForFunction(() => {
          const status = window.rillLabStatus;
          return status?.mode === "patches" && status.bitrate <= 175_000 &&
            window.rillLabPatchGenerations.has(status.generation);
        }, undefined, { timeout: 15_000 }).catch(async error => {
          console.error(await page.evaluate(() => window.rillLabFastStatuses.slice(-10)
            .map(({ mode, generation, bitrate, rtt }) => ({ mode, generation, bitrate, rtt }))));
          throw error;
        });
      } else await patchMode(page, 12_000, 175);
      console.log(JSON.stringify({ downshiftToPatchesMs: Math.round(performance.now() - changedAt) }));
      return;
    }
    if (monitors) {
      await monitorCases(page, local.topology);
      return;
    }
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
      await another.goto(webOrigin);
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
    const labels = await page.evaluate(() => window.rillLabStatusLabels);
    assert.ok(labels.includes("Connecting…"));
    assert.ok(labels.includes("Waiting for the first image…"));
    assert.equal(await page.locator("#disconnect").evaluate(button => button === document.activeElement), true);

    const screen = page.locator("#surface");
    await screen.focus();
    await page.keyboard.press("Control+Alt+Escape");
    assert.equal(await page.locator("#remote-keyboard").evaluate(button => button === document.activeElement), true);

    await page.evaluate(() => { window.rillLabPausePongs = true; });
    await page.waitForFunction(() => document.getElementById("remote-status").textContent === "Reconnecting…");
    assert.equal(await page.locator("#waiting").textContent(), "Showing the last image.");
    assert.equal(await page.locator("#waiting").getAttribute("aria-hidden"), "true");
    assert.equal((await page.locator("#remote-status").locator("..").textContent()).trim(), "Reconnecting… Showing the last image.");
    await screen.press("Tab");
    assert.equal(await screen.evaluate(element => document.activeElement === element), false);
    await page.evaluate(() => { window.rillLabPausePongs = false; });
    await page.locator("#waiting").waitFor({ state: "hidden", timeout: 8000 });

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
    const device = page.locator(".device-main");
    await page.locator("#disconnect").press("Enter");
    assert.equal(await device.evaluate(button => button === document.activeElement), true);
    await page.route("**/v1/host/**", route => route.abort());
    await device.press("Enter");
    await page.waitForFunction(() => document.getElementById("waiting").textContent.includes("both devices are online"));
    assert.ok(!(await page.locator("#waiting").textContent()).includes("Showing the last image"));
    assert.equal(await page.locator("#surface").isHidden(), true);
    console.log("Keyboard pairing and focus, first image, stale reconnect, and host-unavailable guidance passed");
  } finally {
    shape.down = true;
    shape.epoch++;
    await browser?.close();
    local?.host.kill();
    toHost?.close();
    toViewer?.close();
  }
}

main().catch(error => {
  console.error(error.message.replace(/rill1\.[A-Za-z0-9_-]+/g, "<test invitation>"));
  process.exitCode = 1;
});
