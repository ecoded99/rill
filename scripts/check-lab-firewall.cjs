const { execFileSync } = require("node:child_process");
const { join } = require("node:path");

module.exports = function checkLabFirewall(host, shaper) {
  const args = ["-NoProfile", "-NonInteractive", "-File", join(__dirname, "check-lab-firewall.ps1"),
    "-HostExecutable", host];
  if (shaper) args.push("-ShaperExecutable", shaper);
  try {
    execFileSync("powershell.exe", args, { windowsHide: true, encoding: "utf8", stdio: ["ignore", "ignore", "pipe"] });
  } catch (error) {
    throw new Error(error.stderr?.trim() || error.message, { cause: error });
  }
};
