# Observed controlled-adapter proof

Run on 2026-12-08 with Electron 45.6.1, Playwright Core 1.61.0, Node 26.14.0, pnpm 12.27.0, GTK4 4.24.2 and AT-SPI 2.62.2. Electron Linux x64 archive SHA256 matched upstream SHASUMS256.txt: `c0970f342bf3d1483195437015f1bb0d319478f6c3d210d538ed21e4222f6a3c`.

Command from this directory's parent:

```sh
pnpm run check
node --check capture.cjs
python3 -m py_compile portal.py run.py
python3 run.py /absolute/path/to/settings-test-executable
```

All syntax checks passed. Runtime output:

```text
Private evidence: /tmp/sj85-ymwe9qjd
PASS wayland real daemon targeted pause; alice unchanged; native AT-SPI action; live portal and keyboard/render checks
PASS x11 real daemon targeted pause; alice unchanged; native AT-SPI action; live portal and keyboard/render checks
Evidence retained: /tmp/sj85-ymwe9qjd
```

Each backend's before/after public snapshots show Bob `paused=false → true`; Alice's complete account is equal. Actual native AT-SPI actions then resumed and paused Bob with public-state observations. The driver verified controlled Dark/Blue → Light/Rose, manual Dark/system Green, system Dark/manual Teal, explicit manual Light, and return to missing-input Light/Indigo. Focus remained on the action during portal update. The observer separately discovers the actual native Resume control; `*-atspi.json` records its role and action count.

Captured PNGs are actual Electron renderer output, not generated mockups. X11 is through XWayland. `*-fallback-narrow.png` uses a 360×640 renderer viewport/full-page capture, not a compositor-resized native window. No standalone Xorg, Orca speech, real desktop portal backend, large inventory, package installation, production Material library or full workspace pass is claimed.

The native bridge needed `ACCESSIBILITY_ENABLED=1` in the owned test environment; force-renderer-accessibility alone exposed no application on the private native bus. Chromium's [native bridge initialization](https://github.com/chromium/chromium/blob/main/ui/accessibility/platform/atk_util_auralinux.cc) distinguishes native accessibility enablement from renderer semantics. Early failed runs retained private evidence, were not counted as passes, and exposed a driver publication wait, inaccessible select label matching, and focus/independence assertions corrected before this final run. Both independent Standards and Spec reviews found no remaining actionable defects after corrections; they did not rerun runtime checks.

All accounts/credentials are controlled acceptance identities, not personal Google data. Only reviewed public snapshots and own-window PNGs are preserved here; daemon logs, bus addresses, debug connections and controlled credential files remain outside Git. The real Rust daemon quit safely at runner completion.
