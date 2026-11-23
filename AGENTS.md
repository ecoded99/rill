# Testing

Use the dedicated OnePlus 8 Pro for Android tests. Select it through `scripts/oneplus_device.py`.

Keep Windows tests off the user's working desktop. Use the synthetic host and offscreen image fixtures in `scripts/test-oneplus.py` for phone tests, and headless browser sessions for desktop viewer tests. Run checks that require real Windows capture or input in a separate VM or desktop session.
