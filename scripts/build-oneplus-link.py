"""Build a separate synthetic host whose ICE candidates point to the test UDP link."""

import os
from pathlib import Path
import shutil
import subprocess


root = Path(__file__).resolve().parents[1]
out = root / ".rill-test/shaped-oneplus"
package = "rill-shaped-oneplus"
out.mkdir(parents=True, exist_ok=True)
for name in ("Cargo.lock", "Cargo.toml"):
    shutil.copyfile(root / name, out / name)
for crate in ("host", "protocol", "relay", "desktop/src-tauri"):
    to = out / crate
    to.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(root / crate / "Cargo.toml", to / "Cargo.toml")
    shutil.copytree(root / crate / "src", to / "src", dirs_exist_ok=True)


def replace(name, old, new, count=1):
    path = out / name
    code = path.read_text(encoding="utf-8")
    if old not in code:
        raise RuntimeError(f"Test host build hook no longer matches {name}")
    path.write_text(code.replace(old, new, count), encoding="utf-8")


replace("host/Cargo.toml", 'name = "rill-host"', f'name = "{package}"')
with (out / "host/Cargo.toml").open("a") as manifest:
    manifest.write(f'\n[lib]\nname="rill_host"\n\n[[bin]]\nname="{package}"\npath="src/main.rs"\n')
replace(
    "desktop/src-tauri/Cargo.toml", "rill-host = { path", f'rill-host = {{ package = "{package}", path'
)
replace("Cargo.lock", '"rill-host"', f'"{package}"', -1)
offer = "offer_with_candidates(&offer_sdp, &gathered.lock().unwrap(), tailnet_ip)"
replace("host/src/rtc.rs", f"let sdp = {offer};", f"let sdp = shaped_sdp(&{offer}, true);")
replace(
    "host/src/rtc.rs",
    "SessionDescription::parse(sdp, SdpType::Answer)?",
    "SessionDescription::parse(&shaped_sdp(sdp, false), SdpType::Answer)?",
)
replace("host/src/rtc.rs", "if accepted {\n                            signal", '''if accepted {
                            if rill.synthetic {
                                tracing::info!(target: "rill_oneplus_lab", "lab activation");
                            }
                            signal''')
replace("host/src/rtc.rs", "let (width, height) = Patches::dimensions(&frame);", '''let (width, height) = Patches::dimensions(&frame);
                    if rill.synthetic {
                        tracing::info!(target: "rill_oneplus_lab", generation=epoch, bitrate,
                            video=u8::from(configured != Profile::Patches), hold=u8::from(hold_video), "lab status");
                    }''')
replace("host/src/rtc.rs", "video.capture_frame(&to_video(&frame, max_width, &regions, detail_request, desktop_viewport, &mut rgba));", '''let output = to_video(&frame, max_width, &regions, detail_request, desktop_viewport, &mut rgba);
                            let submitted = video.capture_frame(&output);
                            if rill.synthetic && submitted {
                                tracing::trace!(target: "rill_oneplus_lab", generation=epoch,
                                    width=output.buffer.width(), height=output.buffer.height(), "lab video submitted");
                            }''')
with (out / "host/src/rtc.rs").open("a", encoding="utf-8") as rtc:
    rtc.write((root / "scripts/oneplus-link-sdp.rs").read_text(encoding="utf-8"))

target = Path(os.environ.get("CARGO_TARGET_DIR", root / "target")).resolve()
command = ["cargo", "build", "--locked", "--release", "-p", package]
if crt := os.environ.get("RILL_LAB_MSVC_CRT"):
    command = ["cargo", "rustc", "--locked", "--release", "-p", package,
               "--bin", package, "--", "-L", f"native={crt}"]
subprocess.run(
    command,
    check=True,
    cwd=out,
    env=dict(os.environ, CARGO_TARGET_DIR=str(target)),
)
print(target / "release" / f"{package}.exe")
