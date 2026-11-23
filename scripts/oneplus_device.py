"""Select the dedicated Rill test handset, preferring its USB transport."""

import os
from pathlib import Path
import re
import subprocess

SERIAL = "95cf1f70"
MODEL = "IN2023"


def select_device():
    adb = os.environ.get("RILL_QA_ADB") or str(
        Path(os.environ["LOCALAPPDATA"]) / "Android/Sdk/platform-tools/adb.exe"
    )

    def run(*args):
        return subprocess.check_output([adb, *args], text=True, timeout=12).strip()

    connected = [m.group(1) for m in re.finditer(r"^(\S+)\s+device(?:\s|$)", run("devices", "-l"), re.M)]
    preferred = os.environ.get("RILL_ONEPLUS_TRANSPORT", "auto")
    if preferred not in ("auto", "usb", "wireless"):
        raise ValueError("RILL_ONEPLUS_TRANSPORT must be auto, usb or wireless")
    if SERIAL in connected and preferred != "wireless":
        transport = SERIAL
    elif preferred == "usb":
        raise RuntimeError("The dedicated OnePlus 8 Pro is not available as an authorized USB ADB device.")
    else:
        service = re.search(
            rf"^adb-{SERIAL}-\S+\s+_adb-tls-connect\._tcp\.?\s+(\S+)$", run("mdns", "services"), re.M | re.I
        )
        if not service:
            raise RuntimeError("Connect the OnePlus 8 Pro over USB or enable its paired wireless ADB service.")
        transport = service.group(1)
        run("connect", transport)
    if (
        run("-s", transport, "shell", "getprop", "ro.serialno") != SERIAL
        or run("-s", transport, "shell", "getprop", "ro.product.model") != MODEL
    ):
        raise RuntimeError("The selected ADB transport is not the dedicated OnePlus 8 Pro.")
    return Path(adb), transport


if __name__ == "__main__":
    print(select_device()[1])
