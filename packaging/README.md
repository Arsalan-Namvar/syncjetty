# Arch packages and private staging (x86-64)

The supported graphical stack is Electron with production Angular Material assets, bundled locally beside the Rust engine. The root `PKGBUILD` builds the checked-out source for local installation; this is not an AUR release or automatic update mechanism. Private staging commands below do not install anything.

## Build and install

With `base-devel` and Git installed:

```sh
git clone https://github.com/Arsalan-Namvar/syncjetty.git
cd syncjetty
makepkg -si
```

Run as your normal user. `-s` installs declared dependencies through pacman and `-i` installs the resulting `syncjetty` package. The package includes the engine, complete graphical bundle, application-menu entry, and `/usr/lib/systemd/user/syncjetty.service`. No service is enabled or started, no account state is changed, and no default applications or GIO modules are configured. Open **Syncjetty** from the application menu or run `syncjetty settings`.

Google sign-in is required for package builds. The recipe automatically loads the existing owner-private `${XDG_CONFIG_HOME:-~/.config}/syncjetty/publisher.json`, using the same validation as the durable local workflow. Explicit `SYNCJETTY_GOOGLE_CLIENT_ID` and `SYNCJETTY_GOOGLE_CLIENT_SECRET` build variables override the file; both must be nonempty. Missing, partial, malformed, symlinked or nonprivate file provisioning stops the engine build rather than producing a package without Google access. Values are passed only in the compiler environment, never printed, sourced as shell code, or copied into the package as configuration. The resulting desktop OAuth client values are embedded in the binary; user tokens are never build inputs. Fresh machines still require [publisher provisioning](../docs/publisher-oauth.md), so this is not yet a ready-to-use public source release.

Before upgrading or uninstalling, safely stop any running daemon with `syncjetty quit`; resolve busy mounts rather than forcing them. Remove the old `syncjetty-private` package when pacman reports its conflict with `syncjetty`. Account state and keyring credentials are not package files and must be retained.

## Prerequisites

Use an Arch x86-64 build environment with Rust 1.100.0 or newer, Node 26.14.0 or newer and pnpm 12.27.0 or newer, plus the build/runtime packages declared in the [root PKGBUILD](../PKGBUILD). `makepkg -s` handles these declared dependencies; `base-devel` and Git are prerequisites for cloning/building. Chromium needs the listed native libraries even though there is no GTK Settings implementation. GLib/GIO remains an engine dependency. Python Gtk introspection packages belong to desktop acceptance fixtures, not the application bundle.

A first build needs access to the npm registry (locked pnpm dependencies), GitHub Electron release downloads (pinned Electron 45.6.2 runtime and upstream checksums), and the Cargo registry (Cargo.lock). Prepopulated dependency/download caches permit subsequent offline work. Forge is pinned to 8.0.1. The source checkout, Rust toolchain, Node and pnpm versions must also be kept fixed when replaying a build; the local-source recipe does not promise byte-identical native archives across toolchains.

## Build and stage, without installing

From the repository root:

```sh
pnpm --dir graphical install --frozen-lockfile
cargo build --locked --release --bin syncjetty
pnpm --dir graphical package

# Pick an absolute path that does not exist. No sudo, pacman or live install.
stage="$(mktemp -d)/root"
sh packaging/stage.sh "$stage" \
  "$(realpath target/release/syncjetty)" \
  "$(realpath graphical/out/syncjetty-workspace-linux-x64)"
```

The Forge package hook always builds the production renderer before packaging. The host resolves `dist/browser/index.html` inside `resources/app.asar`; no application/CDN content is fetched. Only host/preload code, production renderer assets and license notices enter that archive. Angular source, source maps, pnpm dependencies, Forge, Playwright, acceptance drivers, prototypes and captures are excluded. The package verifier rejects unexpected archive/runtime files and requires the production Electron fuses: no Node mode, Node options, CLI inspection or loose app fallback. The host also disables DevTools and rejects remote navigation. Electron's own Chromium runtime is necessarily included; disabling developer access does not remove Chromium internals.

The staged layout is:

```text
usr/bin/syncjetty -> ../lib/syncjetty/syncjetty
usr/lib/syncjetty/syncjetty
usr/lib/syncjetty/syncjetty-workspace/syncjetty-workspace
usr/lib/syncjetty/syncjetty-workspace/resources/app.asar
usr/share/applications/syncjetty-settings.desktop
usr/share/licenses/syncjetty/LICENSE
usr/share/syncjetty/integrations/{syncjetty.service,syncjetty-google-document.desktop,syncjetty-google-document.xml}
```

The launcher uses only `syncjetty settings [--account ID] [--problem CATEGORY] [--entry ID]`. The engine discovers its sibling bundle through its resolved executable location and supplies the absolute engine path with `--engine`. Running the staged engine directly therefore exercises the installed sibling layout without installing it. Graphical diagnostics go to the systemd journal rather than the launching terminal; inspect them with `journalctl --user -t syncjetty-workspace`. A graphical session, session bus and namespace sandbox support are still required; never work around sandbox failures with `--no-sandbox` or a setuid helper. No desktop launcher invokes a transitional graphical command.

Leave `SYNCJETTY_WORKSPACE_BACKEND` unset for Electron's automatic desktop selection. For explicit desktop acceptance, use `SYNCJETTY_WORKSPACE_BACKEND=wayland syncjetty settings` or `SYNCJETTY_WORKSPACE_BACKEND=x11 syncjetty settings`; the latter requires an available X11 server (including XWayland). Other values, including an empty value, are rejected with an actionable error. Native renderer accessibility is enabled for both backends; this alone does not establish an assistive-technology acceptance pass.

Staging requires a new absolute destination and fails rather than overwriting it. It does not install into the live filesystem, enable/start/stop a service, change MIME defaults, register a GIO module, mount a drive or modify desktop preferences. Optional user-unit/browser-link resources are stored inertly in `usr/share/syncjetty/integrations`. GIO remains a separate explicit opt-in build/install using `gio/build.sh` and `gio/install.sh`. The normal application desktop entry is included, but no autostart entry is created.

## Build an archive without installing

From the repository root, with dependencies already installed:

```sh
makepkg
```

This produces `syncjetty-*.pkg.tar.zst`. Build/staging outputs default to `target/makepkg/syncjetty/`, keeping makepkg cleanup away from the Rust `src/` tree; a separately configured `BUILDDIR` is respected. Repackage existing build outputs with `makepkg --repackage --force`. Neither command installs dependencies or the package, publishes anything, or enables integrations. The recipe builds the selected local checkout with locked Rust/frontend dependencies, not an arbitrary downloaded branch.

## Explicit rootless installation and rollback

The existing opt-in installer now requires both the engine and real Forge bundle:

```sh
sh packaging/install-user-service.sh \
  "$(realpath target/release/syncjetty)" \
  "$(realpath graphical/out/syncjetty-workspace-linux-x64)"
```

This is an installation command, unlike the staging commands above; run it only when explicitly choosing a user install. It writes the engine and complete bundle under `~/.local/lib/syncjetty/`, links `~/.local/bin/syncjetty`, and writes the existing safe user unit. It neither enables nor starts/stops the unit and does not change default applications or portal preferences. It refuses to overwrite an existing bundle. Before replacing or rolling back an installation, safely Quit the daemon, resolve any busy-mount refusal, and move the old installation aside; retain it until the replacement is accepted. Never force-unmount or rewrite/remove account state, credentials, caches or retained pending bytes as part of package rollback.

Maintain Electron/Chromium security updates by updating the exact runtime pin and lockfile, rebuilding, and repeating installed desktop acceptance on Wayland and X11. A staged/package archive alone is not evidence that mounted flows, supported desktop preference sources or assistive technology passed acceptance.
