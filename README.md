# Rill

Rill shares a Windows desktop with paired Windows and Android devices. It uses WebRTC video on capable links and can stream independent WebP updates when the connection slows. Devices paired with a full-control invitation can move the pointer and type. Viewing grants allow pan and zoom. The host prioritizes the pointer, recent input, or a pinned area.

Rill keeps a high-quality video stream on fast links, including during motion and zoom. A large viewer can request higher resolution and a higher encoder ceiling when the link supports it. On Android, **kbps in** measures received transport payload. [WebRTC statistics](https://www.w3.org/TR/webrtc-stats/)

On constrained links, the Android viewer can use independent WebP updates. When you zoom in while using these updates, Rill sharpens the visible area starting near the center. Animation elsewhere on the desktop can continue while those pixels sharpen. The rate of refinement depends on available bandwidth.

Panning or zooming reuses detail already on the phone. The host sends newly visible tiles, replacements for changed pixels, and finer samples where the new zoom needs them. The phone can also reuse offscreen tiles when you pan back. The cache has a 32 MiB pixel budget. A new capture generation or connection resets the delivery records. During an interruption the viewer can continue displaying the last sharp image.

The host starts with one detail update in flight and grows to four as acknowledgements arrive on time. Acknowledgements identify the capture generation, preview and decoded dimensions. A tile that arrived at reduced resolution can sharpen in smaller pieces. Adjacent cells that compress well can share a single update. Cursor changes travel on a separate channel and idle paths probe less often.

On supported Windows displays, Desktop Duplication supplies move and dirty rectangles. The phone can copy a moved region from its last acknowledged preview and apply the exposed pixels together. The host also checks for window translations and vertical scrolling when the compositor supplies only changed pixels. It sends a full preview when the reference is uncertain or the repairs would cost more.

## Connect your devices

1. Install Rill on the Windows host. In **Share this PC**, check the detected Tailscale IP and start sharing. Choose the monitor to share.
2. Choose **Full control** or **Android viewer** to create a five-minute pairing invitation. Paste the code into Rill or scan its QR code in the Android app.
3. Choose the paired PC to connect again. **Revoke** ends that device's access. **Stop sharing** ends all sessions and turns off sharing at the next boot.

On Android, tap a paired PC to open its desktop. A single bar sits below the desktop in portrait and above it in landscape. **Fit** shows the whole desktop. **Fill** covers the available space. In viewing mode, swipe to pan, pinch to zoom, or double-tap to zoom in or return to Fit. Tap the image to hide or show the bar. The **⋯** menu contains connection details, **Disconnect**, and any zoom or sizing controls that do not fit in a narrow window.

Full-control sessions start in Touchpad mode. Swipe with one finger to move the pointer and tap to click at its current location. Tap with two fingers to right-click. Slide two fingers vertically to scroll, or pinch to zoom. The picture follows the pointer near a cropped edge. Hold briefly before moving one finger to drag, or use **Hold left button** and **Drop**. Choose **Switch to viewing** in **⋯** for one-finger panning. Press Android Back to reopen hidden controls in Touchpad mode. Tap the keyboard button to open **Remote text** below the desktop. Type or paste into the field, then select **Send** to send it to the focused Windows app. The Windows Enter button sends any draft before pressing Enter. Use **Copy unconfirmed text** if the host cannot confirm delivery. Rill shows the Windows cursor image and its hotspot when the host supports cursor images.

The desktop viewer's display picker and Android's **Shared display** menu can switch between a single monitor and **All displays**. The active full-control device or the host can change the shared source. Viewing sessions follow that choice.

The machine-wide Windows installer registers a console broker and a separate network service. Once you start sharing through the service, Rill saves the host configuration for the next boot. A paired controller can send input to the active Windows desktop, including the lock and sign-in screens. Windows handles authentication and permissions. The host needs to be powered on, Windows needs a working network, and the Tailscale path needs [Run unattended](https://tailscale.com/docs/how-to/run-unattended). Use a test PC for the first reboot and unlock trial.

Windows Firewall saves application rules for a full executable path and network profile. A host built in another worktree can therefore need separate approval. Reusing the same installed path lets upgrades match that rule. The signed-in phone-sharing script prefers the installed Rill host. Set `RILL_PHONE_HOST_EXE` to test a specific build and keep that override when refreshing or stopping it. [Windows Firewall rules](https://learn.microsoft.com/en-us/windows/security/operating-system-security/network-security/windows-firewall/rules)

With the phone connected to the network you want to test, run `tailscale ping <phone-name>` on the PC. A publicly routed or local IP endpoint in the reply indicates a direct path. `via DERP` indicates a Tailscale relay. If the path stays on DERP, run `tailscale netcheck` on the PC. On a router with a reachable public IPv4 address, forwarding Tailscale's actual UDP listening port to the PC can improve the chance of a direct connection. Tailscale on Windows defaults to UDP 41641. A Kamatera relay can help when direct UDP is unavailable and its route is faster than DERP. [Tailscale connection types](https://tailscale.com/docs/reference/connection-types) and [Tailscale firewall ports](https://tailscale.com/docs/reference/faq/firewall-ports).

## Kamatera

The [Compose deployment](deploy/compose.yaml) includes the Linux rendezvous service and coturn. A Windows host makes an outbound signaling connection. Each paired device signs its connection details, and WebRTC encrypts media and input end to end.

1. On the VPS, copy [the environment template](deploy/.env.example) to `deploy/.env`. Set public DNS for both hostnames and enter the VPS's IPv4 address. Generate separate random 32-character-or-longer values for the deployment token and TURN secret.
2. Put the TURN hostname's trusted TLS certificate and key in the mounted certificate directory as `fullchain.pem` and `privkey.pem`. Give the coturn container read access to them and restart coturn after certificate rotation.
3. Use the existing HTTPS reverse proxy to send the signaling hostname to `127.0.0.1:47851` with WebSocket upgrades. Run `docker compose --env-file deploy/.env -f deploy/compose.yaml up -d --build`. Add `--profile standalone` before `up` to start the included Caddy proxy on a VPS with ports 80 and 443 available.
4. Allow inbound UDP on the configured TURN listener and relay-port range, and inbound TCP on the TURN TLS port. Enter the signal HTTPS origin and deployment token in the Windows host before pairing. Each viewer's invitation includes the configured routes.

When both routes are available, the client starts with the first reachable one. It keeps the other route ready with small probes and switches if it fails over or measures a sustained improvement.

## Build

- Windows x64 uses Rust, MSVC 14.50 or later, clang-cl, Node.js, and the Windows SDK. Run [scripts/build-windows.ps1](scripts/build-windows.ps1) from a Visual Studio developer shell. The script uses a short Cargo target path and links the C++ runtime statically.
- Android uses JDK 17 and Android SDK 36. From `android`, set `ANDROID_HOME` or configure `sdk.dir` in `local.properties`, then run `.\gradlew.bat :app:assembleDebug`. The installable preview APK is in `app/build/outputs/apk/debug`.
- `scripts/test-oneplus.py` uses the dedicated OnePlus and a synthetic host. It reuses one saved test identity per role across worktrees and accepts `--role control` for full-control fixtures. The runner refuses to use an unrelated open viewer.
- Build the relay with the Compose command above, or use `cargo build --locked --release -p rill-relay`.

## App updates

Install the [latest Rill release](https://github.com/ecoded99/rill/releases/latest) to enable updates from the public GitHub repository without signing in. On Windows, the console service checks for signed stable releases after startup and every six hours. It installs a newer release in the background when the desktop app is closed and no remote viewers are connected. If the host is in use or the update check fails, it checks again in 15 minutes.

Starting with 0.2.15, **App updates** can request a background install and close the app. To request a check from PowerShell, first choose **Quit Rill** from the Windows notification area if the app is open.

```powershell
& "$env:ProgramFiles\Rill\rill-host.exe" --update-now
```

The service verifies and installs the signed release without an administrator prompt. Reopen Rill after the update finishes.

Windows verifies the updater signature before running the installer. Android checks the download against GitHub’s checksum, confirms the APK matches the installed app’s signing certificate, and opens Android’s installer for approval. Android may ask you to allow installs from Rill the first time.

To publish another release, increment the desktop and workspace versions and increase Android’s `versionCode` along with its `versionName`. Build Windows with `TAURI_SIGNING_PRIVATE_KEY` pointing to the existing updater key and set its password if required. Set `RILL_ANDROID_KEYSTORE`, `RILL_ANDROID_STORE_PASSWORD`, `RILL_ANDROID_KEY_ALIAS`, and `RILL_ANDROID_KEY_PASSWORD` for the existing Android signing key and run `:app:assembleRelease`. Keep both private keys backed up outside the repository. Push the commit and its `vX.Y.Z` tag before running `scripts/publish-github-release.ps1 -Tag vX.Y.Z -NotesFile <file>`. The script uploads both binaries, the Windows signature and update manifest, and the checksums to a draft before making it the latest release.

## Verification

Run `cargo test --locked --release -p rill-protocol -p rill-host` for adaptation, routing, pairing, and revocation checks.

The Windows lab uses a synthetic desktop with a clickable color target. From the project root, build `rill-host`, run `npm.cmd --prefix desktop ci`, and start `npm.cmd --prefix desktop run dev -- --port 5173 --strictPort`. In a second shell, run `node scripts/test-weak-link.cjs network`. The script uses installed Microsoft Edge and forwards the encrypted WebRTC datagrams through two local UDP sockets. It applies the bandwidth limit and packet loss in each direction, with 300 ms of base round-trip delay. Set `RILL_TEST_HOST_EXE` if the host executable is outside the workspace build directory, or `RILL_TEST_IP` to choose a different local IPv4 interface.

Run the same script with `freshness` to verify that the last image stays marked stale until a new one arrives, or `permissions` to check that a viewing grant cannot control the host and a used invite cannot pair a second device. These direct tests skip the Node UDP shaper. Rill and the browser still use WebRTC sockets for the session.

The Windows lab and signed-in phone launcher check existing firewall policy before starting a host. The check looks for enabled inbound application allows for the host's exact path, TCP and UDP, and each active firewall profile. WebRTC chooses listening ports and interfaces at runtime, so the check requires rules that cover those dynamic binds. Shaped tests also check inbound UDP for the Node executable. Reuse an approved build path with `RILL_TEST_HOST_EXE` for the desktop lab or `--host` for the Android runner. A physical phone still receives media over LAN even when ADB carries signaling. [Windows Firewall application notifications](https://learn.microsoft.com/en-us/windows/security/operating-system-security/network-security/windows-firewall/filter-origin-documentation)

| Release test | Expected result |
|---|---|
| 128 kbps, 300 ms RTT, 2 percent loss | At least 95 of 100 actions show the correct remote pixels within two seconds. |
| 32 kbps | A small change is visible within eight seconds and updates do not queue indefinitely. |
| Five-second outage or Android network handoff | A fresh view returns within eight seconds after connectivity returns. |
| Each route alone, then with each route degraded | The session uses the available route and moves to a materially faster path without repeated switching. |
| Reboot, sign-in, lock, revoke, and Android view-only | The controller reaches the physical Windows console after reboot. The host rejects revoked devices and rejects input from a viewing grant. |

### Preview results

| Local test | Result |
|---|---|
| 128 kbps, 300 ms base RTT, 2 percent configured packet loss | Two runs showed the correct pixels for 99 of 100 and 100 of 100 clicks within two seconds. Median latency was 711–716 ms, and the 95th percentile was 1,346–1,399 ms. |
| 32 kbps with the same delay and loss | A click changed the visible target in 833–994 ms. |
| Five-second outage on the 32 kbps link | The viewer showed a fresh image 1.6–2.6 seconds after the path returned. |
| Clean link restored at 1 Mbps | Video resumed in 28–29 seconds. |
| Viewing grant and pairing reuse | The host ignored input from the viewing grant and rejected reuse of its invitation. |
| Windows preview app | The built app paired through its native bridge, rendered screen updates, and zoomed. |
| Android 16 emulator on the original view-only build | View-only playback and fullscreen passed. The live view was confirmed four seconds after changing the default network from Wi-Fi to cellular. |
| Linux relay | The container passed signaling and TURN credential issuance checks. |

Physical Windows sign-in after reboot, physical Android Wi-Fi/cellular handoff, and failover between real Tailscale and Kamatera endpoints require field tests.

### Viewer responsiveness update

The workstation and S24 Ultra established a direct Tailscale connection over Wi-Fi with a 5–7 ms ping. The Android comparison flipped a color card on Windows 12 times and sampled the displayed pixels through ADB. A single screenshot took about 438 ms to collect, which is included in the reported timings. The tuned comparison uses the motion-adaptive host for the phone test and the final viewer for the shaped desktop test.

| Test | Previous preview | Tuned preview |
|---|---:|---:|
| S24 Ultra median for a small visible change, including ADB polling | 1,180 ms | 953 ms |
| S24 Ultra slowest of 12 changes, including ADB polling | 1,547 ms | 1,000 ms |
| S24 Ultra received rate at the last sample of the color-card test | 156 kbps | 56 kbps |
| 128 kbps, 300 ms base RTT, 2 percent configured loss, 100 desktop actions | 711 ms median, 1,218 ms p95 | 475 ms median, 1,101 ms p95 |
| Delivered rate during those 128 kbps desktop actions, including UDP and IPv4 headers | 20 kbps | 38 kbps |
| One visible change at 32 kbps | 996 ms | 681 ms |
| Fresh image after a five-second outage at 32 kbps | 2.6 s | 3.9 s |
| Return to video when the shaped link recovered to 1 Mbps | 27.9 s | 12.2 s |

Both sets of 100 desktop actions reached the screen within two seconds. The final viewer kept its existing connection through the outage. A 12-action repeat saw a 1.8-second change at 32 kbps, a fresh image 2.3 seconds after the outage, and video 10.3 seconds after bandwidth recovered. One intermediate build exceeded the eight-second recovery target before the change to keep probing the existing connection. The comparison measures one desktop workload and one physical phone. A direct path or relay performance from a different network still needs a field comparison.

### Adaptive tile delivery on the S24 Ultra

The same paired phone displayed a chart at 4× zoom on each build. The chart changed in 18 source tiles. First preview measures the first visible chart change. Sharp measures when at least 16 of the 18 regions resolved the test stripes. Cursor measures when the dot appeared at its new location. Values are medians of three changes and include Android screen recording, ADB transport and frame sampling. The two slow links added 150 ms per direction and configured 2% packet loss per direction. The 1 Mbps link had no added delay or loss.

| Link | First preview, previous → updated | Sharp, previous → updated | Cursor, previous → updated | Fresh image after a five-second outage, previous → updated |
|---|---:|---:|---:|---:|
| 32 kbps | 1.27 → 1.56 s | 12.27 → 3.84 s | 1.02 → 1.00 s | 1.47 → 0.75 s |
| 128 kbps | 1.22 → 0.88 s | 8.47 → 2.20 s | 1.02 → 0.98 s | 1.55 → 0.89 s |
| 1 Mbps | 0.36 → 0.36 s | 1.25 → 0.58 s | 1.66 → 0.67 s | 1.05 → 1.09 s |

The 32 kbps first preview took about 0.30 seconds longer in this small sample. During the first eight seconds after zooming, downlink traffic at 32 kbps was 12.72 kbps on the previous build and 15.66 kbps on the update, including UDP and IPv4 headers.

With a static view left to settle for 25 seconds, a separate 20-second sample measured idle downlink traffic falling from 13.39 to 9.44 kbps on the 32 kbps link and from 14.10 to 9.80 kbps on the 128 kbps link. In a single abrupt 128-to-32 kbps transition, the first new color reached the updated phone in 1.36 s. Restoring the link to 1 Mbps after a five-second outage displayed fresh content in 1.25 s. These transition timings include ADB screenshot collection. The previous build's two idle measurements were collected in separate runs following an ADB interruption.

For stage timings, run the host with `RUST_LOG=rill_host=trace`. Pixel events include generation, update ID, byte count, encode-and-queue time and capture age. Native capture events include copy time and rectangle counts. Android system traces expose the `Rill.decodeDetail` and `Rill.drawDetail` sections.

On the restored direct connection, fine stripes stayed visible through a 164-pixel pan and four zoom changes. All 17 sampled drag frames showed the window in one piece over 380 pixels of travel. The cursor was within 1.4 phone pixels of its expected position in three alignment checks.

### OnePlus Android regression tests

The dedicated physical test device is a OnePlus 8 Pro (IN2023) running Android 12. On Windows, run `python scripts/test-oneplus.py --apk dist/Rill-Android.apk` with the test phone attached. The test requires Pillow, a JDK, Android SDK platform 36 and Build Tools 36.0.0. It checks the hardware serial and model, prefers USB and can discover the same phone through paired wireless ADB. Set `RILL_ONEPLUS_TRANSPORT=wireless` to exercise that transport explicitly.

The runner starts a hidden, view-only synthetic host on port 35841. Pillow draws test frames offscreen and publishes them to that host. ADB carries signaling and the real WebRTC connection carries the images to the phone. The suite checks rotation, fullscreen, activity transitions, pan travel, pinch anchoring and host restart while text is sharp. It temporarily installs a separate Android instrumentation package to generate two-finger input. It removes the package after the pinch, restores the original rotation mode and removes its port mapping on exit. Windows capture and input integration checks belong in a separate VM or desktop session.

Use `--viewport-only` to compare the phone's measured layout and the host's actual encoded tile sizes at four zoom levels. Add `--cap-kbps 32` to test with a constrained bandwidth estimate. Use `--pan-only` for three ten-swipe timing trials or `--measure-motion` for a moving marker with 10 seconds of warmup and 26 seconds of sampling.

Use `--edges-only` to repeat the viewer edge tests. The runner measures drag travel and tap jitter, checks the panned position across an Android theme change, and pans to marked edges after switching between ultrawide, portrait and square sources. It restores the phone's theme and rotation settings afterward.

To measure sharpening under packet loss and jitter, connect the OnePlus over USB and to the host's LAN over Wi-Fi. Run these commands from the repository root with the Windows Rust build environment active and Node, Pillow and NumPy installed.

```powershell
python scripts/build-oneplus-link.py
python scripts/test-oneplus.py --host target/release/rill-shaped-oneplus.exe --sharpen-link 32,128,1000 --trials 3 --results .rill-test/pan-sharpen.json
```

The lab host routes WebRTC through two dedicated UDP ports. The runner checks that cutting this link freezes the image and that restoring it delivers a changed frame. Each trial uses a fresh session and measures a zoom from fit to 4×, a pan into new detail, and a pan back to the cached area. A USB screenshot must resolve three-source-pixel strokes in at least eight of nine patches near the viewing center. The results file records time from gesture completion, screenshot sampling time, the encoded tile dimensions, and packet and drop counts in both directions. Use `--resume` with the same build and results path to continue an interrupted run.

The three profiles apply 32/16, 128/48 and 1000/500 kbps downstream/upstream. Their added one-way delays are 150 ± 85, 100 ± 55 and 20 ± 8 ms respectively, with independent packet-loss probabilities of 3%, 2% and 0.5% per direction. The slowest profile also checks a cached pan while all traffic is blocked. To test reactivation separately, use `--sharpen-link 128 --outage-only` with a separate results file. This drops the downlink for four seconds while upstream probes continue, zooms the phone on the retained image, then measures how long fine detail takes to return.

The host can sharpen up to four adjacent under-resolved cells with one lossless WebP and one receipt. Large or complex updates fall back to smaller areas. During a brief gap in replies the phone can keep the current view and its tiles if the host supports retaining the viewing session. A healthy alternate route can still take over. Selecting a route again starts a new image reference on the host.

#### Reading text after a pan or zoom

On a constrained connection, the Android viewer shows cached pixels as the gesture moves. Once the new position settles, the host can send a short horizontal strip across the center at the detail level the phone can display. The encoded image has an 870-byte budget. At 32 kbps, 870 bytes alone take 218 ms to transmit before transport overhead, queueing or loss. The host first tries lossless color, then reduces the number of shades or the size of the crop if necessary. It charges the strip to the same bandwidth budget as the surrounding tiles. Fully refined cached tiles take precedence over the strip. Ordinary tile updates then finish the visible area.

Three existing approaches informed this design. Chrome Remote Desktop tracks changed regions for later quality improvements. TurboVNC uses compact two-color and indexed-color representations for regions with few colors. Xpra schedules a lossless refresh after a lossy update. Research on foveated remote rendering also found that prioritizing a small area can preserve detail there at lower overall bandwidth. Rill uses the center of the phone viewport as its reading position. [Chromium encoder source](https://chromium.googlesource.com/chromium/src/+/HEAD/remoting/codec/webrtc_video_encoder.h) · [TurboVNC encoding methods](https://turbovnc.org/About/Introduction) · [Xpra auto-refresh](https://xpra.org/manual) · [Foveated Encoding for Large High-Resolution Displays](https://pure.rug.nl/ws/files/179996046/Foveated_Encoding_for_Large_High_Resolution_Displays.pdf)

A whole-tile prototype took a median 4.59 s after zoom and 2.91 s after pan to deliver a readable center line across three OnePlus sessions. A line can cross several tile boundaries. Encoding one strip lets the phone draw both ends as soon as a single update arrives. RDP's GDI extension can refer to previously cached character images in drawing commands. Rill receives a desktop bitmap, so its strip carries the actual glyph pixels and works across applications. [Microsoft RDP cache specification](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpegdi/a922b0f7-7dc9-4b55-8567-be4d1038d97f)

To repeat the text test, install Tesseract with its English language data on the test PC and use the shaped host built above. Each session connects at the 1000 kbps profile, switches to the 32 kbps profile three seconds before the first gesture and stays there through the return pan. The timer starts on gesture release. OCR must transcribe a complete line of 15-pixel text, including case and digits, from an actual phone screenshot. OCR runs on the test PC. The viewer receives image data. The runner independently measures the surrounding fine strokes. Add `--dense-text` to exercise dark and light text panels, or use `--reading-edges` for a separate four-point peripheral detail test.

```powershell
python scripts/test-oneplus.py --host target/release/rill-shaped-oneplus.exe --sharpen-link 32 --read-center --trials 5 --results .rill-test/read-center.json
```

Five fresh sessions per release on the OnePlus 8 Pro produced the following medians at 32/16 kbps, with 3% configured loss in each direction and 150 ± 85 ms added one-way delay. Each result includes collection of the phone screenshot over USB.

| Gesture | Center line readable, previous | Center line readable, updated | Eight of nine nearby patches sharp, previous | Eight of nine nearby patches sharp, updated |
|---|---:|---:|---:|---:|
| Zoom from fit to 4× | 4.17 s | 1.69 s | 9.06 s | 9.41 s |
| Pan into new detail | 3.16 s | 1.67 s | 8.78 s | 7.44 s |
| Pan back to cached text | 0.36 s | 0.39 s | 0.36 s | 0.39 s |

The updated center line was readable in 1.23–3.20 s after zoom and 1.20–2.45 s after pan. Individual center updates occupied 624–782 bytes including the 40-byte Rill header, before transport overhead. A gesture generated one to four of these updates as the viewport moved. All five return pans reused cached text in the first screenshot and generated zero center updates. A separate pan with all packets blocked resolved all nine patches in the first screenshot at 0.39 s.

Three further sessions on dense text panels gave median center-line times of 1.25 s after zoom into dark text-editor styling and 1.75 s after pan into a light panel. All six new views were readable within 2.88 s. The dark panel used a narrower 184 × 64 update weighing 656 bytes including its header. The additional height kept the tops and bottoms of glyphs together. On the standard chart, four peripheral targets resolved between 13.59 and 23.91 s after zoom in a separate run. Those four points sample the outer viewport. Timing every visible pixel would require a different test.

#### Viewport updates and intermediate detail

Finger lift sends the final viewport immediately after a pan or pinch. A double-tap zoom and a zoom button press that reaches the zoom limit also send immediately. With a compatible host, these updates use a 31-byte message on the existing fast channel. A receipt or a matching center strip cancels the reliable-channel retry. The host ignores superseded request IDs and drops unsent fragments that no longer cover the requested view. A settled view can send a center strip as soon as the pixel buffer is empty. The strip can precede the receipt for its matching background frame and expires when a newer frame is decoded. Its bytes count toward the wait before the next tile.

On a narrow link the host caps individual detail fragments at 1,400 image bytes and waits for the pixel send buffer to drain. On a higher-latency path it briefly lowers the send budget and defers bandwidth probes as the new view settles. The center strip and nearby tiles lead. Farther tiles with fine strokes can arrive at three-quarters of their target sampling density before the final pass. The host batches up to eight tiles within a 2,400-byte image budget during this pass and sends full detail immediately when it fits. It groups tiles where strokes cross a boundary or schedules the other half next when a batch is too large. The byte pacer can keep two independent updates in flight while an earlier receipt returns. Both passes reuse decoded tiles and preserve sharper copies on the phone.

Use `--reading-edges` to measure four peripheral lines and their fine-stroke targets. Add `--dense-text` for crowded windows at those same locations. The test PC checks screenshots for complete synthetic lines that cross cache-cell borders.

On the same 32/16 kbps profile, three sessions with the updated host and viewer gave the following medians. The previous release results came from five sessions. The host timestamps measure when the first center image was encoded for sending. Readability and fine-detail timings include the USB screenshot sample.

| Measurement | Previous | Updated |
|---|---:|---:|
| First center image ready to send after zoom | 0.41 s | 0.28 s |
| First center image ready to send after pan | 0.49 s | 0.27 s |
| Center line readable after zoom | 1.69 s | 1.64 s |
| Center line readable after pan | 1.67 s | 1.25 s |
| Eight of nine nearby patches sharp after zoom | 9.41 s | 4.44 s |
| Eight of nine nearby patches sharp after pan | 7.44 s | 7.19 s |

The three cached return pans were readable in the first screenshot, sampled 0.36–0.41 seconds after release. Eight of nine fine-stroke targets reached the sharpness threshold in the first screenshot during a separate cached pan with all packets blocked.

On the dense peripheral chart, three lines met the exact OCR check in 55–63 seconds in two runs of the updated build. Those same lines took 69–78 seconds on the previous build. All four fine-stroke targets resolved in 50–62 seconds. OCR read the fourth line's `B` as an `8` through the 95-second observation window. The saved phone crop showed the line at the end of the test. On the sparse chart, a build with the same tile scheduler took 28–32 seconds for the four lines, compared with 27–29 seconds on the previous release.

#### Earlier tile sharpening measurements

On the OnePlus 8 Pro, three fresh sessions per build and profile gave these median times to resolve the center detail. Times include USB screenshot collection. One previous-build zoom at 128 kbps exceeded the 40-second observation window. All 27 gestures on the updated build reached the threshold.

| Down / up | Zoom from fit to 4×, previous → updated | Pan into new detail, previous → updated |
|---|---:|---:|
| 32 / 16 kbps | 11.58 → 7.88 s | 11.67 → 6.22 s |
| 128 / 48 kbps | 4.38 → 1.91 s | 2.09 → 1.55 s |
| 1000 / 500 kbps | 1.20 → 0.75 s | 0.78 → 0.38 s |

All nine return pans were sharp in the first screenshot, collected 0.33–0.39 seconds after release. A separate pan into the cached area resolved all nine patches in the first capture while the link dropped every packet. After four seconds of downlink-only loss at 128 kbps, zoomed detail recovered in 2.42, 3.22 and 3.70 seconds from restoration.

With `--sharpen-link 32 --pan-only`, the off-center pinch drifted 1.5 phone pixels. Across three ten-swipe runs, Android reported p95 frame times of 13, 10 and 10 ms and marked 39 of 985 frames late.

Android sends the measured desktop width and height in physical pixels after zoom, together with the visible source rectangle. The host uses them to size video previews and sample visible detail tiles. A tile can use any density from one to 128 samples per 128 source pixels. Rotation, fullscreen and zoom recalculate the target. Zooming out reuses cached sharper tiles. During zoomed video the host keeps a coarse overview outside the visible region so a pan can immediately show its surroundings. Older viewers continue to use their previous sampling limits.

On the OnePlus, a 3840 × 2160 synthetic desktop fits into 1080 × 608 physical pixels in portrait with the bottom bar visible or hidden. In landscape it uses 1664 × 936 with the top bar visible and 1920 × 1080 with the bar hidden. With a 32 kbps host cap, the host encoded 36 samples per 128 source pixels at portrait fit, 45 at 1.25×, 70 at 1.95× and 128 at 4× for visible tiles.

#### Earlier weak-link and cached-pan measurements

Pan and pinch now transform the cached desktop layer directly. Crossing a source tile boundary updates which rows or columns are eligible for drawing. Continuous gestures coalesce their viewport messages according to the estimated link rate.

Across three ten-swipe trials Android marked 51 of 1,180 frames late on the previous build (4.32%) and 30 of 1,235 on the shipping build (2.43%). Trial p95 frame times were 14, 10 and 10 ms before and 10 ms in all three trials afterward. A 190-pixel swipe moved the image 188 pixels from the center and 189.5 pixels from the enlarged edge. A two-finger pinch enlarged the marker from 23 to 56 pixels with 0.5 pixel of midpoint drift.

For sparse remote motion the host can encode the old and new positions in one cropped update. On high-latency links it can send one newer, independently decodable overview while waiting for a receipt. A late receipt cannot advance the reference. Unchanged native tiles remain visible. Initial previews have a transmission budget that scales with the link rate, and settled detail can still reach source resolution.

On shaped Wi-Fi with 300 ms added round-trip delay and 2% packet loss in each direction, the same OnePlus viewed the same continuously moving marker for 26 seconds per build and rate. The phone was sampled over USB every 0.35–0.38 seconds. The gaps below measure changes visible in those samples.

| Link | Visible positions, previous → current | p95 gap, previous → current | Longest gap, previous → current | Downstream traffic, previous → current |
|---|---:|---:|---:|---:|
| 32 kbps | 35 → 44 | 1.43 → 0.81 s | 1.45 → 1.79 s | 15.1 → 13.7 kbps |
| 128 kbps | 46 → 53 | 1.13 → 0.77 s | 1.50 → 1.13 s | 17.4 → 15.6 kbps |

All 19 sampled scroll frames kept their two sides aligned. A two-color Windows window was then dragged across the desktop on both weak links. All 36 sampled frames kept both halves aligned and showed one copy of the window. Other checks covered fullscreen exit by button and Back, both screen orientations, Home and resume, disconnect and reconnect, and process restart with the saved pairing. When the host stopped, the stripe contrast remained 128.4 before and during the outage. Fresh pixels appeared 4.33 seconds after the host restarted.

For the bandwidth trials, the same phone viewed a changing chart at 4× zoom over a shaped Wi-Fi path. The values below include USB screenshot collection. First preview and sharpness are medians of three changes. The sharpness threshold required fine stripes to resolve in at least 16 of 18 regions. The 32 and 128 kbps paths added 300 ms round-trip delay and 2% loss per direction.

| Link | First visible change | Visible chart sharp | Sharp regions after five seconds offline | First new picture after service returned |
|---|---:|---:|---:|---:|
| 32 kbps | 1.02 s | 2.67 s | 18/18 | 2.92 s |
| 128 kbps | 0.66 s | 1.75 s | 18/18 | 2.47 s |
| 1 Mbps | 0.75 s | 1.14 s | 18/18 | 1.94 s |

In a separate run, three color changes each arrived within 1.07 s with jitter and loss bursts at 96 kbps, within 0.68 s with a 20 kbps uplink and within 0.71 s at 24 kbps. A 14-second outage preserved the displayed color. A fresh color appeared 3.53 s after Android Wi-Fi was switched back on. At 1 Mbps the single five-second outage recovery was slower than the previous run (0.84 s). These timings include screenshot sampling.

After these runs, the offline startup message was changed to “Host unavailable. Retrying…”. The shipping APK was installed on the OnePlus and started with the host stopped. It displayed the new message, retried automatically and showed the new desktop color when the host became available.
