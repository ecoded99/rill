const { execFileSync, spawn } = require("node:child_process");
const { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } = require("node:fs");
const { join, resolve } = require("node:path");
const { createInterface } = require("node:readline");
const { setTimeout: pause } = require("node:timers/promises");
const checkLabFirewall = require("./check-lab-firewall.cjs");

const root = resolve(__dirname, "..");
const output = join(root, "output");
const qrFile = join(output, "rill-phone-pairing.png");
const state = join(process.env.LOCALAPPDATA, "RillPhoneHost");
const activeFile = join(state, "launcher.json");
const installedHost = join(process.env.ProgramFiles, "Rill", "rill-host.exe");
const workspaceHost = join(root, "target", "release", "rill-host.exe");
const overrideHost = process.env.RILL_PHONE_HOST_EXE;
const selectedHost = overrideHost ? resolve(overrideHost) : existsSync(installedHost) ? installedHost : workspaceHost;
const host = existsSync(selectedHost) ? realpathSync(selectedHost) : selectedHost;
const tailscale = join(process.env.ProgramFiles, "Tailscale", "tailscale.exe");
const port = 35833;

function currentHost() {
  if (!existsSync(activeFile)) return null;
  const record = JSON.parse(readFileSync(activeFile, "utf8"));
  if (!Number.isSafeInteger(record.pid) || record.pid < 1) return null;
  const filter = "Get-CimInstance Win32_Process -Filter 'ProcessId=" + record.pid + "' | " +
    "Select-Object ProcessId,ExecutablePath,CommandLine | ConvertTo-Json -Compress";
  const json = execFileSync("powershell.exe", ["-NoProfile", "-Command", filter], { windowsHide: true, encoding: "utf8" }).trim();
  if (!json) return null;
  const processInfo = JSON.parse(json);
  return [host, installedHost, workspaceHost].some(exe => processInfo.ExecutablePath?.toLowerCase() === exe.toLowerCase())
    && processInfo.CommandLine?.toLowerCase().includes(state.toLowerCase())
    ? record : null;
}

async function main() {
  const mode = process.argv[2];
  if (mode && mode !== "--stop" && mode !== "--refresh") {
    throw Error("Use --refresh for a new QR code or --stop to stop signed-in sharing.");
  }
  const running = currentHost();
  if (running && !mode) {
    console.log("Signed-in sharing is already running. Open " + qrFile + " or use --refresh for a new code.");
    return;
  }
  if (mode === "--stop") {
    if (running) {
      process.kill(running.pid);
      await pause(800);
    }
    console.log("Signed-in sharing is off.");
    return;
  }
  if (!existsSync(host)) {
    throw Error(overrideHost ? "RILL_PHONE_HOST_EXE does not point to a host executable."
      : "Build or install Rill on this Windows PC first.");
  }
  if (!existsSync(tailscale)) throw Error("Install and connect Tailscale on this Windows PC first.");
  const ip = execFileSync(tailscale, ["ip", "-4"], { windowsHide: true, encoding: "utf8" }).trim();
  if (!/^100\.(6[4-9]|[78][0-9]|9[0-9]|1[01][0-9]|12[0-7])\.\d{1,3}\.\d{1,3}$/.test(ip)) {
    throw Error("Connect Tailscale on this Windows PC first.");
  }
  const { toFile } = require(require.resolve("qrcode", { paths: [join(root, "desktop")] }));
  checkLabFirewall(host);
  if (running) {
    process.kill(running.pid);
    await pause(800);
  }
  mkdirSync(state, { recursive: true });
  mkdirSync(output, { recursive: true });
  const child = spawn(host, ["--tailscale", "--port", String(port), "--state", state, "--view-invite"], {
    windowsHide: true, stdio: ["ignore", "pipe", "pipe"],
  });
  let failure = "";
  child.stderr.on("data", data => { failure = (failure + data.toString()).slice(-4096); });
  process.once("SIGINT", () => child.kill());
  const code = await new Promise((ready, fail) => {
    createInterface({ input: child.stdout }).on("line", line => {
      if (line.startsWith("rill1.")) ready(line);
    });
    child.once("error", fail);
    child.once("exit", () => fail(Error(failure.trim() || "The signed-in host stopped.")));
  });
  try {
    let healthy = false;
    for (let attempt = 0; attempt < 8 && !healthy; attempt++) {
      const response = await fetch("http://" + ip + ":" + port + "/health", {
        signal: AbortSignal.timeout(1000),
      }).catch(() => null);
      healthy = response?.ok && await response.text() === "rill";
      if (!healthy) await pause(250);
    }
    if (!healthy) throw Error("The Tailscale listener is unavailable.");
    await toFile(qrFile, code, { width: 720, margin: 4, errorCorrectionLevel: "M" });
    if (process.env.RILL_PHONE_PAIR_VIA_ADB === "1") {
      writeFileSync(join(state, "adb-invite.txt"), code, "utf8");
    }
    writeFileSync(activeFile, JSON.stringify({ pid: child.pid }), "utf8");
    console.log("Ready to pair over Tailscale. Open " + qrFile + " and scan it within five minutes.");
  } catch (error) {
    child.kill();
    throw error;
  }
}

main().catch(error => {
  console.error(error.message.replace(/rill1\.[A-Za-z0-9_-]+/g, "<pairing code>"));
  process.exitCode = 1;
});
