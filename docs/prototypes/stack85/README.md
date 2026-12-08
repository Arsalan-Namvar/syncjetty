# Disposable #85 graphical-stack tracer

Evidence only; do not merge this directory into production. No production entry point imports it. It renders a compact Material-shaped health subset, not a component-library selection or the full approved workspace.

From the repository root:

```sh
cargo test --locked --test settings --no-run
cd docs/prototypes/stack85
pnpm install --frozen-lockfile
pnpm exec electron --version # downloads the pinned runtime when necessary
pnpm run check
cd ../../..
python3 docs/prototypes/stack85/run.py /absolute/path/to/the/settings-test-executable
```

Use the executable printed by Cargo, not an assumed `target/debug/deps` path. Requires Node, pnpm, Python GObject/GTK/AT-SPI, dbus-daemon, a logged-in Wayland session and XWayland. Missing prerequisites fail; they are not skipped. The runner prints a retained private evidence directory with captures, public snapshots, native accessible controls and logs. It owns a private session bus, accessibility bus, XDG runtime/state, controlled Google/credential adapters, daemon and Electron processes. No personal account, production service, desktop theme or Google authorization is modified.

The existing Settings integration-test executable supplies its controlled **external** Drive/credential adapters; Rust engine persistence, command handling, and daemon transport are real. It connects two test identities through public commands without activating or mounting either. Enter activates Pause for Bob in the actual renderer; a separate client compares public snapshots, requiring all Alice fields unchanged and Bob paused. No cloud data is mutated. This proves connected-account routing, not mounted-drive behavior or live Google.

The external controlled portal exports the standard `org.freedesktop.portal.Settings` ReadAll/SettingChanged boundary on the private bus. The Python observer consumes it; Electron receives only appearance/accent values. Dark/Blue → Light/Rose → unavailable inputs demonstrate live updates, focus retention, independent manual overrides, explicit Light/Indigo fallbacks. RGB mapping is a tracer algorithm, not production color science. No preference persistence is attempted.

The acceptance driver launches the actual Electron binary with explicit Ozone Wayland/X11 backends, operates real buttons/native selects and keyboard input, checks the native AT-SPI actionable Resume control, and captures real rendered windows. Playwright is a disposable driver, not a production dependency. It does not fake renderer/daemon state. Screen-reader spoken output, supported-desktop portal availability, package installation, large inventories, and the complete approved flows remain outside this tracer.

Close the runner normally; it sends public safe Quit to its owned unmounted daemon. Evidence is intentionally retained outside Git. Keep this branch as a primary source; main should retain only comparison, evidence references, approval and cutover decisions.
