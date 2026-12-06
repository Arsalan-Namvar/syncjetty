# Ticket #26 — background synchronization from the tray

## Evidence status

The parent orchestrator reports the final `cargo check --locked --all-targets`
and `cargo test --locked --test tray --test controls --test lifecycle --test open_storage -- --nocapture`
**passed**: 16 reported test results across four suites, with 11.38 seconds
reported for the run. `SYNCJETTY_TEST_TRAY` was not enabled in that command; its
tray acceptance case printed **NOT RUN**, so that result is not desktop evidence.

The parent orchestrator reports the final opted-in native-host acceptance
**passed on both Wayland and X11**: one test passed in 54.18 seconds, using:

```sh
SYNCJETTY_TEST_TRAY=1 CARGO_TARGET_DIR=/tmp/syncjetty-target-ticket-26 cargo test --locked --test tray actual_tray_host_controls_background_engine -- --exact --nocapture
```

The complete flow observed real menu rendering/actions; account-targeted pause/
resume and Work offline independence; durable mounted bytes and controlled remote
upload; settings launch and focus of the existing window; actual default file-
manager opening; a real kitty terminal rendering the TUI; busy-file Quit refusal;
discovery-hold and pin/download-failure labels, attention status and recovery;
authentication-required state and reconnect navigation to the correct account in
the same settings instance; disconnected state; restart with retained pending
bytes; and successful explicit safe Quit with both mounts gone. This final
passing run supersedes the earlier partial attempt's discovery-hold label failure.

Settings-focus observations used user-approved Hyprland activation exceptions
restricted to owned fixture windows. The Xwayland exception matched the exact
class **and a unique temporary tag on the owned window**, because its X class is
shared. Cleanup disabled the rule effect, removed the temporary tag, and verified
that the global activation option was unchanged; an inert rule registry entry
may remain. This is compositor-policy-qualified focus evidence, not proof that
arbitrary compositor focus policies permit application activation.

These are controlled-provider/native-host results, not installed quickshell panel
menu evidence or live Google acceptance. No live Google writes or deletes were
authorized or performed for these observations.

## Focused commands

Use this ticket's worktree and a separate target directory, not another ticket's
build directory. Run serially with the other ticket gates:

```sh
export CARGO_TARGET_DIR=/tmp/syncjetty-target-ticket-26
cargo check --locked --all-targets  # Parent reports PASS
cargo test --locked --test tray --test controls --test lifecycle --test open_storage -- --nocapture
# Parent reports PASS above; tray desktop case prints NOT RUN without opt-in.
SYNCJETTY_TEST_TRAY=1 CARGO_TARGET_DIR=/tmp/syncjetty-target-ticket-26 cargo test --locked --test tray \
  actual_tray_host_controls_background_engine -- --exact --nocapture
# Parent reports PASS: one test, both Wayland and X11, 54.18 seconds.
# Additional transport and settings checks; no passing result claimed here:
cargo test --locked --test ipc -- --nocapture
SYNCJETTY_TEST_DESKTOP=1 cargo test --locked --test settings \
  graphical_settings_on_real_desktop -- --exact --nocapture
```

Without `SYNCJETTY_TEST_TRAY=1` the tray test explicitly prints **NOT RUN**; that
is not desktop evidence. The opted-in run requires **both** `WAYLAND_DISPLAY` and
`DISPLAY`, user D-Bus, the existing StatusNotifier watcher, real accessible FUSE,
Python GI GTK4/Gio/GLib/Atspi, working accessibility, kitty, and an accessible
installed default file manager. Missing infrastructure fails the opted-in run;
there are no passing backend skips. Use `/usr/bin/python3` on Arch with
`python-gobject`, `gtk4`, `at-spi2-core`, `fuse3`, `xdg-utils`, and `kitty`.
The parent observed a Wayland compositor with Xwayland and a quickshell watcher.
The final run completed native-host acceptance on both backends; installed-panel
menu coverage remains separate and unproven.

## Observed controlled acceptance

`tests/tray.rs` owns a private daemon with the real Engine, persistence, IPC and
FUSE. Only Google/credentials are replaced with the existing controlled provider;
no live Google account or user Secret Service is used. Each backend gets private
XDG runtime/state/config/data and two dedicated mounts. The real session bus and
compositor remain available; absolute Wayland socket paths preserve access while
IPC is isolated. The harness refuses to replace an already-running Syncjetty tray.

`tests/support/tray_host.py` is a real native StatusNotifier/dbusmenu consumer,
registered under a unique host name with the **existing** watcher. It consumes
only Syncjetty's exported menu and renders native GTK popover menus on Wayland,
then X11. It does not replace the watcher, edit a panel configuration, synthesize
Syncjetty state/widgets, or activate unrelated user tray items. AT-SPI observes
visible native menu labels and activates those actual controls. Merely fetching
a D-Bus layout is not counted as rendered-menu/action evidence.

The passing flow checked account-targeted pause/resume; paused durable local saves;
consumer-visible binary mounted bytes; an exact controlled remote upload;
unchanged second-account bytes/mode; independent Work offline semantics; actual
settings launch/present/close; real default file-manager launch at the isolated
mount and close; a real kitty terminal rendering the actual TUI then `q`; busy
open-file Quit refusal with retained readable bytes; authentication-required and
action failure labels; disconnected last-known state without automatic restart;
durable second-account pending bytes across restart; and successful explicit tray
Quit with both real mounts gone. Settings/TUI closure must leave the tray and
daemon alive. A private terminal dispatcher only starts real kitty and the real
binary; it does not substitute a fake opener or TUI.
Account-specific **Reconnect Google in settings** passes the stable identity via
`syncjetty settings --account <id>` and the real GTK application action. The
harness first selects Bob, then opens Alice's reconnect row and observes Alice's
selected-account heading in the same actual settings instance. Navigation does
not initiate consent automatically; the user explicitly chooses Reconnect there.

Failure keeps the private directory and desktop log and reports its path. Every
fixture daemon, including a restarted daemon, must be tracked separately from
disposable UI processes. Cleanup requests safe Quit and retains any daemon that
does not exit; it must not escalate a busy-mount refusal to SIGKILL. The complete
passing flow exercised busy-file refusal and successful safe shutdown, not a
cleanup timeout that retained a restarted daemon. If a default file-manager window
holds the isolated mount busy after a failure, close **that fixture window**, run
`XDG_RUNTIME_DIR=<retained>/runtime XDG_STATE_HOME=<retained>/state syncjetty quit`,
and retain the directory until the safe stop succeeds. The test only closes a new
file-manager frame, never a preexisting frame with a coincidentally similar title.

## Actual installed panel observation

The controlled GTK host passed real protocol consumption/menu rendering on
Wayland and X11. That result does not establish quickshell/KDE/GNOME-specific
panel layout or focus policy.
Also record the following on the installed tray-capable desktop, using **only the
isolated mounts/provider from the harness**, not personal accounts:

1. While the controlled run is active, open the Syncjetty item in the existing
   panel (do not change its configuration). Record panel name/version, display
   backend, screenshot/visible account labels, error text and selected submenu.
2. Pause one named account and verify `status` shows only that account paused;
   save known bytes in its mount and observe pending status, then Resume and
   observe the controlled remote upload. Resume while Work offline remains on
   must not turn it off. Never use live Google writes/deletes for this check.
3. Open storage and record the actual default file manager's isolated root.
   Open settings twice: the real same window is presented. Open keyboard controls:
   a real terminal runs the TUI. Close both controls normally and reopen the tray.
4. Hold a mounted file open, choose Quit, record the account-specific refusal and
   readable bytes. Close file-manager/terminal working directories and the held
   file, retry Quit, and record disappearance of mounts/item after safe success.
5. Record an authorization-required menu and disconnected-engine menu. Do not
   count stale account state as current or launch errors as successful actions.

If the panel lacks accessibility, perform these real user actions and capture
actual displayed menus; do not claim a protocol call alone exercised its renderer.
Wayland and X11 native host coverage and installed-panel coverage must be labelled
separately. An earlier screenshot showed the actual controlled host, not a
quickshell menu; no installed-panel menu rendering/action proof is recorded.

The final passing native-host run exercised controlled-provider discovery-hold
and pin/download-failure cases. Public Browse and PinFile controls produced actual
engine failure state; rendered menu labels showed the affected account's reason
and recovery guidance, and the item reported `NeedsAttention`. Provider recovery
and completed-cache assertions also passed. The tray presents existing engine
outcomes rather than retrying or reinterpreting them. Account-isolation assertions
passed in the complete flow. A failed on-demand uncached open and installed-panel
rendering of these errors are not established by these cases. Constrained terminal
dimensions/long Unicode identities and inventories larger than an IPC response
frame also remain outside the current acceptance evidence.

## Login and safety decisions

The existing rootless `syncjetty.service` runs `syncjetty daemon`; daemon startup
now spawns a detached `syncjetty tray` when a session bus is available. The tray
owns a single well-known bus name, never Engine state. This works without an open
window; direct `syncjetty tray` can also start/attach to the same daemon. Losing a
watcher is reported, and a returning watcher is registered again. The adapter
checks registered-host availability instead of assuming GTK4 supplies a tray.
Headless daemon operation remains valid if desktop infrastructure is absent.

Every lifecycle action uses `Command::Quit`, including refusals; window closure,
tray host disappearance, and adapter failures send no force-unmount or deletion.
The tray keeps errors across snapshot refresh, labels disconnected cached state,
and disables unavailable account actions. Stable account/action identities avoid
retargeting a stale menu activation at a different account or reversing a newer
pause choice. No credentials, account paths, cache state, provider deletion
policy, permission checks or sync algorithms are owned by this adapter.

Native protocol/API references used for the adapter:
[StatusNotifierItem](https://www.freedesktop.org/wiki/Specifications/StatusNotifierItem/),
[dbusmenu interface](https://github.com/AyatanaIndicators/libdbusmenu/blob/master/libdbusmenu-glib/dbus-menu.xml),
and the locally installed gtk-rs GIO 0.21 registration/call APIs. No new Rust
runtime dependency or manifest/lockfile change is required.
