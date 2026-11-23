import { invoke, isTauri } from "@tauri-apps/api/core";
import QRCode from "qrcode";
import "@fontsource/inter/400.css";
import "@fontsource/inter/500.css";
import "@fontsource/inter/600.css";
import "@fontsource/inter/700.css";
import "./style.css";
import { forgetIdentity, pair, readInvite, type Remote, type Role, type Route } from "./protocol";
import { RemoteSession, type DisplayCatalog, type DisplayChoice, type Status } from "./session";

type HostStatus = {
  name: string; endpoints: Route[]; viewers: number; relay_online: boolean; direct_online: boolean; starts_at_boot: boolean;
  displays: DisplayChoice[];
  selected_display?: string | null;
  devices: { id: string; label: string; role: Role }[];
};
type HostConfig = { label: string; tailnet: string | null; port: number; relay: { base: string; token: string } | null };

function byId<T extends HTMLElement = HTMLElement>(id: string): T {
  return document.getElementById(id) as T;
}
function text(id: string, value: string): void { byId(id).textContent = value; }
function show(id: string, visible: boolean): void { byId(id).hidden = !visible; }
function input(id: string): HTMLInputElement { return byId<HTMLInputElement>(id); }
function button(id: string): HTMLButtonElement { return byId<HTMLButtonElement>(id); }
function asError(error: unknown): string { return error instanceof Error ? error.message : String(error); }

const peers: Remote[] = JSON.parse(localStorage.getItem("rill-devices") ?? "[]");
const save = () => localStorage.setItem("rill-devices", JSON.stringify(peers));
const pairDialog = byId<HTMLDialogElement>("pair-dialog");
const display = byId<HTMLSelectElement>("display");
const viewerDisplay = byId<HTMLSelectElement>("viewer-display");
const surface = byId("surface");
const waiting = byId("waiting");
const video = byId<HTMLVideoElement>("remote-video");
const canvas = byId<HTMLCanvasElement>("patch-canvas");
const context = canvas.getContext("2d")!;
let activeHost: HostStatus | null = null;
let activeRemote: Remote | null = null;
let inviteCode = "";
let session: RemoteSession | null = null;
let status: Status | null = null;
let displayedSource: string | undefined;
let displayedRevision: number | undefined;
let displayCatalog: DisplayCatalog | null = null;
let route: Route | null = null;
let currentPicture = 0;
let overviewId = 0;
const patchIds = new Map<number, number>();
let paintingRevision = 0;
let zoom = 1;
let focus = { x: 0.5, y: 0.5 };
let pinRequested = false;
let pinEnabled = false;
let lastDiagnostics = "";

function updateDeviceList(): void {
  show("devices-empty", peers.length === 0);
  byId("devices").replaceChildren(...peers.map(peer => {
    const row = document.createElement("div");
    row.className = "device" + (activeRemote?.host === peer.host ? " selected" : "");
    const connect = document.createElement("button");
    connect.className = "device-main";
    const glyph = document.createElement("span");
    glyph.className = "device-icon";
    glyph.setAttribute("aria-hidden", "true");
    const labels = document.createElement("span");
    const title = document.createElement("strong");
    title.textContent = peer.label;
    const permission = document.createElement("span");
    permission.className = "muted small";
    permission.textContent = peer.role === "control" ? "Full control" : "View only";
    labels.append(title, permission);
    connect.append(glyph, labels);
    connect.onclick = () => connectTo(peer);
    const forget = document.createElement("button");
    forget.className = "device-remove";
    forget.textContent = "×";
    forget.setAttribute("aria-label", "Remove " + peer.label);
    forget.onclick = async () => {
      if (activeRemote?.host === peer.host) disconnect();
      peers.splice(peers.indexOf(peer), 1);
      await forgetIdentity(peer.host);
      save();
      updateDeviceList();
    };
    row.append(connect, forget);
    return row;
  }));
}

function changeTab(hostTab: boolean): void {
  show("host-panel", hostTab);
  show("connect-panel", !hostTab);
  for (const [id, active] of [["connect-tab", !hostTab], ["host-tab", hostTab]] as const) {
    button(id).classList.toggle("active", active);
    if (active) button(id).setAttribute("aria-current", "page");
    else button(id).removeAttribute("aria-current");
  }
  if (hostTab) session?.input({ event: "release" });
}
button("connect-tab").onclick = () => changeTab(false);
button("host-tab").onclick = () => changeTab(true);

function showPair(): void {
  text("pair-error", "");
  pairDialog.showModal();
  byId("pair-code").focus();
}
button("open-pair").onclick = showPair;
button("empty-pair").onclick = showPair;
button("cancel-pair").onclick = () => pairDialog.close();
byId<HTMLFormElement>("pair-form").onsubmit = async event => {
  event.preventDefault();
  const submit = button("confirm-pair");
  submit.disabled = true;
  submit.textContent = "Pairing…";
  text("pair-error", "");
  try {
    const field = byId<HTMLTextAreaElement>("pair-code");
    const invite = await readInvite(field.value);
    const existing = peers.find(peer => peer.host === invite.host);
    if (existing) {
      // A locally forgotten or revoked device needs a fresh key for a new grant.
      await forgetIdentity(existing.host);
      peers.splice(peers.indexOf(existing), 1);
      save();
    }
    const peer = await pair(invite, input("pair-name").value);
    peers.unshift(peer);
    save();
    field.value = "";
    pairDialog.close();
    connectTo(peer);
  } catch (error) {
    text("pair-error", asError(error));
    updateDeviceList();
  } finally {
    submit.disabled = false;
    submit.textContent = "Pair device";
  }
};

function showWarning(message: string): void {
  if (waiting.hidden) session?.input({ event: "release" });
  text("waiting", message);
  text("remote-status", message);
  show("waiting", true);
}

function freshPicture(): void {
  currentPicture = performance.now();
  session?.pictureDisplayed();
  show("waiting", false);
  show("surface", true);
  const permission = activeRemote?.role === "control" ? "Full control" : "View only";
  const mode = status?.mode === "patches" ? "Low bandwidth" : "Live";
  const label = mode + " · " + permission;
  if (byId("remote-status").textContent !== label) text("remote-status", label);
}

function resetPicture(): void {
  currentPicture = overviewId = 0;
  patchIds.clear();
  paintingRevision++;
}

function drawCursor(position: Status["cursor"]): void {
  const pointer = byId("cursor");
  pointer.hidden = !position;
  if (position) {
    pointer.style.left = (position[0] * 100) + "%";
    pointer.style.top = (position[1] * 100) + "%";
  }
}

function displayOptions(select: HTMLSelectElement, choices: DisplayChoice[], selected: string | null): void {
  const options = choices.map(item => new Option(item.primary ? item.label + " (primary)" : item.label, item.id));
  if (choices.length && !choices.some(item => item.id === selected)) {
    const pending = new Option("Waiting for display", "");
    pending.disabled = true;
    options.unshift(pending);
  }
  const unchanged = select.options.length === options.length && options.every((option, index) =>
    option.value === select.options[index].value && option.text === select.options[index].text);
  if (!unchanged) select.replaceChildren(...options);
  select.value = selected ?? "";
}

function renderViewerDisplays(catalog: DisplayCatalog | null): void {
  displayCatalog = catalog;
  const choices = catalog?.displays ?? [];
  show("viewer-display-field", choices.length > 0);
  viewerDisplay.disabled = !catalog?.can_select || activeRemote?.role !== "control" || choices.length <= 1;
  displayOptions(viewerDisplay, choices, catalog?.selected ?? null);
}

viewerDisplay.onchange = () => {
  const requested = viewerDisplay.value;
  if (requested !== displayCatalog?.selected) session?.selectDisplay(requested);
  viewerDisplay.value = displayCatalog?.selected ?? "";
};

function connectTo(peer: Remote): void {
  disconnect();
  changeTab(false);
  activeRemote = peer;
  show("empty-view", false);
  show("session-bar", true);
  show("session-tools", true);
  text("remote-name", peer.label);
  showWarning("Connecting…");
  session = new RemoteSession(peer, {
    route: next => {
      route = next;
      status = null;
      displayedRevision = undefined;
      resetPicture();
      lastDiagnostics = "";
      text("route", next ? routeName(next) : "");
      showWarning(next ? "Waiting for a fresh image…" : "Reconnecting · showing the last image");
    },
    track: stream => {
      video.srcObject = stream;
      void video.play().catch(() => {});
    },
    displays: renderViewerDisplays,
    status: next => {
      if (displayedSource && next.display) {
        if (displayedSource !== next.display) {
          fit();
          show("surface", false);
        } else if (displayedRevision !== undefined && displayedRevision !== next.revision) {
          session?.setFocus(focus.x, focus.y, pinEnabled || zoom > 1);
          show("surface", false);
        }
      }
      displayedSource = next.display;
      displayedRevision = next.revision;
      if (next.generation !== status?.generation || next.mode !== status?.mode) {
        resetPicture();
        if (waiting.hidden) showWarning("Waiting for a fresh image…");
      }
      status = next;
      if (next.mode === "video") video.hidden = false;
      aspect();
      drawCursor(next.cursor);
    },
    cursor: (generation, position) => {
      if (status?.generation === generation) drawCursor(position);
    },
    patch: (data, ack) => void paint(data, ack),
    warning: message => {
      status = null;
      resetPicture();
      showWarning(message);
    },
    diagnostic: (rtt, loss) => {
      const rate = status?.bitrate;
      const parts = [route && routeName(route), rtt > 0 && Math.round(rtt) + " ms",
        rate && Math.round(rate / 1000) + " kbps", loss >= 3 && Math.round(loss) + "% loss"];
      const diagnostics = parts.filter(Boolean).join(" · ");
      if (lastDiagnostics !== diagnostics) {
        text("route", diagnostics);
        lastDiagnostics = diagnostics;
      }
    },
    age: () => status?.mode === "video" && currentPicture ? Math.round(performance.now() - currentPicture) : 0,
    videoViewport: () => {
      const { width, height } = (surface.hidden ? viewport : surface).getBoundingClientRect();
      const physical = [Math.round(width * devicePixelRatio), Math.round(height * devicePixelRatio)] as [number, number];
      return physical[0] > 0 && physical[1] > 0 ? physical : null;
    },
  });
  updateDeviceList();
}

function routeName(peer: Route): string {
  if (peer.kind === "kamatera") return "Kamatera";
  return new URL(peer.base).hostname === "127.0.0.1" ? "Local" : "Tailscale";
}

function disconnect(): void {
  session?.close();
  session = null;
  activeRemote = null;
  status = null;
  displayedSource = undefined;
  displayedRevision = undefined;
  renderViewerDisplays(null);
  route = null;
  video.srcObject = null;
  video.hidden = false;
  canvas.hidden = true;
  context.clearRect(0, 0, canvas.width, canvas.height);
  resetPicture();
  fit();
  show("surface", false);
  show("waiting", false);
  show("session-bar", false);
  show("session-tools", false);
  show("empty-view", true);
  updateDeviceList();
}
button("disconnect").onclick = disconnect;

function onVideo(): void {
  if (session && status?.mode === "video") {
    video.hidden = false;
    canvas.hidden = true;
    freshPicture();
  }
  video.requestVideoFrameCallback(onVideo);
}
video.requestVideoFrameCallback(onVideo);

async function paint(buffer: ArrayBuffer, ack: (id: number) => void): Promise<void> {
  if (!status || status.mode !== "patches" || buffer.byteLength <= 28) return;
  const header = new DataView(buffer, 0, 28);
  const [generation, id, x, y, width, height, overview] =
    Array.from({ length: 7 }, (_, index) => header.getUint32(index * 4, true));
  if (generation !== status.generation || !width || !height || x + width > status.width || y + height > status.height) return;
  const tile = y * status.width + x;
  const isCurrent = () => id > overviewId && (overview || (overviewId && id > (patchIds.get(tile) ?? 0)));
  if (!isCurrent()) return;
  const expected = paintingRevision;
  try {
    const image = await createImageBitmap(new Blob([buffer.slice(28)], { type: "image/webp" }));
    try {
      if (paintingRevision !== expected || !status || !isCurrent()) return;
      if (overview) {
        canvas.width = status.width;
        canvas.height = status.height;
        overviewId = id;
        patchIds.clear();
      } else {
        patchIds.set(tile, id);
      }
      context.drawImage(image, x, y, width, height);
      video.hidden = true;
      canvas.hidden = false;
      freshPicture();
      ack(id);
    } finally { image.close(); }
  } catch { /* A new independent patch will arrive if decoding failed. */ }
}

const viewport = byId("viewport");
function aspect(): void {
  if (!status) return;
  const ratio = status.width / status.height;
  surface.style.width = Math.min(viewport.clientWidth, viewport.clientHeight * ratio) + "px";
  surface.style.aspectRatio = status.width + " / " + status.height;
}
new ResizeObserver(aspect).observe(viewport);

function renderZoom(): void {
  surface.style.transformOrigin = (focus.x * 100) + "% " + (focus.y * 100) + "%";
  surface.style.transform = "scale(" + zoom + ")";
  button("zoom-out").disabled = zoom <= 1;
  button("zoom-in").disabled = zoom >= 4;
}

function fit(): void {
  zoom = 1;
  focus = { x: 0.5, y: 0.5 };
  pinRequested = pinEnabled = false;
  surface.classList.remove("pick");
  button("pin").setAttribute("aria-pressed", "false");
  button("pin").textContent = "Pin area";
  session?.setFocus(0.5, 0.5, false);
  renderZoom();
}
button("zoom-fit").onclick = fit;
button("zoom-in").onclick = () => {
  zoom = Math.min(4, zoom * 1.25);
  renderZoom();
  session?.setFocus(focus.x, focus.y, zoom > 1);
};
button("zoom-out").onclick = () => {
  zoom = Math.max(1, zoom / 1.25);
  renderZoom();
  session?.setFocus(focus.x, focus.y, pinEnabled || zoom > 1);
};
button("pin").onclick = () => {
  if (pinEnabled || pinRequested) {
    pinRequested = pinEnabled = false;
    surface.classList.remove("pick");
    button("pin").textContent = "Pin area";
    button("pin").setAttribute("aria-pressed", "false");
    session?.setFocus(focus.x, focus.y, zoom > 1);
  } else {
    pinRequested = true;
    surface.classList.add("pick");
    button("pin").textContent = "Click an area";
    surface.focus();
  }
};
function point(event: MouseEvent) {
  const rect = surface.getBoundingClientRect();
  return {
    x: Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width)),
    y: Math.max(0, Math.min(1, (event.clientY - rect.top) / rect.height)),
  };
}
let lastMove = 0;
surface.onpointermove = event => {
  if (pinRequested || !waiting.hidden || performance.now() - lastMove < 40) return;
  lastMove = performance.now();
  session?.input({ event: "move", ...point(event) }, true);
};
surface.onpointerdown = event => {
  event.preventDefault();
  surface.focus();
  if (pinRequested) {
    focus = point(event);
    pinRequested = false;
    pinEnabled = true;
    surface.classList.remove("pick");
    button("pin").textContent = "Unpin";
    button("pin").setAttribute("aria-pressed", "true");
    session?.setFocus(focus.x, focus.y, true);
    renderZoom();
    return;
  }
  if (!waiting.hidden) return;
  surface.setPointerCapture(event.pointerId);
  session?.input({ event: "button", ...point(event), button: event.button, down: true });
};
surface.onpointerup = event => {
  if (waiting.hidden) session?.input({ event: "button", ...point(event), button: event.button, down: false });
};
surface.onpointercancel = () => session?.input({ event: "release" });
surface.oncontextmenu = event => event.preventDefault();
surface.addEventListener("wheel", event => {
  event.preventDefault();
  if (event.ctrlKey) {
    focus = point(event);
    button(event.deltaY < 0 ? "zoom-in" : "zoom-out").click();
  } else if (waiting.hidden) session?.input({ event: "scroll", ...point(event), dy: event.deltaY < 0 ? 120 : -120 });
}, { passive: false });

const keys: Record<string, number> = {
  Backspace: 8, Tab: 9, Enter: 13, NumpadEnter: 13, Escape: 27, Space: 32,
  PageUp: 33, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40,
  Insert: 45, Delete: 46, MetaLeft: 91, MetaRight: 92,
  ShiftLeft: 160, ShiftRight: 161, ControlLeft: 162, ControlRight: 163, AltLeft: 164, AltRight: 165,
  Semicolon: 186, Equal: 187, Comma: 188, Minus: 189, Period: 190, Slash: 191,
  Backquote: 192, BracketLeft: 219, Backslash: 220, BracketRight: 221, Quote: 222, CapsLock: 20,
};
function keyboard(event: KeyboardEvent): void {
  if (activeRemote?.role !== "control") return;
  if (event.code === "Escape" && event.ctrlKey && event.altKey) {
    surface.blur();
    event.preventDefault();
    return;
  }
  const code = event.code;
  const key = keys[code] ?? (/^(?:Key[A-Z]|Digit[0-9])$/.test(code) ? code.at(-1)!.charCodeAt(0)
    : /^F(?:[1-9]|1[0-2])$/.test(code) ? 111 + Number(code.slice(1)) : 0);
  if (!key) return;
  event.preventDefault();
  if (!waiting.hidden) return;
  session?.input({ event: "key", key, down: event.type === "keydown" });
}
surface.onkeydown = keyboard;
surface.onkeyup = keyboard;
surface.onblur = () => session?.input({ event: "release" });
window.addEventListener("blur", () => session?.input({ event: "release" }));
window.addEventListener("beforeunload", () => session?.close());

async function refreshHost(): Promise<void> {
  if (!isTauri()) return;
  const previous = activeHost;
  activeHost = await invoke<HostStatus | null>("host_status");
  if (JSON.stringify(previous) === JSON.stringify(activeHost)) return;
  const running = !!activeHost;
  button("host-toggle").textContent = running ? "Stop sharing" : "Start sharing";
  byId("host-indicator").classList.toggle("on", running);
  const indicator = byId("host-indicator");
  indicator.lastChild!.textContent = running ? "Sharing on" : "Sharing off";
  for (const id of ["host-label", "ip", "relay-url", "relay-token"]) input(id).disabled = running;
  for (const id of ["invite-windows", "invite-android"]) button(id).disabled = !running;
  if (!running) {
    inviteCode = "";
    show("invitation", false);
  }
  const choices = activeHost?.displays ?? [];
  const previousValue = choices.some(item => item.id === display.value) ? display.value : choices[0]?.id;
  const selected = activeHost?.selected_display === undefined ? previousValue : activeHost.selected_display;
  displayOptions(display, choices, selected ?? null);
  display.disabled = !running || choices.length === 0;
  const endpoints = activeHost?.endpoints ?? [];
  const channels: string[] = endpoints.map(item => item.kind === "kamatera"
    ? (activeHost?.relay_online ? "Kamatera ready" : "Kamatera connecting")
    : (new URL(item.base).hostname === "127.0.0.1" ? "Local only" : activeHost?.direct_online ? "Tailscale ready" : "Tailscale waiting"));
  if (activeHost?.starts_at_boot) channels.push("Starts at boot");
  text("listeners", channels.join(" · "));
  const paired = byId("paired");
  paired.replaceChildren();
  for (const peer of activeHost?.devices ?? []) {
    const line = document.createElement("div");
    line.className = "paired-row";
    const label = document.createElement("span");
    label.textContent = peer.label + " · " + (peer.role === "control" ? "Controller" : "Viewer");
    const revoke = document.createElement("button");
    revoke.className = "button compact";
    revoke.textContent = "Revoke";
    revoke.onclick = async () => {
      try { await invoke("revoke_device", { id: peer.id }); await refreshHost(); }
      catch (error) { text("host-error", asError(error)); }
    };
    line.append(label, revoke);
    paired.append(line);
  }
  if (!paired.childElementCount) paired.textContent = "No devices paired.";
}

button("host-toggle").onclick = async () => {
  const control = button("host-toggle");
  control.disabled = true;
  text("host-error", "");
  try {
    if (!isTauri()) throw new Error("Open the Windows app to share this PC.");
    if (activeHost) await invoke("stop_host");
    else {
      const relay = input("relay-url").value.trim();
      const config: HostConfig = {
        label: input("host-label").value.trim(), tailnet: input("ip").value.trim() || null,
        port: 47850, relay: relay ? { base: relay, token: input("relay-token").value } : null,
      };
      await invoke("start_host", { config });
    }
    await refreshHost();
  } catch (error) { text("host-error", asError(error)); }
  finally { control.disabled = false; }
};
display.onchange = async () => {
  text("host-error", "");
  try { await invoke("select_display", { id: display.value }); }
  catch (error) {
    display.value = activeHost?.selected_display ?? "";
    text("host-error", asError(error));
  }
  try { await refreshHost(); }
  catch (error) { text("host-error", asError(error)); }
};

async function createInvite(role: Role): Promise<void> {
  text("host-error", "");
  try {
    inviteCode = await invoke<string>("invite_device", { role });
    const qr = byId<HTMLCanvasElement>("invite-qr");
    qr.hidden = false;
    await QRCode.toCanvas(qr, inviteCode, { width: 208, margin: 3, errorCorrectionLevel: "M" });
    text("copy-status", role === "view" ? "Scan in Rill for Android or paste the code." : "Paste the code into Rill on your other PC.");
    show("invitation", true);
  } catch (error) { text("host-error", asError(error)); }
}
button("invite-windows").onclick = () => void createInvite("control");
button("invite-android").onclick = () => void createInvite("view");
button("copy-invite").onclick = async () => {
  if (inviteCode) {
    try { await navigator.clipboard.writeText(inviteCode); text("copy-status", "Pairing code copied."); }
    catch (error) { text("copy-status", asError(error)); }
  }
};

updateDeviceList();
fit();
if (isTauri()) {
  invoke<HostConfig>("default_config").then(config => {
    input("host-label").value = config.label;
    input("ip").value = config.tailnet ?? "";
  }).catch(error => text("host-error", asError(error)));
}
window.setInterval(() => {
  void refreshHost().catch(() => {});
  if (status?.mode === "video" && waiting.hidden && currentPicture && performance.now() - currentPicture > 3200) {
    showWarning("Waiting for a fresh image…");
  }
}, 1000);
