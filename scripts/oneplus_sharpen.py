"""Measure resolved fine detail on a physical OnePlus through a two-way UDP bottleneck."""

import io
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import shutil
import socket
import statistics
import subprocess
import tempfile
import time

import numpy as np
from PIL import Image, ImageDraw, ImageFont


def publish_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, indent=2))
    for attempt in range(40):
        try:
            tmp.replace(path)
            return
        except PermissionError:
            if attempt == 39:
                raise
            time.sleep(0.015)


class ShapedLink:
    def __init__(self, root, phone, flags):
        self.lab = root / ".rill-test"
        wlan = phone.run("shell", "ip", "-4", "-o", "addr", "show", "wlan0")
        address = re.search(r"\binet ([\d.]+)/", wlan)
        if not address:
            raise RuntimeError("Connect the dedicated OnePlus to the test machine's Wi-Fi network")
        self.phone_ip = address[1]
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
            route.connect((self.phone_ip, 35991))
            self.host_ip = os.environ.get("RILL_LAB_HOST_IP", route.getsockname()[0])
        self.env = dict(RILL_LAB_HOST_IP=self.host_ip, RILL_LAB_PHONE_IP=self.phone_ip)
        self.seq = 0
        self.job = None
        for side in ("host", "phone"):
            (self.lab / f"shaper-{side}-port").unlink(missing_ok=True)
        (self.lab / "pan-counters.json").unlink(missing_ok=True)
        self.configure(1000, 0)
        self.job = subprocess.Popen(
            ["node", str(root / "scripts/oneplus-link.cjs")],
            cwd=root,
            env=dict(os.environ, **self.env),
            creationflags=flags,
        )
        try:
            self.await_config()
        except Exception:
            self.close()
            raise

    def configure(self, rate, seed, gate=False):
        # All rates are independent per direction; delay and jitter are one-way.
        down, up, delay, jitter, loss = {
            32: (32, 16, 150, 85, 0.03),
            128: (128, 48, 100, 55, 0.02),
            1000: (1000, 500, 20, 8, 0.005),
            8000: (8000, 8000, 5, 0, 0),
        }[rate]
        self.seq += 1
        self.profile = dict(
            id=self.seq,
            downlink=down * 1000,
            uplink=up * 1000,
            delay=delay,
            jitter=jitter,
            loss=loss,
            seed=seed + 1,
            gate=gate,
        )
        publish_json(self.lab / "pan-link.json", self.profile)
        if self.job:
            self.await_config()

    def stats(self):
        for _ in range(20):
            try:
                return json.loads((self.lab / "pan-counters.json").read_text())
            except (ValueError, OSError):
                time.sleep(0.015)
        raise RuntimeError("Missing UDP link counters")

    def await_config(self):
        for _ in range(50):
            if self.job.poll() is not None:
                raise RuntimeError("Test UDP sockets could not start")
            try:
                if self.stats()["id"] == self.seq:
                    return
            except RuntimeError:
                pass
            time.sleep(0.025)
        raise RuntimeError("UDP link did not switch profiles")

    def close(self):
        self.job.terminate()
        self.job.wait(timeout=8)


CENTER_LINES = {1920: "Build 8K3 ready", 2624: "Queue 6P9 open"}


def chart(read_center=False, dense=False):
    img = Image.new("RGB", (3840, 2160), "#202326")
    d = ImageDraw.Draw(img)
    font = ImageFont.truetype("C:/Windows/Fonts/consola.ttf", 15)
    for row in range(3, 14):
        for col in range(6, 27):
            x, y = col * 128 + 8, row * 128 + 8
            d.text((x, y), f"Row {row:02}  {col:02}", font=font, fill="#ced9da")
            d.text((x, y + 22), "Rill viewer", font=font, fill="#87baaf")
    if dense:
        for x, background, ink, accent in (
            (1920, "#20252b", "#dce4ed", "#9cc6de"),
            (2624, "#faf9f5", "#202932", "#355270"),
        ):
            d.rectangle((x - 235, 906, x + 235, 1246), fill=background)
            for i, text in enumerate(
                (
                    "def refresh(view, changed_tiles):",
                    "    if view.is_visible():",
                    "        queue.extend(changed_tiles)",
                    "    return view.last_update",
                    "Selected workspace           main",
                    "Remote preview           connected",
                    "Last capture            20:34:05",
                    "Render viewport           enabled",
                    "Local changes             pending",
                    "    await session.flush()",
                    "    save_checkpoint(view)",
                    "    request_next_frame()",
                )
            ):
                d.text(
                    (x - 202, 927 + i * 22),
                    text,
                    font=font,
                    fill=accent if i % 3 == 0 else ink,
                    anchor="lm",
                )
            d.text((x - 91, 1059), "State   ", font=font, fill=accent, anchor="rm")
            d.text((x + 91, 1059), "   0x1F", font=font, fill=ink, anchor="lm")
            d.rectangle((x - 76, 1047, x + 76, 1071), fill=background)
            d.text((x, 1059), CENTER_LINES[x], font=font, fill=ink, anchor="mm")
    for col in (14, 15, 16, 19, 20, 21):
        for row in (7, 8, 9):
            x, y = col * 128 + 64, row * 128 + 64
            for i in range(-42, 42, 3):
                d.rectangle(
                    (x + i, y - 13, x + i + 2, y + 13), fill="white" if (i + 42) % 6 == 0 else "black"
                )
    for x, color in [(1920, "#fc09e4"), (2624, "#08e9fd")]:
        d.rectangle((x - 21, 992, x + 21, 1034), fill=color)
    if read_center and not dense:
        for x, label in CENTER_LINES.items():
            d.rectangle((x - 76, 1043, x + 76, 1073), fill="#202326")
            d.text((x, 1059), label, font=font, fill="#e0e4e6", anchor="mm")
    return img


def read_line(crop):
    # Run this on the PC using just the offscreen fixture's cropped line.
    exe = shutil.which("tesseract") or str(
        Path(os.environ["ProgramFiles"]) / "Tesseract-OCR/tesseract.exe"
    )
    with tempfile.TemporaryDirectory() as temp:
        path = Path(temp) / "line.png"
        ink = (
            crop.convert("L")
            .point(lambda p: 255 - p)
            .resize((crop.width * 3, crop.height * 3), Image.Resampling.BICUBIC)
        )
        ink.save(path)
        result = subprocess.run(
            [exe, str(path), "stdout", "--psm", "7", "-l", "eng"],
            capture_output=True,
            text=True,
            check=True,
        )
    return " ".join(result.stdout.split())


def observe(phone, pose, bounds, release, timeout=40, read_center=False):
    left, top, right, bottom = bounds
    sx, sy = 4 * (right - left) / 3840, 4 * (bottom - top) / 2160
    cx, cy = (left + right) // 2, (top + bottom) // 2
    first = None
    best = 0
    samples = []
    expected = CENTER_LINES[2624 if pose == "pan" else 1920]
    worker = ThreadPoolExecutor(max_workers=1) if read_center else None
    lines = {}
    readable = None
    sharp = None
    while time.monotonic() - release < timeout:
        start = time.monotonic()
        shot = phone.run("exec-out", "screencap", "-p", binary=True)
        rgb = np.asarray(Image.open(io.BytesIO(shot)).convert("RGB")).astype(np.int16)
        sample = time.monotonic() - release
        samples.append(time.monotonic() - start)
        r, g, b = rgb[round(cy - 67 * sy)].T
        magenta = pose != "pan"
        line = np.flatnonzero((np.minimum(r, b) - g if magenta else np.minimum(g, b) - r) > 65)
        if len(line) < 16:
            continue
        marker = statistics.median(line.tolist())
        if abs(marker - cx) > (right - left) * 0.13:
            continue
        if first is None:
            first = sample
        anchor = 1920 if magenta else 2624
        if worker and readable is None:
            box = (
                round(marker - 74 * sx),
                round(cy - 36 * sy),
                round(marker + 74 * sx),
                round(cy - 8 * sy),
            )
            x0, y0, x1, y1 = box
            crop = Image.fromarray(rgb[y0:y1, x0:x1].astype(np.uint8))
            key = crop.tobytes()
            if key not in lines:
                lines[key] = (sample, worker.submit(read_line, crop))
            readable = next((t for t, f in lines.values() if f.done() and f.result() == expected), None)
        count = 0
        for col in ((14, 15, 16) if magenta else (19, 20, 21)):
            x = round(marker + (col * 128 + 64 - anchor) * sx)
            for row in (7, 8, 9):
                y = round(cy + (row * 128 + 64 - 1080) * sy)
                data = rgb[y - 4 : y + 5, x - 30 : x + 30, 1]
                # Fine three-source-pixel strokes must be individually distinguishable.
                delta = max(1, round(3 * sx))
                count += float(np.abs(data[:, delta:] - data[:, :-delta]).mean()) >= 65
        best = max(best, count)
        if count >= 8 and sharp is None:
            sharp = sample
        if sharp is not None and (not read_center or readable is not None):
            break
    if worker:
        worker.shutdown(wait=True)
        readable = next((t for t, f in lines.values() if f.result() == expected), None)
    result = dict(first=first, sharp=sharp, resolved=best, sample_s=statistics.median(samples))
    if read_center:
        result["line"] = expected
        result["readable"] = readable
        result["ocr_samples"] = [(round(t, 3), f.result()) for t, f in lines.values()]
    return result


def recovery(phone, link, trials, output, publish):
    fixture = chart()
    rotation = phone.run("shell", "wm", "user-rotation").strip().split()
    records = []
    try:
        phone.run("shell", "wm", "user-rotation", "lock", "0")
        for trial in range(trials):
            link.configure(1000, trial)
            phone.run("shell", "am", "force-stop", "app.rill.viewer")
            publish(fixture)
            phone.connect()
            phone.fit()
            bounds = tuple(map(int, re.findall(r"\d+", phone.find("Remote screen").get("bounds"))))
            plus = phone.center(phone.find("Zoom in"))
            time.sleep(2)
            # Upstream pings preserve the host lease while the viewer loses the return path.
            link.configure(128, trial, gate="down")
            time.sleep(4)
            phone.run("shell", "; ".join([f"input tap {plus[0]} {plus[1]}"] * 7))
            stats = link.stats()
            if not stats["down"]["gated"] or not stats["up"]["sent"]:
                raise RuntimeError("The one-way outage did not take effect")
            link.configure(128, trial)
            result = observe(phone, "zoom", bounds, time.monotonic(), timeout=18)
            result.update(
                trial=trial + 1, blocked_down=stats["down"]["gated"], sent_up=stats["up"]["sent"]
            )
            records.append(result)
            print("One-way outage recovery", result, flush=True)
            publish_json(output, records)
    finally:
        link.configure(1000, 0)
        phone.run("shell", "wm", "user-rotation", *rotation)
    if any(r["sharp"] is None for r in records):
        raise RuntimeError("Fresh detail did not arrive after a one-way outage")


def check_reading_edges(phone, link, output, publish, encoded, dense=False):
    fixture = chart(True)
    stations = {
        (1540, 540): "Task 4B7 open",
        (2300, 540): "Sync 6H2 ready",
        (1540, 1620): "Build 8K3 done",
        (2300, 1620): "Queue 9P4 idle",
    }
    draw = ImageDraw.Draw(fixture)
    font = ImageFont.truetype("C:/Windows/Fonts/consola.ttf", 15)
    if dense:
        for x, y in stations:
            draw.rectangle((x - 220, y - 150, x + 220, y + 160), fill="#202326")
            for row in range(14):
                line = f"{row+1:02}  queue({x+row}: {y+row*17})  state=loading  idle"
                color = ("#a6c6e0", "#b8bdca", "#dcd2ae")[row % 3]
                draw.text((x - 208, y - 140 + 22 * row), line, font=font, fill=color)
    for (x, y), label in stations.items():
        draw.rectangle((x - 65, y + 13, x + 65, y + 40), fill="#202326")
        draw.text((x, y + 27), label, font=font, fill="#e0e4e6", anchor="mm")
        for i in range(-36, 36, 3):
            draw.rectangle((x + i, y - 10, x + i + 2, y + 10), fill="white" if i % 6 == 0 else "black")
    rotation = phone.run("shell", "wm", "user-rotation").strip().split()
    try:
        phone.run("shell", "wm", "user-rotation", "lock", "0")
        phone.fit()
        l, t, r, b = map(int, re.findall(r"\d+", phone.find("Remote screen").get("bounds")))
        plus = phone.center(phone.find("Zoom in"))
        publish(fixture)
        link.configure(32, 177)
        time.sleep(3)
        encoded.clear()
        phone.run("shell", "; ".join([f"input tap {plus[0]} {plus[1]}"] * 7))
        release = time.monotonic()
        sx, sy = (r - l) * 4 / 3840, (b - t) * 4 / 2160
        arrivals = {}
        text_samples, readable = {point: {} for point in stations}, {}
        with ThreadPoolExecutor(max_workers=2) as worker:
            while time.monotonic() - release < 95:
                shot = phone.run("exec-out", "screencap", "-p", binary=True)
                elapsed = round(time.monotonic() - release, 3)
                gray = np.asarray(Image.open(io.BytesIO(shot)).convert("L"))
                for (x, y), expected in stations.items():
                    key = f"{x},{y}"
                    col = round((l + r) / 2 + (x - 1920) * sx)
                    row = round((t + b) / 2 + (y - 1080) * sy)
                    data = gray[row - 3 : row + 4, col - 30 : col + 30].astype(np.int16)
                    delta = max(1, round(3 * sx))
                    if float(np.abs(data[:, delta:] - data[:, :-delta]).mean()) >= 65:
                        arrivals.setdefault(key, elapsed)
                    if key in readable:
                        continue
                    # The screenshot can arrive while OCR is still processing a prior sample.
                    crops = text_samples[x, y]
                    match = next(
                        (
                            at
                            for at, task in crops.values()
                            if task.done() and task.result() == expected
                        ),
                        None,
                    )
                    if match is not None:
                        readable[key] = match
                        continue
                    crop = gray[row + round(14 * sy) : row + round(40 * sy), col - 68 : col + 68]
                    pixels = crop.tobytes()
                    if pixels not in crops:
                        crops[pixels] = (elapsed, worker.submit(read_line, Image.fromarray(crop)))
                if len(arrivals) == len(readable) == len(stations):
                    break
        for (x, y), crops in text_samples.items():
            expected = stations[x, y]
            match = next((at for at, task in crops.values() if task.result() == expected), None)
            if match is not None:
                readable[f"{x},{y}"] = match
        print("Peripheral text readable", readable, flush=True)
        print("Peripheral detail arrival", arrivals, flush=True)
        transfers = encoded.copy()
        publish_json(
            output,
            dict(
                seconds=arrivals,
                readable=readable,
                profile=link.profile,
                text_chart="dense" if dense else "sparse",
                intermediate_updates=sum(
                    event.get("samples", 0) < event.get("target", 0) for event in transfers
                ),
                samples={
                    f"{x},{y}": [(at, task.result()) for at, task in crops.values()]
                    for (x, y), crops in text_samples.items()
                },
            ),
        )
        if len(arrivals) != len(stations) or len(readable) != len(stations):
            for x, y in stations:
                if f"{x},{y}" in readable:
                    continue
                col = round((l + r) / 2 + (x - 1920) * sx)
                row = round((t + b) / 2 + (y - 1080) * sy)
                crop = gray[row + round(14 * sy) : row + round(40 * sy), col - 68 : col + 68]
                Image.fromarray(crop).save(output.with_name(f"{output.stem}-{x}-{y}.png"))
            raise RuntimeError("A peripheral target did not resolve within the observation window")
    finally:
        link.configure(1000, 0)
        phone.run("shell", "wm", "user-rotation", *rotation)


def benchmark(
    phone,
    link,
    rates,
    trials,
    output,
    publish,
    reports,
    encoded,
    reading_updates,
    viewport_updates,
    resume,
    read_center=False,
    dense=False,
):
    fixture = chart(read_center, dense)
    rotation = phone.run("shell", "wm", "user-rotation").strip().split()
    data = json.loads(output.read_text()) if resume and output.exists() else []
    chart_name = ("dense" if dense else "sparse") if read_center else None
    for record in data:
        previous_chart = record.get("text_chart")
        if previous_chart is None and "readable" in record["results"]["zoom"]:
            previous_chart = "sparse"
        if previous_chart != chart_name:
            raise ValueError("Choose a separate results file for each type of test chart")
    done = {(record["trial"], record["rate"]) for record in data}
    try:
        phone.run("shell", "wm", "user-rotation", "lock", "0")
        phone.fit()
        bounds = tuple(map(int, re.findall(r"\d+", phone.find("Remote screen").get("bounds"))))
        l, t, r, b = bounds
        cx, cy = (l + r) // 2, (t + b) // 2
        # Prove media can't bypass the bottleneck. Signaling and screenshot collection stay on USB.
        red, green = (134, 45, 65), (29, 145, 74)

        def card(color):
            publish(Image.new("RGB", fixture.size, color))

        def await_card(color):
            for _ in range(35):
                if phone.sees((cx, cy), color):
                    return
            raise RuntimeError("The test color did not reach the handset")

        card(red)
        await_card(red)
        link.configure(1000, 0, gate=True)
        card(green)
        time.sleep(1.5)
        if not phone.sees((cx, cy), red) or link.stats()["down"]["gated"] == 0:
            raise RuntimeError("Blocking UDP did not freeze the viewer on the old color")
        link.configure(1000, 0)
        await_card(green)
        print("UDP gate verified on the OnePlus", flush=True)
        for trial in range(trials):
            for rate in rates:
                if (trial + 1, rate) in done:
                    continue
                link.configure(1000, trial)
                try:
                    phone.disconnect()
                except RuntimeError:
                    phone.run("shell", "am", "force-stop", "app.rill.viewer")
                publish(fixture)
                phone.connect()
                phone.fit()
                plus = phone.center(phone.find("Zoom in"))
                link.configure(rate, 177 + trial)
                time.sleep(3)
                before = link.stats()
                results = {}
                width = r - l
                travel = round(704 * 4 * width / 3840)

                def gesture(pose):
                    if pose == "zoom":
                        action = "; ".join([f"input tap {plus[0]} {plus[1]}"] * 7)
                    else:
                        sign = 1 if pose == "pan" else -1
                        a = cx + sign * (travel // 2)
                        action = f"input swipe {a} {cy} {a-sign*travel} {cy} 350"
                    start = time.monotonic()
                    phone.run("shell", action)
                    release = time.monotonic()
                    return start, release

                for pose in ("zoom", "pan", "return"):
                    reading_updates.clear()
                    viewport_updates.clear()
                    start, release = gesture(pose)
                    results[pose] = observe(phone, pose, bounds, release, read_center=read_center)
                    results[pose]["input_s"] = release - start
                    results[pose]["host_view"] = reports[-1] if reports else None
                    results[pose]["host_tile"] = encoded[-1] if encoded else None
                    if read_center:
                        for name, events in [
                            ("host_reading_updates", reading_updates),
                            ("host_viewport_updates", viewport_updates),
                        ]:
                            updates = [dict(event) for event in events.copy()]
                            for event in updates:
                                event["after_release_s"] = round(event.pop("at") - release, 3)
                            results[pose][name] = updates
                    if results[pose]["sharp"] is None or (
                        read_center and results[pose]["readable"] is None
                    ):
                        print(
                            "Timed-out viewport and last encoded tile:",
                            results[pose]["host_view"],
                            results[pose]["host_tile"],
                            flush=True,
                        )
                        (link.lab / f"sharpen-{rate}-{trial+1}-{pose}.png").write_bytes(
                            phone.run("exec-out", "screencap", "-p", binary=True)
                        )
                    print(
                        rate,
                        trial + 1,
                        pose,
                        {k: v for k, v in results[pose].items() if not k.startswith("host_")},
                        flush=True,
                    )
                after = link.stats()
                counters = {
                    d: {
                        k: after[d][k] - before[d][k]
                        for k in ("packets", "sent", "loss", "overflow", "bytes")
                    }
                    for d in ("down", "up")
                }
                if any(counters[d]["sent"] == 0 for d in counters):
                    raise RuntimeError("No measured encrypted traffic in one direction")
                record = dict(
                    rate=rate, trial=trial + 1, profile=link.profile, counters=counters, results=results
                )
                if read_center:
                    record["text_chart"] = chart_name
                if (
                    trial == trials - 1
                    and rate == min(rates)
                    and all(v["sharp"] is not None for v in results.values())
                ):
                    # Both destinations are now cached. Repeat the pan without a single media packet.
                    link.configure(rate, 177 + trial, gate=True)
                    try:
                        _, release = gesture("pan")
                        record["offline_pan"] = observe(phone, "pan", bounds, release, timeout=2)
                        drops = link.stats()
                        record["offline_dropped"] = drops["up"]["gated"] + drops["down"]["gated"]
                        if not record["offline_dropped"] or record["offline_pan"]["sharp"] is None:
                            raise RuntimeError(
                                f"Cached pan during complete packet loss failed: {record['offline_pan']}"
                            )
                        print("Pan with UDP blocked", record["offline_pan"], flush=True)
                    finally:
                        link.configure(1000, trial)
                data.append(record)
                publish_json(output, data)
    finally:
        link.configure(1000, 0)
        phone.run("shell", "wm", "user-rotation", *rotation)
