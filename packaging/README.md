# Private graphical packages (Arch x86-64)

The supported graphical stack is Electron with production Angular Material assets, bundled locally beside the Rust engine. This is a private build/staging path, not an AUR release, automatic update mechanism or permission to install/publish anything.

## Prerequisites

Use an Arch x86-64 build environment with Rust 1.100.0 or newer, Node 26.14.0 and pnpm 12.27.0, plus the build/runtime packages declared in [arch/PKGBUILD](arch/PKGBUILD). Chromium needs the listed native libraries even though there is no GTK Settings implementation. GLib/GIO remains an engine dependency. Python Gtk introspection packages belong to desktop acceptance fixtures, not the application bundle.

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

The launcher uses only `syncjetty settings [--account ID] [--problem CATEGORY] [--entry ID]`. The engine discovers its sibling bundle through its resolved executable location and supplies the absolute engine path with `--engine`. Running the staged engine directly therefore exercises the installed sibling layout without installing it. A graphical session, session bus and namespace sandbox support are still required; never work around sandbox failures with `--no-sandbox` or a setuid helper. No desktop launcher invokes a transitional graphical command.

Leave `SYNCJETTY_WORKSPACE_BACKEND` unset for Electron's automatic desktop selection. For explicit desktop acceptance, use `SYNCJETTY_WORKSPACE_BACKEND=wayland syncjetty settings` or `SYNCJETTY_WORKSPACE_BACKEND=x11 syncjetty settings`; the latter requires an available X11 server (including XWayland). Other values, including an empty value, are rejected with an actionable error. Native renderer accessibility is enabled for both backends; this alone does not establish an assistive-technology acceptance pass.

Staging requires a new absolute destination and fails rather than overwriting it. It does not install into the live filesystem, enable/start/stop a service, change MIME defaults, register a GIO module, mount a drive or modify desktop preferences. Optional user-unit/browser-link resources are stored inertly in `usr/share/syncjetty/integrations`. GIO remains a separate explicit opt-in build/install using `gio/build.sh` and `gio/install.sh`. The normal application desktop entry is included, but no autostart entry is created.

## Native private archive

Run makepkg in a new private build directory, not the live system:

```sh
checkout="$PWD"
private_build=$(mktemp -d)
cp packaging/arch/PKGBUILD "$private_build/"
(cd "$private_build" && SYNCJETTY_SOURCE="$checkout" makepkg --cleanbuild)
```

This produces a local `syncjetty-private-*.pkg.tar.zst` and the same staged root inside makepkg's private src directory. It does not run pacman, install dependencies, install the resulting archive, publish or enable integrations. **Do not add `-s`/`--syncdeps` or `-i`/`--install`.** Provide prerequisites separately in an authorized build environment. The recipe reads an explicitly selected local checkout, with locked Rust/frontend dependencies; it does not fetch an arbitrary branch or declare a release-source checksum.

## Explicit rootless installation and rollback

The existing opt-in installer now requires both the engine and real Forge bundle:

```sh
sh packaging/install-user-service.sh \
  "$(realpath target/release/syncjetty)" \
  "$(realpath graphical/out/syncjetty-workspace-linux-x64)"
```

This is an installation command, unlike the staging commands above; run it only when explicitly choosing a user install. It writes the engine and complete bundle under `~/.local/lib/syncjetty/`, links `~/.local/bin/syncjetty`, and writes the existing safe user unit. It neither enables nor starts/stops the unit and does not change default applications or portal preferences. It refuses to overwrite an existing bundle. Before replacing or rolling back an installation, safely Quit the daemon, resolve any busy-mount refusal, and move the old installation aside; retain it until the replacement is accepted. Never force-unmount or rewrite/remove account state, credentials, caches or retained pending bytes as part of package rollback.

Maintain Electron/Chromium security updates by updating the exact runtime pin and lockfile, rebuilding, and repeating installed desktop acceptance on Wayland and X11. A staged/package archive alone is not evidence that mounted flows, supported desktop preference sources or assistive technology passed acceptance.
