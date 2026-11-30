import { invoke, isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import QRCode from "qrcode";
import "@fontsource/inter/400.css";
import "@fontsource/inter/500.css";
import "@fontsource/inter/600.css";
import "@fontsource/inter/700.css";
import "./style.css";
import { loadDevices } from "./device-store";
import { forgetIdentity, pair, readInvite, type Remote, type Role, type Route } from "./protocol";
import { RemoteSession, type DisplayCatalog, type DisplayChoice, type Status } from "./session";
import { bindRemotePointerPreference } from "./viewer-preferences";
import { statsRows, type NerdStats } from "./nerd-stats";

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

const deviceStore = loadDevices();
const { peers, save } = deviceStore;
const pairDialog = byId<HTMLDialogElement>("pair-dialog");
const display = byId<HTMLSelectElement>("display");
const viewerDisplay = byId<HTMLSelectElement>("viewer-display");
const viewer = byId("viewer");
const statsToggle = button("nerd-stats-toggle");
const statsPanel = byId("nerd-stats");
const statsValues = byId("nerd-stats-values");
const surface = byId("surface");
const waiting = byId("waiting");
const remoteStatus = byId("remote-status");
const remoteGuidance = byId("remote-guidance");
const keyboardDialog = byId<HTMLDialogElement>("keyboard-dialog");
const focusRemote = button("focus-remote");
const nativeWindow = isTauri() ? getCurrentWindow() : null;
const video = byId<HTMLVideoElement>("remote-video");
const canvas = byId<HTMLCanvasElement>("patch-canvas");
const context = canvas.getContext("2d")!;
let activeHost: HostStatus | null = null;
let activeRemote: Remote | null = null;
const invitationLifetime = 5 * 60_000;
let invitation = { code: "", expires: 0, expiresWall: 0, request: 0, pending: false, trigger: null as HTMLButtonElement | null };
let sharingAction: "start" | "stop" | null = null;
let session: RemoteSession | null = null;
let status: Status | null = null;
let displayedSource: string | undefined;
let displayedRevision: number | undefined;
let displayCatalog: DisplayCatalog | null = null;
let currentPicture = 0;
let overviewId = 0;
const patchIds = new Map<number, number>();
let paintingRevision = 0;
let zoom = 1;
let focus = { x: 0.5, y: 0.5 };
let pinRequested = false;
let pinEnabled = false;
let nativeFullscreen = false;
let fullscreenChanging = false;

function isSessionFullscreen(): boolean {
  return nativeFullscreen || document.fullscreenElement === viewer;
}

function renderFullscreen(): void {
  const active = isSessionFullscreen();
  viewer.classList.toggle("session-fullscreen", active);
  text("fullscreen", active ? "Exit full screen" : "Full screen");
}

async function setSessionFullscreen(enabled: boolean): Promise<void> {
  if (fullscreenChanging || enabled === isSessionFullscreen()) return;
  const remote = activeRemote;
  fullscreenChanging = true;
  text("fullscreen-error", "");
  try {
    if (nativeWindow) {
      await nativeWindow.setFullscreen(enabled);
      nativeFullscreen = enabled;
    } else if (enabled) {
      await viewer.requestFullscreen();
    } else {
      await document.exitFullscreen();
    }
  } catch {
    text("fullscreen-error", enabled ? "Couldn’t enter full screen." : "Couldn’t exit full screen.");
  } finally {
    fullscreenChanging = false;
    renderFullscreen();
    // The session can end while the browser or native window is still entering full screen.
    if (enabled && activeRemote !== remote) void setSessionFullscreen(false);
  }
}

document.addEventListener("fullscreenchange", renderFullscreen);
button("fullscreen").disabled = !nativeWindow && !document.fullscreenEnabled;
button("fullscreen").onclick = () => void setSessionFullscreen(!isSessionFullscreen());
button("remote-keyboard").onclick = () => keyboardDialog.showModal();
focusRemote.onclick = () => {
  keyboardDialog.close();
  surface.focus();
};

bindRemotePointerPreference(input("show-remote-pointer"), surface);

if (nativeWindow) {
  const dialog = byId<HTMLDialogElement>("updates-dialog");
  const token = input("updates-token");
  const apply = button("apply-update");
  const close = button("close-updates");
  let version: string | null = null;
  function resetUpdate(): void {
    version = null;
    text("updates-status", "");
    apply.textContent = "Check for updates";
  }
  show("open-updates", true);
  button("open-updates").onclick = () => dialog.showModal();
  close.onclick = () => dialog.close();
  dialog.oncancel = event => {
    if (close.disabled) event.preventDefault();
  };
  dialog.onclose = () => { token.value = ""; resetUpdate(); };
  token.oninput = resetUpdate;
  byId<HTMLFormElement>("updates-form").onsubmit = async event => {
    event.preventDefault();
    const candidate = version;
    apply.disabled = close.disabled = token.disabled = true;
    try {
      if (candidate) {
        if (activeRemote) throw new Error("Disconnect from the remote PC before installing the update.");
        text("updates-status", `Downloading and verifying Rill ${candidate}…`);
        await invoke("install_app_update", { token: token.value, version: candidate });
        token.value = "";
        text("updates-status", "Follow the Windows installer to finish updating.");
      } else {
        text("updates-status", "Checking GitHub…");
        version = await invoke<string | null>("check_app_update", { token: token.value });
        text("updates-status", version ? `Rill ${version} is available.` : "Rill is up to date.");
        if (!version) token.value = "";
      }
    } catch (error) {
      version = null;
      text("updates-status", asError(error));
    } finally {
      apply.textContent = version ? `Install Rill ${version}` : "Check for updates";
      apply.disabled = close.disabled = token.disabled = false;
    }
  };
}

function updateDeviceList(): void {
  show("devices-empty", peers.length === 0);
  const storageNotice = deviceStore.temporary
    ? "Device list changes last until you close or reload Rill."
    : deviceStore.damaged ? "Some saved devices could not be loaded. Pair them again to restore them." : "";
  show("devices-storage", !!storageNotice);
  text("devices-storage", storageNotice);
  byId("devices").replaceChildren(...peers.map(peer => {
    const row = document.createElement("div");
    row.className = "device" + (activeRemote?.host === peer.host ? " selected" : "");
    const connect = document.createElement("button");
    connect.className = "device-main";
    connect.dataset.host = peer.host;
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
      if (activeRemote?.host === peer.host) void disconnect();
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
  if (hostTab) {
    session?.input({ event: "release" });
    setStatsOpen(false);
  }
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
    const peer = await pair(invite, input("pair-name").value);
    const existing = peers.findIndex(entry => entry.host === peer.host);
    if (existing >= 0) peers.splice(existing, 1);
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

function renderSessionStatus(message: string, guidance = ""): void {
  if (remoteStatus.textContent !== message) remoteStatus.textContent = message;
  const announcement = guidance ? " " + guidance : "";
  if (remoteGuidance.textContent !== announcement) remoteGuidance.textContent = announcement;
}

function showWarning(message: string, guidance: string): void {
  if (waiting.hidden) session?.input({ event: "release" });
  if (waiting.textContent !== guidance) waiting.textContent = guidance;
  renderSessionStatus(message, guidance);
  show("waiting", true);
  focusRemote.disabled = true;
}

function showPictureWarning(): void {
  if (surface.hidden) showWarning("Waiting for the first image…", "Connected to the PC.");
  else showWarning("Waiting for a fresh image…", "Showing the last image.");
}

function freshPicture(): void {
  currentPicture = performance.now();
  session?.pictureDisplayed();
  show("waiting", false);
  show("surface", true);
  if (focusRemote.disabled) focusRemote.disabled = false;
  const permission = activeRemote?.role === "control" ? "Full control" : "View only";
  const mode = status?.mode === "patches" ? "Low bandwidth" : "Live";
  renderSessionStatus(mode + " · " + permission);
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
  viewerDisplay.title = viewerDisplay.selectedOptions[0]?.text ?? "";
}

viewerDisplay.onchange = () => {
  const requested = viewerDisplay.value;
  if (requested !== displayCatalog?.selected) session?.selectDisplay(requested);
  viewerDisplay.value = displayCatalog?.selected ?? "";
};

function renderStats(stats: NerdStats): void {
  statsRows(stats).forEach(([label, value], index) => {
    let row = statsValues.children[index] as HTMLElement | undefined;
    if (!row) {
      row = document.createElement("div");
      const term = document.createElement("dt");
      term.textContent = label;
      row.append(term, document.createElement("dd"));
      statsValues.append(row);
    }
    row.hidden = value === undefined;
    const description = row.lastElementChild!;
    const content = value ?? "";
    if (description.textContent !== content) description.textContent = content;
  });
}

function setStatsOpen(open: boolean): void {
  statsPanel.hidden = !open;
  statsToggle.setAttribute("aria-expanded", String(open));
  if (!open) statsValues.replaceChildren();
  session?.setStatsVisible(open && !document.hidden);
}

statsToggle.onclick = () => {
  const open = statsPanel.hidden;
  setStatsOpen(open);
  if (open) statsPanel.focus({ preventScroll: true });
};
function dismissStats(): void {
  setStatsOpen(false);
  statsToggle.focus();
}
button("nerd-stats-close").onclick = dismissStats;
for (const element of [statsToggle, statsPanel]) element.addEventListener("keydown", event => {
  if (event.key === "Escape" && !statsPanel.hidden) {
    event.preventDefault();
    dismissStats();
  }
});
document.addEventListener("visibilitychange", () => setStatsOpen(!statsPanel.hidden));

function connectTo(peer: Remote): void {
  void disconnect();
  changeTab(false);
  activeRemote = peer;
  show("empty-view", false);
  show("session-bar", true);
  show("session-tools", true);
  show("remote-keyboard", peer.role === "control");
  if (peer.role === "control") surface.setAttribute("aria-describedby", "keyboard-release");
  else surface.removeAttribute("aria-describedby");
  text("remote-name", peer.label);
  text("route", "");
  showWarning("Connecting…", "Looking for the PC.");
  let hasRoute = false;
  session = new RemoteSession(peer, {
    route: next => {
      hasRoute = next !== null;
      status = null;
      displayedRevision = undefined;
      resetPicture();
      text("route", next ? routeName(next) : "");
      if (next) showPictureWarning();
      else showWarning("Reconnecting…", surface.hidden ? "Trying to reach the PC again." : "Showing the last image.");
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
        if (waiting.hidden || surface.hidden) showPictureWarning();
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
      if (hasRoute) {
        showWarning(message, surface.hidden ? "Check that the PC has an active display." : "Showing the last image.");
      } else {
        const guidance = "Check that Rill is sharing on the PC and both devices are online.";
        showWarning(message, (surface.hidden ? "" : "Showing the last image. ") + guidance);
      }
    },
    stats: renderStats,
    age: () => status?.mode === "video" && currentPicture ? Math.round(performance.now() - currentPicture) : 0,
    videoViewport: () => {
      const { width, height } = (surface.hidden ? viewport : surface).getBoundingClientRect();
      const physical = [Math.round(width * devicePixelRatio), Math.round(height * devicePixelRatio)] as [number, number];
      return physical[0] > 0 && physical[1] > 0 ? physical : null;
    },
  });
  updateDeviceList();
  button("disconnect").focus();
}

function routeName(peer: Route): string {
  if (peer.kind === "kamatera") return "Kamatera";
  return new URL(peer.base).hostname === "127.0.0.1" ? "Local" : "Tailscale";
}

function disconnect(): Promise<void> {
  setStatsOpen(false);
  session?.close();
  session = null;
  activeRemote = null;
  keyboardDialog.close();
  text("fullscreen-error", "");
  const finished = setSessionFullscreen(false);
  status = null;
  displayedSource = undefined;
  displayedRevision = undefined;
  renderViewerDisplays(null);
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
  return finished;
}
button("disconnect").onclick = async () => {
  const peer = activeRemote;
  await disconnect();
  if (activeRemote || byId("connect-panel").hidden) return;
  const device = peer && byId("devices").querySelector<HTMLButtonElement>('[data-host="' + CSS.escape(peer.host) + '"]');
  (device || button("open-pair")).focus();
};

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
  const level = Math.round(zoom * 100) + "%";
  if (byId("zoom-level").textContent !== level) text("zoom-level", level);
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
const pointerButtonMasks = [1, 4, 2];
surface.onpointermove = event => {
  if (pinRequested || !waiting.hidden) return;
  // Changes to overlapping buttons arrive as pointermove events.
  const mask = pointerButtonMasks[event.button];
  if (mask) {
    session?.input({ event: "button", ...point(event), button: event.button, down: (event.buttons & mask) !== 0 });
    return;
  }
  session?.movePointer(point(event));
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
  if (event.deltaY === 0) return;
  if (event.ctrlKey) {
    focus = point(event);
    button(event.deltaY < 0 ? "zoom-in" : "zoom-out").click();
  } else if (waiting.hidden) session?.input({ event: "scroll", ...point(event), dy: event.deltaY < 0 ? 120 : -120 });
}, { passive: false });

const keys: Record<string, number> = {
  Backspace: 8, Tab: 9, Enter: 13, NumpadEnter: 13, Escape: 27, Space: 32,
  PageUp: 33, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40,
  Insert: 45, Delete: 46, MetaLeft: 91, MetaRight: 92,
  Numpad0: 96, Numpad1: 97, Numpad2: 98, Numpad3: 99, Numpad4: 100, Numpad5: 101,
  Numpad6: 102, Numpad7: 103, Numpad8: 104, Numpad9: 105,
  NumpadMultiply: 106, NumpadAdd: 107, NumpadSubtract: 109, NumpadDecimal: 110, NumpadDivide: 111, NumLock: 144,
  ShiftLeft: 160, ShiftRight: 161, ControlLeft: 162, ControlRight: 163, AltLeft: 164, AltRight: 165,
  Semicolon: 186, Equal: 187, Comma: 188, Minus: 189, Period: 190, Slash: 191,
  Backquote: 192, BracketLeft: 219, Backslash: 220, BracketRight: 221, Quote: 222, CapsLock: 20,
};
function keyboard(event: KeyboardEvent): void {
  if (activeRemote?.role !== "control") return;
  if (event.code === "Escape" && event.ctrlKey && event.altKey) {
    button("remote-keyboard").focus();
    event.preventDefault();
    return;
  }
  if (!waiting.hidden) return;
  const code = event.code;
  const key = keys[code] ?? (/^(?:Key[A-Z]|Digit[0-9])$/.test(code) ? code.at(-1)!.charCodeAt(0)
    : /^F(?:[1-9]|1[0-2])$/.test(code) ? 111 + Number(code.slice(1)) : 0);
  if (!key) return;
  event.preventDefault();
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
  updateHostActions();
  if (JSON.stringify(previous) === JSON.stringify(activeHost)) return;
  const running = !!activeHost;
  for (const id of ["host-label", "ip", "relay-url", "relay-token"]) input(id).disabled = running;
  if (!running) withdrawInvite();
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

function updateHostActions(): void {
  const running = !!activeHost;
  const toggle = button("host-toggle");
  const label = sharingAction === "start" ? "Starting sharing…" : sharingAction === "stop" ? "Stopping sharing…"
    : running ? "Stop sharing" : "Start sharing";
  if (toggle.textContent !== label) toggle.textContent = label;
  toggle.disabled = sharingAction !== null;
  const indicator = byId("host-indicator");
  indicator.classList.toggle("on", running);
  const status = sharingAction ? label : running ? "Sharing on" : "Sharing off";
  if (indicator.lastChild!.textContent !== status) indicator.lastChild!.textContent = status;
  for (const id of ["invite-windows", "invite-android"]) {
    button(id).disabled = !running || sharingAction !== null || invitation.pending;
  }
}

button("host-toggle").onclick = async () => {
  if (sharingAction) return;
  sharingAction = activeHost ? "stop" : "start";
  updateHostActions();
  text("host-error", "");
  try {
    if (!isTauri()) throw new Error("Open the Windows app to share this PC.");
    if (activeHost) {
      withdrawInvite();
      await invoke("stop_host");
    }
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
  finally {
    sharingAction = null;
    updateHostActions();
    if (document.activeElement === document.body) button("host-toggle").focus();
  }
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

function withdrawInvite(message = ""): void {
  const { request, trigger } = invitation;
  invitation = { code: "", expires: 0, expiresWall: 0, request: request + 1, pending: false, trigger: null };
  const copyFocused = byId("invitation").contains(document.activeElement);
  show("invitation", false);
  const code = byId<HTMLTextAreaElement>("invite-code");
  code.value = "";
  show("invite-code", false);
  show("invite-code-label", false);
  text("copy-status", message);
  updateHostActions();
  if (copyFocused) {
    const retry = trigger ?? button("invite-android");
    (retry.disabled ? button("host-toggle") : retry).focus();
  }
}

function expireInvite(): boolean {
  if (!invitation.code || (performance.now() < invitation.expires && Date.now() < invitation.expiresWall)) return false;
  withdrawInvite("Pairing code expired. Generate a new code.");
  return true;
}

async function createInvite(role: Role, trigger: HTMLButtonElement): Promise<void> {
  if (!activeHost || sharingAction || invitation.pending) return;
  withdrawInvite("Generating pairing code…");
  const request = invitation.request;
  const expires = performance.now() + invitationLifetime;
  const expiresWall = Date.now() + invitationLifetime;
  invitation.pending = true;
  invitation.trigger = trigger;
  updateHostActions();
  try {
    const code = await invoke<string>("invite_device", { role });
    if (request !== invitation.request) return;
    const details = await readInvite(code);
    if (details.role !== role) throw new Error("The host created a code with a different permission.");
    const rendered = document.createElement("canvas");
    await QRCode.toCanvas(rendered, code, { scale: 5, margin: 4, errorCorrectionLevel: "M" });
    if (request !== invitation.request) return;
    if (performance.now() >= expires || Date.now() >= expiresWall) {
      withdrawInvite("Pairing code expired. Generate a new code.");
      return;
    }
    const qr = byId<HTMLCanvasElement>("invite-qr");
    qr.width = rendered.width;
    qr.height = rendered.height;
    const context = qr.getContext("2d");
    if (!context) throw new Error("Could not display the QR code.");
    context.drawImage(rendered, 0, 0);
    const permission = role === "view" ? "View only" : "Full control";
    qr.setAttribute("aria-label", permission + " pairing QR code");
    invitation = { code, expires, expiresWall, request, pending: false, trigger };
    const localOnly = details.routes.every(route => new URL(route.base).hostname === "127.0.0.1");
    text("copy-status", permission + (localOnly
      ? " · This code is local to this PC. To pair another device, set up Tailscale or a relay and restart sharing."
      : " · Scan in Rill for Android or copy the pairing code."));
    show("invitation", true);
    if (document.activeElement === trigger || document.activeElement === document.body) button("copy-invite").focus();
  } catch (error) {
    if (request !== invitation.request) return;
    text("copy-status", asError(error) + " Try generating the pairing code again.");
    invitation.pending = false;
    updateHostActions();
    if (document.activeElement === document.body) trigger.focus();
  } finally {
    if (request === invitation.request) {
      invitation.pending = false;
      updateHostActions();
    }
  }
}
button("invite-windows").onclick = () => void createInvite("control", button("invite-windows"));
button("invite-android").onclick = () => void createInvite("view", button("invite-android"));
button("copy-invite").onclick = async () => {
  if (expireInvite() || !invitation.code) return;
  const { request, code } = invitation;
  try {
    await navigator.clipboard.writeText(code);
    if (request === invitation.request) text("copy-status", "Pairing code copied.");
  } catch {
    if (request !== invitation.request || expireInvite()) return;
    const field = byId<HTMLTextAreaElement>("invite-code");
    field.value = code;
    show("invite-code", true);
    show("invite-code-label", true);
    field.focus();
    field.select();
    text("copy-status", "Clipboard access is unavailable. Copy the selected code.");
  }
};

updateDeviceList();
fit();
if (isTauri()) {
  const label = input("host-label");
  const ip = input("ip");
  const originalLabel = label.value;
  const originalIp = ip.value;
  invoke<HostConfig>("default_config").then(config => {
    if (label.value === originalLabel) label.value = config.label;
    if (ip.value === originalIp) ip.value = config.tailnet ?? "";
  }).catch(error => text("host-error", asError(error)));
  void refreshHost().catch(error => text("host-error", asError(error)));
}
window.setInterval(() => {
  expireInvite();
  void refreshHost().catch(() => {});
  if (status?.mode === "video" && waiting.hidden && currentPicture && performance.now() - currentPicture > 3200) {
    showPictureWarning();
  }
}, 1000);
