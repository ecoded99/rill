"""Measure physical display updates from the runner-owned synthetic host."""

from collections import deque
import io
import subprocess
import threading
import time

import numpy as np
from PIL import Image, ImageDraw

from oneplus_sharpen import publish_json


SOURCE = (1920, 1080)
MARKERS = ((220, 64, 37), (65, 90, 225), (225, 173, 25), (156, 63, 192))


def fixture(marker):
    width, height = SOURCE
    image = Image.new("RGB", SOURCE, (36, 38, 44))
    draw = ImageDraw.Draw(image)
    draw.rectangle((0, 0, width - 1, height - 1), outline=(26, 198, 177), width=32)
    for x in range(60, width - 60, 12):
        draw.rectangle((x, 410, x + 5, 595), fill=(224, 224, 224))
    draw.rectangle((750, 715, 1170, 905), fill=MARKERS[marker])
    return image


def inspect(image):
    pixels = np.asarray(image.convert("RGB"), dtype=np.int16)
    r, g, b = pixels.transpose(2, 0, 1)
    border = (g - r > 70) & (b - r > 55) & (abs(g - b) < 55)
    rows = np.flatnonzero(border.sum(axis=1) > image.width / 6)
    cols = np.flatnonzero(border.sum(axis=0) > 4)
    if not len(rows) or not len(cols):
        return None
    left, right = int(cols[0]), int(cols[-1]) + 1
    top, bottom = int(rows[0]), int(rows[-1]) + 1
    width, height = right - left, bottom - top
    if width < 200 or not 1.59 < width / height < 1.98:
        return None
    y, x = top + int(.75 * height), left + width // 2
    color = pixels[y-4:y+5, x-4:x+5].mean(axis=(0, 1))
    colors = np.asarray(MARKERS) / np.sum(MARKERS, axis=1)[:, None]
    distance = abs(colors - color / max(color.sum(), 1)).sum(axis=1)
    marker = int(distance.argmin())
    if distance[marker] > .22:
        return None
    row = r[top + int(.44 * height):top + int(.48 * height), left:right].mean(axis=0)
    samples = np.interp(np.arange(SOURCE[0]), (np.arange(width) + .5) * SOURCE[0] / width, row)
    # Measure the stripe frequency independently of its phase. Short windows
    # tolerate a small error in the detected display edges after scaling.
    segments = samples[120:1800].reshape(-1, 120)
    carrier = np.exp(-2j * np.pi * np.arange(120) / 12)
    modulation = float(np.median(abs(segments @ carrier) * (2 / 120)))
    return dict(marker=marker, visible_pixels=[width, height], stripe_amplitude=round(modulation, 1))


def until(find, seconds, label):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if (value := find()) is not None:
            return value
        time.sleep(.075)
    raise RuntimeError(f"Timed out waiting for {label}")


def run(phone, invitation, link, events, publish, output, trials, package, fit_transition=False):
    records = []
    images = [fixture(index) for index in range(len(MARKERS))]
    rotation = phone.run("shell", "wm", "user-rotation").strip().split()
    phone.run("shell", "wm", "user-rotation", "lock", "0")
    try:
        for index in range(trials):
            phone.run("shell", "am", "force-stop", package)
            link.configure(8000, 177 + index)
            publish(images[0])
            samples = deque(maxlen=160)
            stopping = threading.Event()

            def sample_screen():
                while not stopping.is_set():
                    start = time.monotonic()
                    try:
                        raw = phone.run("exec-out", "screencap", "-p", binary=True)
                        end = time.monotonic()
                        with Image.open(io.BytesIO(raw)) as image:
                            data = inspect(image)
                        samples.append((start, end, data))
                    except (subprocess.SubprocessError, OSError):
                        if stopping.wait(.2):
                            return

            def matching_picture(marker, start, end=float("inf"), minimum_contrast=0):
                lower = start
                for began, ended, data in samples.copy():
                    if ended < start:
                        continue
                    if data and data["marker"] == marker and data["stripe_amplitude"] >= minimum_contrast:
                        if began >= start and ended <= end:
                            return dict(data, lower_ms=round(1000 * (lower - start)),
                                        upper_ms=round(1000 * (ended - start)),
                                        screencap_ms=round(1000 * (ended - began)))
                    else:
                        lower = max(lower, began)
                return None

            def picture(marker, start):
                return until(lambda: matching_picture(marker, start), 18, f"visible fixture marker {marker}")

            def event(kind, after, matches=lambda _: True):
                return next((item for item in events.copy()
                             if item["kind"] == kind and item["at"] >= after and matches(item)), None)

            def traffic():
                value = link.stats()
                if not all(value[direction]["sent"] for direction in ("up", "down")):
                    raise RuntimeError("The benchmark did not traverse both shaped UDP directions")
                return {direction: value[direction]["sent"] for direction in ("up", "down")}

            sampler = threading.Thread(target=sample_screen, daemon=True)
            sampler.start()
            try:
                opened = time.monotonic()
                phone.connect(invitation, wait_for_picture=False)
                activation = until(lambda: event("activation", opened), 20, "host receipt of activation")["at"]
                print(f"OnePlus trial {index + 1} activated", flush=True)
                first = picture(0, activation)
                status = until(lambda: event("status", activation), 5, "initial stream mode")
                first["mode"] = "video" if status["video"] else "patches"
                if status["video"]:
                    submitted = until(lambda: event("video submitted", activation), 5, "video input dimensions")
                    first["submitted_pixels"] = [submitted["width"], submitted["height"]]
                record = dict(trial=index + 1, role=phone.test_role, startup=first, rates=[])
                record["rates"].append(dict(profile=link.profile.copy(), forwarded=traffic()))
                records.append(record)
                publish_json(output, records)
                print("OnePlus startup", first, flush=True)
                if fit_transition:
                    assert_fit_transition(first, activation, samples, event, record)
                    publish_json(output, records)
                    print("OnePlus fit handoff", record["fit_handoff"], flush=True)
                    continue
                for rate, marker in ((128, 1), (32, 2), (1000, 3)):
                    changed = time.monotonic()
                    link.configure(rate, 181 + index)
                    acknowledged = time.monotonic()
                    entry = dict(profile=link.profile.copy(),
                                 shaper_ack_ms=round(1000 * (acknowledged - changed)))
                    record["rates"].append(entry)
                    if rate == 1000:
                        deadline, after = changed + 60, acknowledged
                        entry["video_attempts"] = []
                        while True:
                            video = until(lambda: event("status", after, lambda e: e["video"] == 1),
                                          deadline - time.monotonic(), "video mode at 1 Mbps")
                            attempt = dict(video_status_ms=round(1000 * (video["at"] - changed)))
                            entry["video_attempts"].append(attempt)
                            stimulus = time.monotonic()
                            publish(images[marker])

                            def video_picture():
                                patches = event("status", video["at"], lambda e: e["video"] == 0)
                                end = patches["at"] if patches else float("inf")
                                visible = matching_picture(marker, stimulus, end, minimum_contrast=20)
                                return (visible, patches) if visible or patches else None

                            visible, patches = until(video_picture, deadline - time.monotonic(), "fresh visible video")
                            if visible:
                                entry["fixture_to_visible"] = visible
                                entry["visible_video_upper_ms"] = round(1000 * (stimulus - changed)) + visible["upper_ms"]
                                break
                            after = patches["at"]
                            attempt["returned_to_patches_ms"] = round(1000 * (after - changed))
                            marker = 2 if marker == 3 else 3
                            publish_json(output, records)
                    else:
                        stimulus = time.monotonic()
                        publish(images[marker])
                        entry["fixture_to_visible"] = picture(marker, stimulus)
                        ceiling = 175_000 if rate == 128 else 55_000
                        status = until(lambda: event("status", acknowledged,
                                       lambda e: e["video"] == 0 and e["bitrate"] <= ceiling),
                                       35, f"patch mode and rate estimate at {rate} kbps")
                        entry["patch_estimate_ms"] = round(1000 * (status["at"] - changed))
                        entry["estimate_bps"] = status["bitrate"]
                        patch_marker = 0 if rate == 128 else 1
                        patch_stimulus = time.monotonic()
                        publish(images[patch_marker])
                        entry["patch_fixture_to_visible"] = picture(patch_marker, patch_stimulus)
                    entry["forwarded"] = traffic()
                    entry["activations"] = sum(e["kind"] == "activation" and e["at"] >= opened for e in events.copy())
                    if entry["activations"] != 1:
                        raise RuntimeError("The route reactivated during the same-session benchmark")
                    print("OnePlus shaped phase", entry, flush=True)
                    publish_json(output, records)
            except RuntimeError:
                print("OnePlus observations", {
                    "host": [(item["kind"], item.get("video"), item.get("bitrate")) for item in events.copy()][-12:],
                    "captures": len(samples), "fixture_matches": sum(data is not None for _, _, data in samples.copy()),
                }, flush=True)
                raise
            finally:
                stopping.set()
                sampler.join(timeout=32)
    finally:
        phone.run("shell", "wm", "user-rotation", *rotation)


def assert_fit_transition(first, activation, samples, event, record):
    if first["mode"] != "video" or first["stripe_amplitude"] < 30:
        raise RuntimeError("Fit handoff requires a sharp first video picture")
    hold = until(lambda: event("status", activation, lambda e: e.get("hold") == 1), 8, "fit handoff starts")
    released = until(lambda: event("status", hold["at"], lambda e: e.get("hold") == 0), 8, "fit handoff ends")
    if released["generation"] != hold["generation"] or released["video"]:
        raise RuntimeError("Fit handoff did not complete in the staged patch generation")
    settled = until(lambda: next((item for item in samples.copy() if item[0] >= released["at"] + .5), None),
                    5, "capture after handoff")
    observed = [(began, data) for began, ended, data in samples.copy()
                if ended > activation + (first["upper_ms"] + 1) / 1000 and began <= settled[0]]
    during = sum(hold["at"] <= began < released["at"] for began, _ in observed)
    if not during or not observed:
        raise RuntimeError("No captures sampled the fit handoff")
    minimum = min(data["stripe_amplitude"] if data and data["marker"] == 0 else 0 for _, data in observed)
    record["fit_handoff"] = dict(start_ms=round(1000 * (hold["at"] - activation)),
                                 reveal_ms=round(1000 * (released["at"] - activation)),
                                 captures_during=during, minimum_stripe_amplitude=minimum)
    if minimum < first["stripe_amplitude"] * .85:
        raise RuntimeError(f"Visible stripe contrast dropped during the fit handoff: {record['fit_handoff']}")
