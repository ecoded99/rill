"""Run Rill's Android viewer checks on the dedicated OnePlus with synthetic fixtures."""

import argparse
import base64
from collections import deque
from concurrent.futures import ThreadPoolExecutor
import io
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
import xml.etree.ElementTree as ET
import zipfile

from PIL import Image, ImageDraw
from oneplus_device import select_device

ROOT = Path(__file__).resolve().parents[1]
PACKAGE = "app.rill.viewer"


# Only the --synthetic test host reads this file. It never captures a Windows display.
FRAME_PATH = ROOT / ".rill-test" / "oneplus-frame.webp"
DESKTOP = (3840, 2160)
ANIMATION = (1920, 1080)
HOST_FLAGS = subprocess.CREATE_NO_WINDOW | subprocess.BELOW_NORMAL_PRIORITY_CLASS


def publish(image):
    FRAME_PATH.parent.mkdir(exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=FRAME_PATH.parent, suffix=".webp", delete=False) as tmp:
        name = Path(tmp.name)
    try:
        image.save(name, "WEBP", lossless=True, method=0)
        for attempt in range(20):
            try:
                name.replace(FRAME_PATH)
                break
            except PermissionError:
                if attempt == 19:
                    raise
                time.sleep(0.01)
    finally:
        name.unlink(missing_ok=True)


def card_image(color):
    publish(Image.new("RGB", DESKTOP, color))


def marker_image(fraction, radius):
    img = Image.new("RGB", DESKTOP, "#161616")
    x, y = round(DESKTOP[0] * fraction), round(DESKTOP[1] * 0.72)
    ImageDraw.Draw(img).rectangle((x - radius, y - radius, x + radius, y + radius), fill="#ff00ee")
    publish(img)


class Phone:
    def __init__(self):
        self.adb, self.serial = select_device()
        self.test_host = None
        self.test_role = None

    def run(self, *args, binary=False):
        return subprocess.check_output(
            [self.adb, "-s", self.serial, *args],
            timeout=30,
            text=not binary,
            encoding=None if binary else "utf-8",
        )

    def ui(self):
        path = "/data/local/tmp/rill-oneplus-ui.xml"
        for _ in range(3):
            result = self.run("shell", "uiautomator", "dump", path)
            if path in result:
                return ET.fromstring(self.run("shell", "cat", path))
        raise RuntimeError("Android could not produce a fresh UI hierarchy")

    def find(self, label):
        return next(
            (item for item in self.ui().iter("node") if label in (item.get("text"), item.get("content-desc"))),
            None,
        )

    def center(self, item):
        x, y, r, b = map(int, re.findall(r"\d+", item.get("bounds")))
        return (x + r) // 2, (y + b) // 2

    def tap(self, label):
        item = self.find(label)
        if item is None:
            raise RuntimeError(f"Missing Android control {label}")
        self.run("shell", "input", "tap", *map(str, self.center(item)))

    def controls(self):
        if self.find("Hide viewer controls") is None:
            self.tap("Desktop viewer")
            wait(lambda: self.find("Hide viewer controls") is not None, 8, "viewer controls ready")

    def fit(self):
        self.controls()
        fit = self.find("Fit")
        if fit is None:
            self.tap("Session options")
            self.tap("Fit")
        else:
            self.run("shell", "input", "tap", *map(str, self.center(fit)))

    def disconnect(self):
        if not self.active_fixture():
            return
        self.controls()
        self.tap("Session options")
        self.tap("Disconnect")

    def launch(self):
        self.run("shell", "am", "start", "-W", "-n", PACKAGE + "/.MainActivity")

    def identify_fixture(self, invitation):
        data = json.loads(base64.urlsafe_b64decode(invitation.split(".")[1] + "==="))
        self.test_host, self.test_role = data["host"], data["role"]

    def active_fixture(self, ui=None):
        if self.test_host is None:
            return False
        nodes = (self.ui() if ui is None else ui).iter("node")
        return any(n.get("package") == PACKAGE and n.get("resource-id") == "viewer-" + self.test_host for n in nodes)

    def check_open_viewer(self, ui):
        viewer = any(n.get("package") == PACKAGE and n.get("content-desc") == "Desktop viewer" for n in ui.iter("node"))
        if viewer and not self.active_fixture(ui):
            raise RuntimeError("Disconnect the other viewer session before running the synthetic fixture")

    def saved_fixture(self, ui):
        for _ in range(24):
            nodes = [n for n in ui.iter("node") if n.get("package") == PACKAGE]
            target = next((n for n in nodes if n.get("resource-id") == "connect-" + self.test_host), None)
            if target is not None:
                return target
            if any(n.get("text") == "Add a device" for n in nodes):
                return None
            page = next((n for n in nodes if n.get("scrollable") == "true"), None)
            if page is None:
                break
            left, top, right, bottom = map(int, re.findall(r"\d+", page.get("bounds")))
            x, height = (left + right) // 2, bottom - top
            self.run("shell", "input", "swipe", str(x), str(top + height * 4 // 5),
                     str(x), str(top + height // 5), "350")
            ui = self.ui()
        raise RuntimeError("Could not locate the synthetic fixture or the Add a device control")

    def connect(self, invitation=None, wait_for_picture=True):
        if invitation:
            self.identify_fixture(invitation)
        if self.test_host is None:
            raise RuntimeError("The OnePlus runner needs a verified synthetic host identity")
        for _ in range(2):
            self.launch()
            ui = self.ui()
            labels = {
                n.get("text") or n.get("content-desc") for n in ui.iter("node") if n.get("package") == PACKAGE
            }
            if labels.intersection({"Desktop viewer", "Devices", "Add a device"}):
                break
            time.sleep(1)
        else:
            raise RuntimeError("The Rill activity did not open on the OnePlus")
        if "Desktop viewer" in labels:
            self.check_open_viewer(ui)
            if wait_for_picture and "Remote screen" not in labels:
                wait(lambda: self.find("Remote screen") is not None, 25, "existing session resumes")
            return
        saved = self.saved_fixture(ui)
        if saved is not None:
            self.run("shell", "input", "tap", *map(str, self.center(saved)))
        elif invitation:
            self.tap("Add a device")
            editor = [n for n in self.ui().iter("node") if n.get("class") == "android.widget.EditText"][-1]
            self.run("shell", "input", "tap", *map(str, self.center(editor)))
            for start in range(0, len(invitation), 24):
                self.run("shell", "input", "text", invitation[start : start + 24])
            if "mInputShown=true" in self.run("shell", "dumpsys", "input_method"):
                self.run("shell", "input", "keyevent", "4")
            self.tap("Pair device")
        else:
            raise RuntimeError("No saved OnePlus test pairing")
        if wait_for_picture:
            wait(lambda: self.find("Remote screen") is not None, 25, "fresh connection")
            if not self.active_fixture():
                raise RuntimeError("The connected viewer does not match the synthetic fixture")

    def sees(self, point, color):
        raw = self.run("exec-out", "screencap", "-p", binary=True)
        with Image.open(io.BytesIO(raw)) as image:
            pixel = image.convert("RGB").getpixel(point)
        # OxygenOS can composite a neutral dimming layer over the entire screenshot in dark mode.
        # Match the fixture hue while allowing that uniform attenuation.
        gain = min(1.05, max(.75, sum(a*b for a, b in zip(pixel, color)) / max(1, sum(b*b for b in color))))
        return max(abs(a - gain*b) for a, b in zip(pixel, color)) <= 16


def wait(condition, seconds, label):
    start = time.monotonic()
    while time.monotonic() - start < seconds:
        if condition():
            elapsed = time.monotonic() - start
            print(f"{label}: {elapsed:.2f} s", flush=True)
            return
        time.sleep(0.10)
    raise RuntimeError(f"Timed out waiting for {label}")


def viewport_check(phone, reports, encoded):
    card_image("#254a7d")
    phone.fit()
    l, t, r, b = map(int, re.findall(r"\d+", phone.find("Remote screen").get("bounds")))
    plus = phone.center(phone.find("Zoom in"))
    try:
        total_taps = 0
        for taps in (0, 1, 2, 4):
            if taps:
                phone.run("shell", "; ".join([f"input tap {plus[0]} {plus[1]}"] * taps))
            total_taps += taps
            zoom = min(4, 1.25**total_taps)
            width, height = round((r - l) * zoom), round((b - t) * zoom)

            def matching_report():
                if not reports:
                    return None
                event = reports[-1]
                if (event["source_width"], event["source_height"]) != DESKTOP:
                    return None
                return (
                    event
                    if abs(event["render_width"] - width) <= 1 and abs(event["render_height"] - height) <= 1
                    else None
                )

            wait(matching_report, 12, f"physical viewport at {zoom:.2f}x")
            report = matching_report()
            target = min(
                128,
                *(
                    128 * report[key] // extent
                    for key, extent in zip(("render_width", "render_height"), DESKTOP)
                ),
            )
            if report["samples_per_cell"] != target:
                raise RuntimeError(f"Unexpected tile sampling at {zoom:.2f}x: {report}")

            def encoded_at_target():
                return next(
                    (
                        e
                        for e in reversed(encoded.copy())
                        if e["render_width"] == report["render_width"]
                        and e["render_height"] == report["render_height"]
                        and e["encoded_width"] == math.ceil(e["tile_width"] * target / 128)
                        and e["encoded_height"] == math.ceil(e["tile_height"] * target / 128)
                    ),
                    None,
                )

            wait(encoded_at_target, 15, "encoded pixels at viewer density")
            print(
                f"{zoom:.2f}x desktop {report['render_width']} x {report['render_height']} px, "
                f"{target} samples per 128 source pixels",
                flush=True,
            )
    finally:
        phone.fit()


def lifecycle(phone, reports=None):
    rotation = phone.run("shell", "wm", "user-rotation").strip().split()
    rotated = False

    def card(color, label):
        card_image(color)
        wait(lambda: phone.find("Remote screen") is not None, 18, "viewport for " + label)
        item = phone.find("Remote screen")
        left, top, right, bottom = map(int, re.findall(r"\d+", item.get("bounds")))
        if reports is not None:
            wait(
                lambda: reports
                and abs(reports[-1]["render_width"] - (right - left)) <= 1
                and abs(reports[-1]["render_height"] - (bottom - top)) <= 1,
                10,
                f"{label} fit {right-left} x {bottom-top} px",
            )
        point = int(left + 0.18 * (right - left)), (top + bottom) // 2
        wait(lambda: phone.sees(point, color), 12, label)

    try:
        phone.fit()
        card((38, 122, 68), "first card")
        phone.tap("Hide viewer controls")
        wait(lambda: phone.find("Hide viewer controls") is None, 8, "bar hidden")
        for value in ("0", "1"):
            phone.run("shell", "wm", "user-rotation", "lock", value)
            rotated = True
            time.sleep(0.9)
            with Image.open(io.BytesIO(phone.run("exec-out", "screencap", "-p", binary=True))) as image:
                w, h = image.size
            if (w > h) != (value == "1"):
                raise RuntimeError("Requested screen orientation did not take effect")
            fit_width = min(w, round(h * DESKTOP[0] / DESKTOP[1]))
            fit_height = min(h, round(w * DESKTOP[1] / DESKTOP[0]))
            expected = ((w-fit_width)//2, (h-fit_height)//2, (w+fit_width)//2, (h+fit_height)//2)

            def full_fit():
                screen = phone.find("Remote screen")
                if screen is None:
                    return False
                actual = tuple(map(int, re.findall(r"\d+", screen.get("bounds"))))
                return all(abs(a-b) <= 1 for a, b in zip(actual, expected))

            wait(full_fit, 12, f"edge-to-edge fit {fit_width} x {fit_height} on {w} x {h}")
            color = (122, 55, 51) if value == "1" else (27, 95, 148)
            card(color, "fresh rotated image")
            phone.run("shell", "input", "tap", str(w//2), str(h//2))
            wait(lambda: phone.find("Fit") is not None, 8, "tap reveals toolbar")
            tree = phone.ui()
            def bounds(description):
                node = next(n for n in tree.iter("node") if n.get("content-desc") == description)
                return tuple(map(int, re.findall(r"\d+", node.get("bounds"))))
            x0, y0, x1, y1 = bounds("Desktop viewer")
            _, bar_top, _, bar_bottom = bounds("Hide viewer controls")
            # UIAutomator clips its whole tree at the reserved gesture inset even
            # in immersive mode. Use physical screenshot pixels for the outer edges.
            root_bounds = next(n for n in tree.iter("node") if n.get("package") == PACKAGE).get("bounds")
            root_right = tuple(map(int, re.findall(r"\d+", root_bounds)))[2]
            if x0 != 0 or x1 != root_right or not (
                (y0 == 0 and y1 <= bar_top) if value == "0" else (y0 >= bar_bottom and y1 == h)
            ):
                raise RuntimeError(f"Toolbar overlaps or wastes the desktop area: {w}x{h}, {(x0,y0,x1,y1)}")
            docked_fit = (min(w, round((y1-y0)*16/9)), min(y1-y0, round(w*9/16)))
            sx, sy, ex, ey = bounds("Remote screen")
            if max(abs(ex-sx-docked_fit[0]), abs(ey-sy-docked_fit[1]), abs((ex+sx)/2-w/2)) > 1:
                raise RuntimeError("Fit does not use all the space available above or below the bar")
            print(f"Docked bar {('bottom' if value == '0' else 'top')}, desktop {ex-sx} x {ey-sy}", flush=True)
            phone.tap("Fill")
            wait(lambda: phone.sees((10, y1-(y1-y0)//10), color) and phone.sees((w-11, y0+(y1-y0)//10), color),
                 10, "Fill reaches both outer corners")
            phone.run("shell", "input", "keyevent", "KEYCODE_BACK")
            wait(lambda: phone.find("Hide viewer controls") is None, 8, "Back hides the bar")
            wait(lambda: phone.sees((w//25, 9*h//10), color) and phone.sees((24*w//25, h//10), color),
                 10, "Fill expands into the space freed by the bar")
            # A double tap resets the enlarged desktop; the next zooms about that point.
            double_tap = f"input tap {w//2} {h//2}; sleep 0.09; input tap {w//2} {h//2}"
            phone.run("shell", double_tap)
            wait(full_fit, 8, "double tap restores Fit")
            phone.run("shell", double_tap)
            if reports is not None:
                wait(lambda: reports and abs(reports[-1]["render_width"] - 2*fit_width) <= 2,
                     8, "double tap zooms in")
            phone.fit()
            phone.tap("Hide viewer controls")
        phone.run("shell", "wm", "user-rotation", "lock", "0")
        time.sleep(.9)
        phone.run("shell", "input", "keyevent", "KEYCODE_HOME")
        card_image("#774e23")
        time.sleep(2)
        phone.connect()
        card((119, 78, 35), "foreground after Home")
        phone.disconnect()
        phone.tap("Add a device")
        if phone.find("Scan QR code") is None or phone.find("Pairing code") is None:
            raise RuntimeError("Pairing screen did not expose both connection methods")
        phone.tap("Back to devices")
        phone.connect()
        card((24, 115, 122), "disconnect and reconnect")
        phone.run("shell", "am", "force-stop", PACKAGE)
        phone.connect()
        card((121, 40, 112), "process restart and saved pairing")
    finally:
        if rotated:
            phone.run("shell", "wm", "user-rotation", *rotation)


def pan_checks(phone):
    phone.fit()
    item = phone.find("Remote screen")
    left, top, right, bottom = map(int, re.findall(r"\d+", item.get("bounds")))
    center_x, center_y = (left + right) // 2, (top + bottom) // 2
    marker_image(.5, 12)

    def marker():
        raw = phone.run("exec-out", "screencap", "-p", binary=True)
        with Image.open(io.BytesIO(raw)) as image:
            row = center_y + round(0.22 * 4 * (bottom - top))
            line = image.convert("RGB").crop((left, row, right, row + 1))
            points = [x for x, (r, g, b) in enumerate(line.getdata()) if r - g > 65 and b - g > 65]
            return (points[0] + points[-1]) / 2 if len(points) >= 4 else None

    plus = phone.center(phone.find("Zoom in"))
    try:
        phone.run("shell", "; ".join([f"input tap {plus[0]} {plus[1]}"] * 7))
        wait(lambda: marker() is not None, 12, "zoomed marker")
        failures = []
        for label, y, delta in [("center", center_y, 190), ("enlarged edge", top - 60, -190)]:
            initial = marker()
            phone.run("shell", "input", "swipe", str(center_x), str(y), str(center_x + delta), str(y), "650")
            end = marker()
            travel = end - initial if initial is not None and end is not None else 0
            print(f"{label} pan: finger {delta} px, image {travel:.1f} px", flush=True)
            # Once recognized, the drag includes movement inside Android's touch slop.
            if abs(travel - delta) > 8:
                failures.append(label)
        if failures:
            raise RuntimeError("Pan distance outside tolerance: " + ", ".join(failures))
        phone.fit()
        marker_image(.62, 18)
        phone.run("shell", "; ".join([f"input tap {plus[0]} {plus[1]}"] * 2))
        px = round(center_x + 0.12 * 1.25**2 * (right - left))
        py = round(center_y + 0.22 * 1.25**2 * (bottom - top))

        def extent():
            with Image.open(io.BytesIO(phone.run("exec-out", "screencap", "-p", binary=True))) as img:
                crop = img.convert("RGB").crop((px - 180, py - 120, px + 180, py + 120))
                mask = Image.new("L", crop.size)
                mask.putdata([255 if r - g > 65 and b - g > 65 else 0 for r, g, b in crop.getdata()])
                return mask.getbbox()

        wait(lambda: extent() is not None, 12, "off-center pinch target")
        before = extent()
        pinch(phone, px, py)
        after = extent()
        if not after:
            raise RuntimeError("Pinch moved its target out of the measurement area")
        drift = max(abs((after[i] + after[i + 2] - before[i] - before[i + 2]) / 2) for i in (0, 1))
        growth = (after[2] - after[0]) / (before[2] - before[0])
        print(
            f"Off-center pinch: {drift:.1f} px midpoint drift, marker width {before[2]-before[0]} to {after[2]-after[0]} px ({growth:.1f}x)",
            flush=True,
        )
        if growth < 1.5 or drift > 12:
            raise RuntimeError("Two-finger zoom did not stay anchored")
        motions = []
        for _ in range(5):
            for dx in (140, -140):
                motions.append(f"input swipe {center_x} {center_y} {center_x+dx} {center_y} 350")
        for trial in range(3):
            phone.run("shell", "dumpsys", "gfxinfo", PACKAGE, "reset")
            phone.run("shell", "; ".join(motions))
            stats = phone.run("shell", "dumpsys", "gfxinfo", PACKAGE)
            timing = [
                line.strip()
                for line in stats.splitlines()
                if line.strip().startswith(
                    (
                        "Total frames rendered:",
                        "Janky frames:",
                        "50th percentile:",
                        "95th percentile:",
                        "99th percentile:",
                    )
                )
            ]
            print(f"Cached pan UI timing (trial {trial + 1})\n" + "\n".join(timing[:5]), flush=True)
    finally:
        phone.fit()


def edge_checks(phone, reports):
    """Probe the actual pixels while the phone, source and Android activity change shape."""
    rotation = phone.run("shell", "wm", "user-rotation").strip().split()
    night = phone.run("shell", "cmd", "uimode", "night").strip().split()[-1]
    can_restore_night = night in ("yes", "no", "auto")
    failures = []

    def check(condition, label):
        print(f"{'PASS' if condition else 'FAIL'} {label}", flush=True)
        if not condition:
            failures.append(label)

    def screen():
        return Image.open(io.BytesIO(phone.run("exec-out", "screencap", "-p", binary=True))).convert("RGB")

    def bounds(name):
        return tuple(map(int, re.findall(r"\d+", phone.find(name).get("bounds"))))

    def stripe_position():
        img = screen()
        line = img.crop((0, img.height // 2, img.width, img.height // 2 + 1))
        hits = [x for x, (r, g, b) in enumerate(line.getdata()) if min(r, b) - g > 75]
        return statistics.median(hits) if len(hits) > 8 else None

    def bottom_visible():
        img = screen()
        x = img.width // 3
        line = img.crop((x, 0, x + 1, img.height * 9 // 10))
        return sum(min(r - b, g - b) > 68 for r, g, b in line.getdata()) > 12

    def toolbar_after_menu():
        tree = phone.ui()
        nodes = list(tree.iter("node"))
        return (
            phone.active_fixture(tree)
            and any(n.get("content-desc") == "Hide viewer controls" for n in nodes)
            and not any(n.get("text") == "Touch help" for n in nodes)
        )

    try:
        phone.run("shell", "wm", "user-rotation", "lock", "0")
        phone.fit()
        fixture = Image.new("RGB", DESKTOP, "#243248")
        draw = ImageDraw.Draw(fixture)
        draw.rectangle((1900, 0, 1940, 2159), fill="#ff00ed")
        draw.rectangle((0, 2000, 3839, 2159), fill="#ffd016")
        publish(fixture)
        wait(lambda: bottom_visible() and stripe_position() is not None, 12, "both test markers at Fit")
        left, top, right, bottom = bounds("Remote screen")
        cx, cy = (left + right) // 2, (top + bottom) // 2
        phone.run("shell", f"input tap {cx} {top+4}; sleep 0.10; input tap {cx} {top+4}")
        plus = phone.center(phone.find("Zoom in"))
        phone.run("shell", f"input tap {plus[0]} {plus[1]}; input tap {plus[0]} {plus[1]}")
        wait(lambda: reports and abs(reports[-1]["render_width"] - (right-left)*3.125) <= 1, 8, "3.125x zoom")
        before_drag = bottom_visible()
        phone.run("shell", f"input swipe {cx} {cy+350} {cx} {cy-350} 550")
        check(bottom_visible(), f"bottom edge reachable after off-center zoom (visible before drag: {before_drag})")

        initial = stripe_position()
        phone.run("shell", f"input swipe {cx} {cy} {cx+75} {cy} 350")
        shifted = stripe_position()
        check(initial is not None and shifted is not None and abs((shifted - initial) - 75) <= 5,
              f"75 px precision drag follows the finger ({initial} to {shifted} px)")
        phone.run("shell", f"input swipe {cx} {cy} {cx+4} {cy} 110")
        wait(lambda: phone.find("Hide viewer controls") is None, 8, "slightly unsteady tap still hides the bar")
        after_tap = stripe_position()
        check(shifted is not None and after_tap is not None and abs(after_tap - shifted) <= 2, "tap jitter does not pan")
        phone.controls()
        phone.run("shell", f"input swipe {cx} {cy} {cx+145} {cy} 400")
        before = stripe_position()
        phone.tap("Hide viewer controls")
        if can_restore_night:
            phone.run("shell", "cmd", "uimode", "night", "no" if night == "yes" else "yes")
            wait(lambda: phone.find("Desktop viewer") is not None, 12, "viewer active after theme switch")
            wait(lambda: stripe_position() is not None, 12, "marker visible after Android recreates the activity")
            after = stripe_position()
            check(before is not None and after is not None and abs(after - before) <= 3,
                  f"panned reading position survives recreation ({before} to {after} px)")
            check(phone.find("Hide viewer controls") is None, "hidden bar survives recreation")
        else:
            print(f"Skipped theme switch to preserve the phone's {night} schedule", flush=True)
        phone.controls()
        phone.tap("Session options")
        wait(lambda: phone.find("Touch help") is not None, 12, "session menu open")
        phone.run("shell", "input", "keyevent", "KEYCODE_BACK")
        wait(toolbar_after_menu, 12, "Back closes the menu and keeps the session")

        fill = phone.find("Fill")
        if fill is None:
            phone.tap("Session options")
            wait(lambda: phone.find("Fill") is not None, 12, "Fill in session menu")
            phone.tap("Fill")
        else:
            phone.run("shell", "input", "tap", *map(str, phone.center(fill)))
        for source, orientation, color in [
            ((3440, 1440), "3", (49, 156, 76)),
            ((901, 1601), "1", (145, 51, 87)),
            ((1024, 1024), "0", (55, 97, 176)),
        ]:
            phone.run("shell", "wm", "user-rotation", "lock", orientation)
            publish(Image.new("RGB", source, color))
            wait(lambda: reports and (reports[-1]["source_width"], reports[-1]["source_height"]) == source,
                 18, f"host uses new source {source}")
            w = screen().width
            _, t, _, b = bounds("Desktop viewer")
            points = [(12, t+15), (w-13, b-16)]
            wait(lambda: all(phone.sees(point, color) for point in points), 15, "fresh Fill corners")
            # Distinct edge bands prove that the crop can traverse the whole desktop.
            sw, sh = source
            image = Image.new("RGB", source, color)
            bands = ImageDraw.Draw(image)
            first, last = (210, 155, 20), (10, 181, 201)
            x, y = w // 2, (b + t) // 2
            if sw * (b-t) > sh * w:
                bands.rectangle((0, 0, sw//36, sh-1), fill=first)
                bands.rectangle((sw-sw//36, 0, sw-1, sh-1), fill=last)
                dx, dy = w//3, 0
                travel = ((b-t)*sw/sh-w) / dx
                edge_points = [(3, y), (w-4, y)]
            else:
                bands.rectangle((0, 0, sw-1, sh//36), fill=first)
                bands.rectangle((0, sh-sh//36, sw-1, sh-1), fill=last)
                dx, dy = 0, (b-t)//3
                travel = (w*sh/sw-(b-t)) / dy
                edge_points = [(x, t+3), (x, b-4)]
            publish(image)
            for sign, point, expected in [(1, edge_points[0], first), (-1, edge_points[1], last)]:
                swipe = f"input swipe {x} {y} {x+sign*dx} {y+sign*dy} 220"
                phone.run("shell", "; ".join([swipe] * (math.ceil(travel) + 2)))
                wait(lambda: phone.sees(point, expected), 15, f"reached {'first' if sign == 1 else 'last'} edge of {source}")
        if failures:
            raise RuntimeError("Viewer edge regressions: " + ", ".join(failures))
    finally:
        if can_restore_night:
            phone.run("shell", "cmd", "uimode", "night", night)
        phone.run("shell", "wm", "user-rotation", *rotation)


def pinch(phone, x, y):
    sdk = Path(os.environ.get("ANDROID_HOME") or Path(os.environ["LOCALAPPDATA"]) / "Android/Sdk")
    platform = sdk / "platforms/android-36"
    jar = platform / "android.jar"
    build = sdk / "build-tools/36.0.0"
    package = "app.rill.qa.pinchfixture"
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp)
        manifest = out / "AndroidManifest.xml"
        manifest.write_text(
            f'<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="{package}">'
            '<uses-sdk android:minSdkVersion="26" android:targetSdkVersion="32"/>'
            '<application android:label="Rill gesture test" android:debuggable="true"/>'
            f'<instrumentation android:name=".OnePlusPinch" android:targetPackage="{package}"/>'
            "</manifest>"
        )
        subprocess.run(
            ["javac", "--release", "8", "-classpath", jar, "-d", out, ROOT / "scripts/OnePlusPinch.java"],
            check=True,
        )
        compiled = out / "app/rill/qa/pinchfixture/OnePlusPinch.class"
        subprocess.run(
            [build / "d8.bat", "--min-api", "26", "--lib", jar, "--output", out, compiled], check=True
        )
        raw = out / "resources.apk"
        apk = out / "fixture.apk"
        subprocess.run([build / "aapt2.exe", "link", "-I", jar, "--manifest", manifest, "-o", raw], check=True)
        with zipfile.ZipFile(raw, "a") as bundle:
            bundle.write(out / "classes.dex", "classes.dex")
        subprocess.run([build / "zipalign.exe", "4", raw, apk], check=True)
        subprocess.run(
            [
                build / "apksigner.bat",
                "sign",
                "--ks",
                Path.home() / ".android/debug.keystore",
                "--ks-pass",
                "pass:android",
                apk,
            ],
            check=True,
        )
        phone.run("install", "-t", "-r", str(apk))
        try:
            result = phone.run(
                "shell",
                "am",
                "instrument",
                "-w",
                "-e",
                "x",
                str(x),
                "-e",
                "y",
                str(y),
                package + "/.OnePlusPinch",
            )
            if "gesture=delivered" not in result:
                raise RuntimeError("Android could not inject two fingers: " + result[-300:])
        finally:
            phone.run("uninstall", package)


def restart_check(phone, restart):
    phone.fit()
    item = phone.find("Remote screen")
    left, top, right, bottom = map(int, re.findall(r"\d+", item.get("bounds")))
    px = (left + right) // 2
    py = round((top + bottom) / 2 + 0.22 * 4 * (bottom - top))
    sw, sh = DESKTOP
    img = Image.new("RGB", DESKTOP, "#101010")
    draw = ImageDraw.Draw(img)
    cy = round(0.72 * sh)
    for dx in range(-40, 40, 4):
        draw.rectangle((sw // 2 + dx, cy - 10, sw // 2 + dx + 1, cy + 10), fill="white")
    publish(img)

    def contrast():
        with Image.open(io.BytesIO(phone.run("exec-out", "screencap", "-p", binary=True))) as image:
            line = list(image.convert("L").crop((px - 24, py, px + 24, py + 1)).getdata())
        return sum(abs(a - b) for a, b in zip(line, line[2:])) / (len(line) - 2)

    try:
        plus = phone.center(phone.find("Zoom in"))
        phone.run("shell", "; ".join([f"input tap {plus[0]} {plus[1]}"] * 7))
        wait(lambda: contrast() > 35, 15, "sharp before host restart")
        before = contrast()

        def offline():
            time.sleep(5)
            held = contrast()
            print(f"Offline stripe contrast: {before:.1f} before, {held:.1f} during outage", flush=True)
            if held < before * 0.8:
                raise RuntimeError("Lost the last displayed detail while offline")
            card_image("#48e068")

        restart(offline)
        time.sleep(0.15)
        ref = (72, 224, 104)
        wait(lambda: phone.sees((px, py), ref), 30, "fresh pixels after host restart")
    finally:
        phone.fit()


def scroll_check(phone):
    phone.fit()
    l, t, r, b = map(int, re.findall(r"\d+", phone.find("Remote screen").get("bounds")))
    width, height = ANIMATION

    def stripes(offset, split=False):
        img = Image.new("RGB", ANIMATION, "#101010")
        draw = ImageDraw.Draw(img)
        for y in range(-(offset % 96), height, 96):
            draw.rectangle((0, y, width - 1, y + 19), fill="#ff10ea")
        if split:
            seam = width // 5
            draw.rectangle((seam, 0, width - 1, height - 1), fill="#101010")
            for y in range(-((offset + 24) % 96), height, 96):
                draw.rectangle((seam, y, width - 1, y + 19), fill="#ff10ea")
        publish(img)

    stripes(0)
    period = 96 * (b - t) / height

    def phases():
        with Image.open(io.BytesIO(phone.run("exec-out", "screencap", "-p", binary=True))) as img:
            rgb = img.convert("RGB")
            columns = []
            for fx in (0.12, 0.27):
                x = round(l + fx * (r - l))
                start = round(t + 0.27 * (b - t))
                end = round(t + 0.72 * (b - t))
                signal = [
                    red - green > 50 and blue - green > 50
                    for red, green, blue in rgb.crop((x, start, x + 1, end)).getdata()
                ]
                starts = [i for i in range(1, len(signal)) if signal[i] and not signal[i - 1]]
                ends = [i for i in range(1, len(signal)) if not signal[i] and signal[i - 1]]
                centers = [
                    (left + right) / 2
                    for left in starts
                    if (right := next((edge for edge in ends if edge > left), None)) is not None
                ]
                if len(centers) < 3:
                    return None
                columns.append(centers)
            # Compression moves individual threshold crossings. Compare the centers of
            # the complete stripes in both columns, including when one ends at the crop.
            left_column, right_column = columns
            alignment = max(
                statistics.median(min(abs(x - y) for y in other) for x in origin)
                for origin, other in ((left_column, right_column), (right_column, left_column))
            )
            return left_column[len(left_column) // 2] % period, alignment

    wait(lambda: phases() is not None, 12, "scroll pattern visible")
    samples = []
    with ThreadPoolExecutor(max_workers=1) as worker:
        pending = worker.submit(phases)
        start = time.monotonic()
        while time.monotonic() - start < 7:
            stripes(round((time.monotonic() - start) * 83))
            if pending.done():
                samples.append(pending.result())
                pending = worker.submit(phases)
            time.sleep(0.015)

    bad = sum(p is None or p[1] > 3 for p in samples)
    positions = {round(p[0] / 3) for p in samples if p}
    print(
        f"Scrolling: {len(samples)} samples, {len(positions)} phases, {bad} incomplete or split", flush=True
    )
    if len(samples) < 8 or len(positions) < 4 or bad:
        raise RuntimeError("Scrolling failed the motion or coherence check")
    stripes(0, split=True)
    wait(
        lambda: (sample := phases()) is not None and sample[1] > period / 8,
        12,
        "detected the deliberately split control image",
    )


def measure_motion(phone):
    """Measure visible position changes including any hold at either end of the sample."""
    phone.fit()
    left, top, right, bottom = map(int, re.findall(r"\d+", phone.find("Remote screen").get("bounds")))
    row = round(top + (bottom - top) * 0.78)
    width, height = ANIMATION
    background = Image.new("RGB", ANIMATION, "#202020")
    chart = ImageDraw.Draw(background)
    for y in range(20, height, 42):
        chart.text((width * 0.04, y), "Rill   012345   window motion    " * 40, fill="#919191")
    chart.rectangle((0, height * 0.71, width, height * 0.85), fill="#202020")

    def locate():
        before = time.monotonic()
        shot = phone.run("exec-out", "screencap", "-p", binary=True)
        after = time.monotonic()
        with Image.open(io.BytesIO(shot)) as img:
            line = img.crop((left, row, right, row + 1)).convert("RGB")
            points = [
                i
                for i, (r, g, b) in enumerate(line.getdata())
                if 0.04 * line.width < i < 0.93 * line.width and r - g > 55 and b - g > 55
            ]
        position = None
        split = len(points) >= 5 and points[-1] - points[0] > 0.07 * (right - left)
        if len(points) >= 5 and not split:
            midpoint = (points[0] + points[-1]) / (2 * (right - left))
            position = round((midpoint - 0.09) * 63 / 0.79)
        return (before + after) / 2, position, split

    samples = []
    with ThreadPoolExecutor(max_workers=1) as worker:
        pending = worker.submit(locate)
        start = time.monotonic()
        previous = None
        while (elapsed := time.monotonic() - start) < 36:
            position = int(elapsed / 0.14) % 64
            if position != previous:
                x = width * (0.09 + 0.79 * position / 63)
                frame = background.copy()
                ImageDraw.Draw(frame).rectangle(
                    (x - width * 0.019, height * 0.72, x + width * 0.019, height * 0.84), fill="#ff00ee"
                )
                publish(frame)
                previous = position
            if pending.done():
                samples.append(pending.result())
                pending = worker.submit(locate)
            time.sleep(0.012)
        samples.append(pending.result())

    begin, end = start + 10, start + 36
    samples = [sample for sample in samples if begin <= sample[0] <= end]
    changes = []
    previous = None
    for stamp, position, _ in samples:
        if position is not None and position != previous:
            changes.append(stamp)
            previous = position
    if len(changes) < 2:
        raise RuntimeError("The moving marker did not reach two distinct positions on the OnePlus")
    gaps = sorted(b - a for a, b in zip([begin] + changes, changes + [end]))
    cadence = statistics.median(b[0] - a[0] for a, b in zip(samples, samples[1:]))
    split = sum(s[2] for s in samples)
    print(
        f"{len(changes)} visible positions in 26 s, p95 gap {gaps[math.ceil(.95 * len(gaps)) - 1]:.3f} s, "
        f"longest gap {max(gaps):.3f} s, median screenshot interval {cadence:.3f} s, "
        f"{split} samples with duplicate or stretched markers",
        flush=True,
    )
    if split:
        raise RuntimeError("The moving marker appeared in more than its expected area")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, help="Override the test host executable")
    parser.add_argument("--apk", type=Path, help="Install this APK on the verified OnePlus before testing")
    parser.add_argument(
        "--serve", action="store_true", help="Keep the paired test host open for further measurements"
    )
    parser.add_argument(
        "--existing", action="store_true", help="Run checks against an already open test session"
    )
    parser.add_argument("--role", choices=("view", "control"), default="view", help="Permission for the synthetic test pairing")
    parser.add_argument("--pan-only", action="store_true", help="Run the two calibrated pan checks")
    parser.add_argument("--edges-only", action="store_true", help="Exercise cropped edges, activity recreation and source changes")
    parser.add_argument(
        "--measure-motion", action="store_true", help="Measure sustained motion on the current link"
    )
    parser.add_argument(
        "--viewport-only", action="store_true", help="Check encoded tile sizes at four zoom levels"
    )
    parser.add_argument("--cap-kbps", type=int, help="Limit the synthetic host's bandwidth estimate in kbps")
    parser.add_argument("--sharpen-link", help="Comma-separated UDP link profiles in kbps (32,128,1000); requires the shaped test host")
    parser.add_argument("--startup-network", action="store_true", help="Measure cold frames and changes from 8 Mbps to 128, 32, and 1000 kbps")
    parser.add_argument("--fit-transition", action="store_true", help="Check visible sharpness throughout the 8 Mbps fit handoff instead of changing rates")
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--results", type=Path, default=ROOT / ".rill-test/pan-sharpen.json")
    parser.add_argument("--resume", action="store_true", help="Skip completed rate/trial pairs in --results")
    parser.add_argument("--outage-only", action="store_true", help="Exercise same-route recovery after a four-second downlink outage at 128 kbps")
    parser.add_argument("--read-center", action="store_true", help="Measure exact center-line OCR alongside surrounding stripe detail")
    parser.add_argument("--dense-text", action="store_true", help="Add dense text panels to a reading test")
    parser.add_argument("--reading-edges", action="store_true", help="Measure four peripheral detail targets after zooming on the 32 kbps profile")
    args = parser.parse_args()
    if args.startup_network and (args.existing or args.sharpen_link or args.cap_kbps is not None or args.trials < 1):
        parser.error("--startup-network requires its own shaped host and at least one trial")
    if args.fit_transition and not args.startup_network:
        parser.error("--fit-transition requires --startup-network")
    if args.dense_text and not args.reading_edges:
        args.read_center = True
    if args.read_center and (not args.sharpen_link or args.reading_edges or args.outage_only or args.pan_only):
        parser.error("Center-line OCR requires a sharpening trial with --sharpen-link")
    if args.reading_edges and args.sharpen_link != "32":
        parser.error("--reading-edges requires --sharpen-link 32")
    if args.host is None:
        binary = "rill-shaped-oneplus.exe" if args.sharpen_link or args.startup_network else "rill-host.exe"
        args.host = ROOT / "target/release" / binary
    if args.outage_only and args.sharpen_link != "128":
        parser.error("--outage-only requires --sharpen-link 128")
    if args.sharpen_link and args.pan_only and ("," in args.sharpen_link or args.outage_only):
        parser.error("Choose one link profile for --pan-only")
    if args.sharpen_link and (args.existing or args.cap_kbps is not None or args.trials < 1):
        parser.error("Use a runner-owned shaped host and at least one trial for physical UDP measurements")
    if args.existing and (args.viewport_only or args.edges_only or args.cap_kbps is not None):
        parser.error("Viewport telemetry and bandwidth caps require a runner-owned synthetic host")
    if not args.existing:
        args.host = args.host.resolve(strict=True)
        firewall = ["powershell.exe", "-NoProfile", "-NonInteractive", "-File",
                    ROOT / "scripts/check-lab-firewall.ps1", "-HostExecutable", args.host]
        if args.sharpen_link or args.startup_network:
            node = shutil.which("node.exe")
            if not node:
                parser.error("Install Node.js to run the UDP shaper")
            node = Path(node).resolve(strict=True)
            firewall.extend(["-ShaperExecutable", node])
        if subprocess.run(firewall, creationflags=HOST_FLAGS).returncode:
            parser.exit(1)
    phone = Phone()
    state = Path(os.environ["LOCALAPPDATA"]) / "RillOnePlusLab" / args.role
    identity_file = state / "fixture-host.txt"
    if args.apk:
        phone.run("install", "-r", str(args.apk))
    if args.existing:
        phone.test_host = identity_file.read_text(encoding="ascii").strip() if identity_file.is_file() else ""
        if not re.fullmatch(r"[\w-]{43}", phone.test_host):
            raise RuntimeError("Run the synthetic host once before using --existing")
        phone.test_role = args.role
        phone.connect()
        if args.measure_motion:
            measure_motion(phone)
            return
        if not args.pan_only:
            lifecycle(phone)
        pan_checks(phone)
        if not args.pan_only:
            scroll_check(phone)
        return
    port = "35841"
    mapping = "tcp:" + port
    host_args = [args.host, "--synthetic", "--port", port, "--state", state]
    if args.cap_kbps is not None:
        host_args.extend(["--cap-kbps", str(args.cap_kbps)])
    if any(mapping in line.split() for line in phone.run("reverse", "--list").splitlines()):
        raise RuntimeError(f"Test port {port} already has a reverse mapping")
    card_image("#161616")
    test_log = "rill_host::patches=trace"
    if args.startup_network:
        test_log += ",rill_oneplus_lab=trace"
    fixture_env = dict(os.environ, RILL_SYNTHETIC_FRAME=str(FRAME_PATH), RUST_LOG=test_log)
    phone.run("reverse", "--no-rebind", mapping, mapping)
    host = None
    link = None
    session_opened = False
    try:
        if args.sharpen_link or args.startup_network:
            from oneplus_sharpen import ShapedLink, benchmark, recovery, check_reading_edges
            rates = [int(value) for value in args.sharpen_link.split(",")] if args.sharpen_link else []
            if any(rate not in (32, 128, 1000) for rate in rates):
                parser.error("Supported UDP profiles are 32, 128 and 1000 kbps")
            link = ShapedLink(ROOT, phone, HOST_FLAGS, node)
            fixture_env.update(link.env)
        host = subprocess.Popen(
            [*host_args, "--" + args.role + "-invite"],
            stdout=subprocess.PIPE,
            text=True,
            env=fixture_env,
            creationflags=HOST_FLAGS,
            cwd=ROOT,
        )
        code = next(
            (line.strip() for line in host.stdout if re.fullmatch(r"rill1\.[\w-]+", line.strip())), None
        )
        if code is None:
            raise RuntimeError("Test host did not issue a pairing invitation")
        phone.identify_fixture(code)
        identity_file.write_text(phone.test_host, encoding="ascii")
        phone.launch()
        phone.check_open_viewer(phone.ui())

        reports = deque(maxlen=32)
        encoded = deque(maxlen=256)
        reading_updates = deque(maxlen=256)
        viewport_updates = deque(maxlen=32)
        startup_events = deque(maxlen=1000)

        def drain(output):
            for line in output:
                if "rill_oneplus_lab" in line:
                    at = time.monotonic()
                    plain = re.sub(r"\x1b\[[0-9;]*m", "", line)
                    kind = re.search(r"\blab (activation|status|video submitted)\b", plain)
                    if kind:
                        numbers = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", plain)}
                        startup_events.append(dict(numbers, kind=kind[1], at=at))
                if any(event in line for event in ("viewer sampling", "detail encoded", "reading strip", "viewport received")):
                    plain = re.sub(r"\x1b\[[0-9;]*m", "", line)
                    if "viewer sampling" in line:
                        events = reports
                    elif "reading strip" in line:
                        events = reading_updates
                    elif "viewport received" in line:
                        events = viewport_updates
                    else:
                        events = encoded
                    event = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", plain)}
                    if events is reading_updates or events is viewport_updates:
                        event["at"] = time.monotonic()
                    events.append(event)

        threading.Thread(target=drain, args=(host.stdout,), daemon=True).start()
        if args.startup_network:
            from oneplus_startup import run
            session_opened = True
            run(phone, code, link, startup_events, publish, args.results, args.trials, PACKAGE, args.fit_transition)
            return
        phone.run("shell", "am", "force-stop", PACKAGE)
        phone.connect(code)
        session_opened = True
        if link and args.reading_edges:
            check_reading_edges(phone, link, args.results, publish, encoded, args.dense_text)
        elif link and args.outage_only:
            recovery(phone, link, args.trials, args.results, publish)
        elif link and args.pan_only:
            link.configure(rates[0], 177)
            pan_checks(phone)
            traffic = link.stats()
            if not all(traffic[d]["sent"] for d in ("up", "down")):
                raise RuntimeError("The gesture test did not traverse the UDP link")
            print("Gesture test UDP counters", traffic, flush=True)
        elif link:
            benchmark(phone, link, rates, args.trials, args.results, publish, reports, encoded, reading_updates, viewport_updates, args.resume,
                      args.read_center, args.dense_text)
        elif args.serve:
            print("OnePlus test host ready", flush=True)
            host.wait()
        elif args.edges_only:
            edge_checks(phone, reports)
        elif args.viewport_only:
            viewport_check(phone, reports, encoded)
        elif args.measure_motion:
            measure_motion(phone)
        else:
            if not args.pan_only:
                edge_checks(phone, reports)
                card_image("#254a7d")
                wait(lambda: reports and (reports[-1]["source_width"], reports[-1]["source_height"]) == DESKTOP,
                     15, "restored normal desktop dimensions")
                viewport_check(phone, reports, encoded)
                lifecycle(phone, reports)
            pan_checks(phone)
            if not args.pan_only:
                scroll_check(phone)

                def restart(offline):
                    nonlocal host
                    host.terminate()
                    host.wait(timeout=10)
                    offline()
                    host = subprocess.Popen(
                        host_args,
                        env=fixture_env,
                        creationflags=HOST_FLAGS,
                        cwd=ROOT,
                        stdout=subprocess.DEVNULL,
                    )

                restart_check(phone, restart)
    finally:
        try:
            if session_opened and phone.active_fixture():
                phone.disconnect()
        finally:
            try:
                if host and host.poll() is None:
                    host.terminate()
                    host.wait(timeout=10)
            finally:
                if link:
                    link.close()
                phone.run("reverse", "--remove", mapping)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
