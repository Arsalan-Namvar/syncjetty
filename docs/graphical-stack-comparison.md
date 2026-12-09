# Graphical stack comparison

Research date: 2026-12-08. Scope: [#85](https://github.com/Arsalan-Namvar/syncjetty/issues/85), the graphical-stack gate under [#83](https://github.com/Arsalan-Namvar/syncjetty/issues/83). This document preserves the **pre-approval comparison**, not installed-application or runtime verification. The subsequent [gate record](graphical-stack-gate.md) contains the observed disposable tracer evidence and explicit approval of Electron + Angular Material M3 and the guarded production-migration plan. **[INFERENCE]** marks engineering judgments and proposed implementation decisions rather than upstream guarantees.

The approved [Material workspace interaction contract](ui-interaction-contract.md) and [design brief](ui-design-brief.md) are the specification, not options to reopen. Revised A, “LESS IS MORE,” the account-health emphasis, neutral surfaces, named accents, focus behavior, and safety semantics remain fixed. Material does not mandate Flutter, and the current GTK dependency does not mandate retaining GTK.

## Recommendation and decision rule

**[INFERENCE] Recommend proving a locally bundled Material web frontend in Electron first.** A controlled Chromium renderer, HTML semantics and reflow, established desktop automation, and a narrow IPC adapter make it a practical candidate for the approved workspace. This is a trade for a larger runtime and responsibility for Chromium/Node/Electron security updates, not a measured performance or package-size advantage. Electron's own security guidance explicitly assigns those updates and dependency review to the application publisher. [E1]

Separate the **renderer/shell choice** from the **component-library choice**:

- **[INFERENCE] Prefer evaluating Angular Material's current Material 3 implementation for production components.** It exposes color, typography and density tokens and includes dialog/focus infrastructure. Neutral surface overrides and the exact six approved accent tones must be demonstrated, not assumed from a generated theme. Angular adds a framework, Sass/TypeScript tooling, and a release/migration obligation; that is an explicit cost, not a free extension of a small HTML tracer. [W1–W3]
- Google's `@material/web` implements Material 3 web components, but its upstream README explicitly says **maintenance mode pending new maintainers**. It is not a maintenance-neutral production default. An HTML/CSS or `@material/web` tracer can establish shell/daemon viability; it cannot establish that Angular Material, or a handwritten replacement component set, satisfies production accessibility and maintenance requirements. [W4]
- **[INFERENCE] Do not ship a new handwritten Material widget library as an unnoticed consequence of prototyping.** If the tracer uses native HTML controls, record which production component questions remain unproved. Before approving a component selection, demonstrate representative buttons, radios, search, selectable rows, progress/status, and confirmation with the selected library.

**[INFERENCE] Tauri 2 is the strongest competing shell**, particularly if avoiding a bundled Chromium runtime and reusing Rust IPC code outweigh renderer consistency. Its Linux WebKitGTK dependency and system-webview update/compatibility matrix must be exercised before preferring it. Missing WebKit build dependencies are an environment prerequisite, not evidence that Tauri fails. Flutter is a credible first-party Material implementation but introduces Dart and a second native application toolchain; it does not eliminate Linux preference or accessibility work. Retained GTK remains a viable lower-integration-risk alternative, but requires deliberate Material implementation rather than adopting Adwaita as a redesign. [T1, T2, F1, G1]

The recommendation becomes a stack decision only after all of the following:

1. A separate disposable-branch tracer displays real controlled-account public daemon state and performs one safe account-targeted action. Before/after public state establishes the intended account changed and another account did not.
2. The actual candidate consumes controlled desktop appearance/accent inputs, handles change/unavailability, exposes usable keyboard/accessibility controls, and renders using both native Wayland and the X11 backend. XWayland evidence is labelled XWayland, not standalone Xorg.
3. Evidence identifies exact candidate/component/runtime versions, launch commands, captures, failures, and missing prerequisites. A skip, DOM snapshot, source inspection, or browser-only prototype is not an installed native acceptance pass.
4. The user explicitly approves the stack **and** the production migration/cutover plan. Until then the production entry points, Rust engine, TUI layout, and shipping GTK implementation remain unchanged.

This research does not mark any of those checks passed or the gate approved.

## Non-negotiable product and engine constraints

[ADRs 0001](adr/0001-native-drive-reconciliation.md), [0002](adr/0002-permanent-automatic-deletions.md), [0003](adr/0003-streaming-only-desktop-product.md), [0004](adr/0004-durable-offline-streamed-filesystem.md), and [0005](adr/0005-hold-remote-folder-deletions.md), together with the [glossary](../GLOSSARY.md), remain authoritative:

- The existing Rust daemon owns provider access, credentials, mounts, durable local work, pin/cache decisions, pending work, revision-bound conflict validation, activation/disconnect, and safe shutdown. No frontend calls Drive, reads tokens, edits the database, manipulates FUSE mounts, or decides a conflict is still current.
- The GUI is a consumer of account/item identities and public commands, not a second synchronization engine. A duplicate filename never supplies identity; all-account results carry the result's actual account. Selection is inspection, not an operation.
- Local save, metadata-check success, requested pin, and recovery export are not cloud completion. Pause is not Work offline. Resume does not permit networking when Work offline remains on.
- Ordinary-file permanent deletion policy does not become Trash. Remote folder deletion remains visibly held even after a conflict choice. Activation/disconnect review and busy-unmount refusal cannot be weakened to fit a shell's default lifecycle.
- Closing a window may stop the graphical process, but leaves the daemon running. Explicit Quit requests engine-owned safe shutdown and keeps a visible refusal if busy. No shell teardown, child-process cleanup, or updater may force-unmount or discard retained work.
- The first release targets Arch Linux x86-64/systemd, Wayland and X11. Existing file-manager/GIO integration and the tray remain consumers of the same engine; graphical migration does not replace them with a browser filesystem or duplicate tray controller.

## Candidate comparison

The table summarizes **documented capabilities and engineering judgments**, not measured results. All candidates still need application-level accessibility, state, preference and lifecycle acceptance.

| Criterion | Retained GTK4 / gtk-rs | Material web + Electron | Material web + Tauri 2 | Flutter Linux | Qt Quick Controls Material |
| --- | --- | --- | --- | --- | --- |
| Approved Material composition | Standard buttons, lists, panes and dialogs are available; Material geometry, tokens, state styling and reflow are application work. GTK CSS is not browser CSS. [G1] | HTML/CSS maps naturally to rail/split-pane and constrained reflow; Angular Material M3 supplies controls and tokens, not the finished workspace. [W1] | Same frontend possibilities, but WebKitGTK must support the chosen CSS/component versions; Chromium browser evidence does not establish that. [T1, T2] | First-party Material 3 widgets, enabled by default since Flutter 3.16; explicit neutral surfaces and approved tones still required. [F1] | A real cross-platform Material style, including dense desktop variant, theme/accent and rounded controls; exact approved M3 composition still requires inspection. [Q1] |
| Appearance and accent | GTK integrates with desktop settings; optional libadwaita exposes scheme/accent support and changes. Libadwaita is not currently implied by the GTK dependency and its visual language is not Material. [G2] | `nativeTheme` exposes scheme changes; current `systemPreferences` documents a Linux accent-change event. Neither a dark boolean nor a color alone proves an available desktop preference. Use the explicit provider policy below. [E2, E3] | Native Rust can consume portal settings and publish resolved preferences to the frontend. The webview itself is not a complete portal-accent adapter. [T1, P1] | `ThemeMode.system` selects brightness-based themes; Linux settings integration supplies scaling/contrast/motion inputs, but is not a complete six-accent/provider-presence implementation. [F2, F3] | Theme/accent properties and `System` theme exist; do not assume the desktop highlight color is an explicitly exposed system accent or that the Material style inherits all Plasma preferences. [Q1, P1] |
| Accessibility and keyboard | GTK exposes widget roles/properties/states through AT-SPI. Custom drawing or replacing widgets transfers semantics/focus work to the app. [G3] | HTML/ARIA and Chromium accessibility; Angular CDK offers focus trapping, list keyboard helpers and announcements. Native Linux AT-SPI/Orca must still be checked. [E4, W2] | HTML/ARIA through system WebKitGTK; requires its own AT-SPI/Orca evidence, not Electron's accessibility result. [T1] | Semantics and framework accessibility support; upstream includes Linux/Orca guidance. Keyboard order, large text, selected rows and announcements still need real Linux evidence. [F4] | Built-in control keyboard support plus QML `Accessible` metadata; custom list/detail semantics and Linux bridge still require proof. [Q2] |
| Existing Rust daemon integration | Already Rust; can reuse `ipc::Client` without another serialization language. Existing dependencies do not prove revised UI fitness. | Main process or a narrow Rust helper connects to existing Unix IPC; renderer gets a constrained preload interface, not Node or raw daemon authority. | Rust host can reuse `ipc::Client`; Tauri host is still only a graphical adapter, not the daemon. Commands/capabilities require deliberate restriction. [T1, T3] | Dart can implement the existing protocol or use a narrow native adapter. In-process engine FFI is unnecessary and risks merging lifetimes. | Qt host can consume Unix IPC; a Rust/Qt bridge is optional, not permission to move engine authority into QML. |
| Build/runtime | Existing Cargo/GTK4 path; depends on system GTK and associated libraries. Material customization is maintained here. | Node/npm toolchain plus Rust engine, bundled Electron/Chromium/Node and frontend assets; renderer versions travel with releases. [E1, E5] | Rust plus frontend toolchain and Linux WebKitGTK 4.1/system dependencies; smaller bundled runtime does not mean zero native dependencies. [T1, T2] | Flutter/Dart SDK plus clang, CMake, Ninja, pkg-config, GTK3 development support; release bundle includes engine/assets and relies on OS libraries. [F5, F6] | Qt/QML tooling and runtime/platform plugins; dynamic packaging and Qt/module licensing need explicit treatment. [Q3, Q4] |
| Maintenance trade | Least language/toolchain expansion; highest direct Material styling burden of these established toolkits. **[INFERENCE]** | Framework/component upgrades plus rapid security release work; broad renderer/tooling consistency in exchange for bundled runtime footprint. **[INFERENCE]** | Rust integration advantage, but distro WebKit variations and Rust/webview/plugin updates become a tested matrix. **[INFERENCE]** | First-party Material advantage, but Dart/native plugins plus Rust must be maintained; no demonstrated project expertise or local acceptance implied. **[INFERENCE]** | Material alternative with desktop controls, but another runtime/language and licensing/package surface; no demonstrated advantage sufficient to prioritize it over the web tracer. **[INFERENCE]** |

### Approved components, not just a themed demo

**[INFERENCE]** These are the representative implementation obligations for each serious candidate:

| Contract element | What must be demonstrated |
| --- | --- |
| All-account health / account workspace | Stable account rail and clear return to All accounts; prominent health summary only where approved, compact status strip in task views; neutral rounded grouping, no dashboard redesign. |
| Files and Pending work | Bounded/paged results, programmatic selected state, labels and explicit scope/discovery qualification; persistent list/detail at wide widths and ordered stacking below 850px. Long identities must wrap. Rendering virtualization must not remove focus or make selected detail unreachable. |
| Version comparison and confirmation | Side labels when stacked at 520px; no preselected conflict choice; distinct confirmation with title/Cancel focus, focus containment, Escape and restoration; stale local or remote version invalidates consent through the engine. A library's default first-tabbable focus is insufficient if destructive. Angular Material explicitly provides configurable autofocus and restoration, not the application policy. [W3] |
| Guided activation and disconnect | Labelled fields, unchecked acknowledgement, retained review context on errors, readable permanent-deletion/export consequences, reachable final actions at constrained heights. Not a generic success toast or filesystem chooser standing in for validation. |
| App preferences and all future dialogs | Independent appearance/accent sources, six named radio swatches, visible system/fallback explanation, live token updates without replacing the workspace or stealing focus; failures never masquerade as saved preferences. |
| Status and motion | Blue uploads, rose conflicts, amber held work and green offline availability retain words/markers. Accent cannot recolor warning/error semantics. Disable theme transitions; remove default dialog/ripple/navigation motion where it conflicts with the approved limit and reduced-motion behavior. |

GTK4 can implement these with retained widgets and application styling; an unrelated Material GTK theme is not evidence that all widgets and accessibility states comply. Flutter/Qt's Material label is likewise not proof of the approved neutral-surface palette or constrained composition. Angular Material density values can shrink controls; its own documentation warns that denser settings can reduce accessibility. Preserve the contract's 40px desktop targets instead of selecting a dense preset blindly. [G1, W1, F1, Q1]

## Linux appearance, accent and accessibility limitations

### Common desktop-preference adapter

The Settings portal is a **read-only, limited setting interface**, not a full desktop palette or theme API. It specifies `org.freedesktop.appearance` keys: `color-scheme` is unsigned 0/no preference, 1/dark, 2/light; unknown values mean no preference. `accent-color` is an sRGB `(ddd)` tuple with channels in `[0,1]`; out-of-range values are unset. It also documents contrast and reduced-motion settings. Query supported keys rather than assuming every documented key exists on every installed backend. Subscribe to `SettingChanged`; tolerate unsupported reads and portal disappearance/reappearance. [P1]

**[INFERENCE] Proposed provider policy, to approve with the stack:**

1. Resolve each preference independently. Prefer the standard portal value when valid, so application behavior follows the session's configured Settings backend rather than a guessed desktop. Use the read operation supported by the installed portal (`ReadOne` where available; the older `Read` has documented nested-variant behavior). Do not require the newest interface merely for basic scheme/accent reads. [P1]
2. When a standard key is absent, allow a narrowly scoped, read-only GNOME adapter only in an identified GNOME session with the relevant installed schema/key, or a versioned documented Plasma adapter if needed. Do not select GNOME values merely because schemas exist on a Plasma/Hyprland machine. Any extra native adapter must demonstrate subscriptions and unavailable-state handling; avoid parsing arbitrary theme files.
3. No valid provider means the approved labelled fallback: Light for appearance, Indigo for accent. A present portal scheme value of 0 is **no preference**, not a failed query to override with stale lower-priority data. A boolean `shouldUseDarkColors == false` cannot distinguish explicit light, no preference, and toolkit fallback; it cannot by itself drive truthful fallback wording. [P1, E2]
4. On provider loss, discard its detected value, resolve again, and visibly identify the fallback. On return, adopt the current valid value while keeping Follow system selected. Manual appearance ignores only scheme input; manual accent ignores only accent input.
5. Keep source/availability separate from effective color. Deliver one resolved preference state to every app window, including future dialogs. Re-read after subscribing or otherwise guard the read/subscription race and service-owner replacement. Coalesce notices; never announce a background change by moving focus.

Desktop-specific constraints matter:

- **GNOME:** the upstream interface schema exposes color scheme, accent and text scaling, but presence of a schema is not proof of a user's active desktop preference. Libadwaita's `StyleManager` exposes system-support booleans and accent accessors from 1.6; using it would add a dependency and does not turn its components into Material. [P3, G2]
- **Plasma:** KDE's portal implementation publishes standard scheme/accent settings and subscribes to palette/config changes; its accent derives from the palette highlight. That is a documented implementation path, not evidence about the user's installed version or an exact arbitrary-color preference. Consume the exposed value and report a mapped named accent. [P4]
- **Hyprland and other portal-based sessions:** `portals.conf` selects backends per interface using session/desktop configuration. A running compositor or a working screenshot portal does not imply a Settings backend or an accent key. The reviewed GTK portal source publishes standard scheme/contrast but not a standard accent in that implementation; nonstandard namespaces are not a portable accent guarantee. Do not rewrite portal configuration or desktop settings to manufacture detection. [P2, P5]
- **Electron:** current upstream documents `accent-color-changed` for Windows/Linux and `getAccentColor()`, alongside scheme events. Do not claim Linux accent is categorically unsupported; equally, those interfaces do not provide the full contract's distinction between unavailable input and an application default. Version-pin and inspect behavior; the portal policy is the proposed source of explicit availability. [E2, E3]
- **Tauri, Flutter and Qt:** access to native code or a system-theme enum makes integration possible, not automatic. The same availability, provider precedence and event-loss rules apply. CSS `prefers-color-scheme`, Flutter platform brightness, and Qt Material theme selection do not independently satisfy accent/fallback requirements. [T1, F2, Q1]

**[INFERENCE] Proposed accent mapping:** validate the exposed color before conversion; compare in a perceptual color space against fixed reference hues for Indigo, Blue, Teal, Green, Rose and Amber with deterministic tie-breaking. Keep the matched *name* stable across appearance changes and render the approved light/dark tone for that name, not the unvalidated desktop RGB. Define achromatic/unsupported handling explicitly as Indigo with the unavailable/unsupported explanation, rather than pretending gray is a detected Indigo preference. The precise metric, reference values and achromatic threshold need a small deterministic implementation decision and evidence; this research does not claim that mapping has been implemented or verified. Never regenerate all surfaces from the desktop seed color.

### Native accessibility is a separate proof

GTK documents an AT-SPI backend; Electron documents Chromium/HTML accessibility; Flutter documents framework accessibility and Linux/Orca use; Qt documents control keyboard support and `Accessible` metadata. None guarantees that Syncjetty's custom selection, live status or modal workflows are accessible. WebKitGTK/Tauri requires its own platform evidence. [G3, E4, F4, Q2]

**[INFERENCE]** Acceptance should inspect the actual app's Linux accessibility tree and operate its controls through keyboard/AT-SPI where supported, with Orca inspection for meaningful spoken names/status. DOM role locators are useful web acceptance input, but do not prove AT-SPI exposure or screen-reader announcements. A screenshot cannot prove role, focus order, selected state, polite announcements or contrast under user settings.

The portal's standardized preference set is not a cross-desktop text-size contract. Respect user text settings through an explicitly tested adapter where available, and support real application zoom/text scaling rather than assuming fixed CSS pixels follow Linux text size. Verify 200% zoom/scaled text, long Unicode identities, visible 3px focus, readable confirmation consequences and the contract's 360×640 / 640×480 cases. GTK CSS, Flutter layouts and Qt layouts do not inherit browser reflow; Electron does not inherit GNOME font scaling merely because it renders HTML. High contrast and reduced motion require candidate-specific checks; Electron documents forced-colors as driven by Windows high contrast, so it is not evidence of Linux high-contrast coverage. [P1, P3, E2]

## Practical launch, build and distribution

These are **prospective development/package recipes**, not commands executed or verified by this research and not new production entry points. Version-lock the candidate before collecting tracer evidence.

| Candidate | Development and build plan | Linux package/runtime obligations |
| --- | --- | --- |
| Retained GTK4 | Existing documented `cargo build --locked` and `syncjetty settings`; launch with `GDK_BACKEND=wayland` or `GDK_BACKEND=x11` for separate acceptance. Current manifest uses gtk-rs GTK4 0.10 with GTK 4.8 features. [R1, R2, G4] | Declare GTK4/native runtime dependencies in the Arch package. Optional libadwaita requires an explicit minimum version if its accent interfaces are used; do not silently raise the platform baseline through an unreviewed API call. |
| Electron | A separate frontend package with lockfile, `npm ci`, frontend production build, then `electron-forge start` for development and `electron-forge package --platform=linux --arch=x64` for a bundle; configured `make` produces a distributable, unlike `package` alone. These require project configuration, not just pasting the commands into the current Rust checkout. [E5] | Package locally built frontend assets/fonts/icons plus a pinned Electron runtime and the existing Rust executable. Stage an Arch package with desktop launcher and existing user-service integration; document sandbox/runtime libraries. Do not use `--no-sandbox` as the shipping solution. Avoid a system-wide Electron dependency unless accepting a separately tested renderer-version matrix. |
| Tauri 2 | Frontend lockfile/build plus Rust lockfile and `cargo tauri dev` / `cargo tauri build` after installing the CLI and Linux prerequisites. Arch prerequisites include `webkit2gtk-4.1` and other native dependencies; GTK4 availability alone is not sufficient. [T2, T4] | Prefer an Arch-native package declaring WebKitGTK and required indicator/native libraries. Tauri lists AUR, AppImage, deb, RPM and other formats, but formats do not remove engine/socket/mount integration work. Test the actual supported WebKitGTK baseline and security updates. [T4] |
| Flutter | Install/version-pin Flutter/Dart and native development tools, retrieve locked dependencies, `flutter run -d linux` and `flutter build linux --release`. Flutter's Linux setup specifies clang/CMake/Ninja/pkg-config/GTK3 development dependencies. [F5] | Ship the whole release `bundle/`, including `lib/` and `data/`, not just the executable; declare remaining OS libraries and package the Rust engine separately or alongside it. SDK availability and display-backend selection still need local evidence. [F6] |
| Qt Quick | Build a dedicated Qt/QML host with the project's chosen Qt build tooling; package required QML modules, Qt libraries, accessibility and platform plugins, then exercise Wayland and `xcb` separately. No Qt build configuration is supplied here. [Q3] | Arch-native dependencies can avoid redistributing Qt; standalone bundles must include the actual platform/QML plugins. Review applicable LGPL/GPL/commercial and third-party obligations per module; “Qt is open source” is not a sufficient license plan. [Q3, Q4] |

**[INFERENCE] Distribution recommendation:** start with a native, unsandboxed Arch package for the already specified product, with sandboxed renderers inside the shell. Preserve the current systemd user daemon, FUSE, Secret Service and external-open integration. Packaging the GUI as Flatpak/Snap or a standalone AppImage is not proof that the host daemon, private socket, FUSE mount namespace, GIO module or user-service installation works. Tauri/Electron/Flutter packaging tools solve GUI artifact assembly, not Syncjetty's complete host integration. Sandboxed background/autostart permission can also be denied; the Background portal explicitly returns separate background and autostart results. Do not advertise a sandbox format until its complete host interaction is designed and accepted. [P6]

**[INFERENCE]** Bundle frontend dependencies and fonts locally; no CDN scripts, Google Fonts request, remote hosted application or web sign-in embedded in the renderer. The existing engine retains browser OAuth. Keep daemon and graphical package protocol versions coordinated. A renderer update must not accidentally start an old engine, kill a live mount, or publish a preference migration incompatible with the installed package. Release/update tooling needs deliberate failure handling, not silent fallback to a second engine.

No startup time, memory, CPU, binary size or cross-stack performance measurements were made here. Electron includes a browser runtime; Tauri reuses a system webview; Flutter bundles its engine. Those architectural facts are not numeric benchmarks. [E1, T1, F6]

## Integration, acceptance seam and clean cutover

### Existing daemon interface

Repository inspection finds a same-user Unix control socket at `$XDG_RUNTIME_DIR/syncjetty/control.sock`, using the existing `Command`/`Snapshot` contract. Requests are bounded newline-delimited JSON; responses are JSON carried in length-prefixed chunks ending with a zero-length chunk. A response must not be mistaken for one line or one fixed-size message. Rust `Client::request` checks the daemon peer UID and preserves special lifecycle request behavior. Reuse that implementation where possible rather than independently reimplementing framing, identity checks and lifecycle timing. [R3]

**[INFERENCE] Electron plan:** renderer → allowlisted preload methods → validated main-process adapter or narrow Rust helper → existing daemon. Do not expose raw `ipcRenderer`, arbitrary command JSON, filesystem, shell execution, socket paths, or credentials to the renderer. Validate sender, request shape and stable account identity. Display provider strings as text, not executable markup. Enforce context isolation, sandboxing, no Node integration in the renderer, restrictive CSP, local resources, blocked arbitrary navigation/new windows and validated external opening. Electron's security checklist specifically requires those controls and IPC sender validation. [E1]

**[INFERENCE] Tauri plan:** webview → narrowly scoped Tauri commands → existing Rust client → daemon. Capabilities are useful least-privilege controls, but do not make insecure Rust commands safe; Tauri explicitly excludes malicious/insecure Rust and overly broad configuration from their protection. Keep arbitrary filesystem/shell/network permissions out of the webview. [T3]

**[INFERENCE]** Flutter/Qt should use the same out-of-process daemon interface, directly or through a protocol adapter; an engine-in-process FFI rewrite is neither needed nor authorized. All adapters must preserve account identities, errors, pending state and revision validation. Keep the app's public-state acceptance seam; do not substitute a frontend store, component mock, or direct database assertions for daemon evidence.

A concrete startup constraint exists: `ipc::Client::ensure_running` launches `env::current_exe()` with `daemon`. That is valid inside the current engine executable, but **not automatically valid inside a new graphical executable/helper**. **[INFERENCE]** If a new host needs start-or-attach behavior, narrowly separate the installed engine-launch operation from transport, preserving same-user ownership, locks, readiness/error reporting and independent daemon lifetime. Do not reuse the method unchanged and accidentally launch a graphical helper as the daemon. The tracer can attach to an explicitly launched isolated daemon without any production prefactor. No prefactor is authorized merely by this finding. [R3]

### Preferences and lifecycle ownership

**[INFERENCE]** Use one app-wide preference owner shared by windows, separate from Google accounts; do not put appearance into account credentials or duplicate it per renderer. A versioned configuration under `$XDG_CONFIG_HOME/syncjetty/` is a reasonable proposed location, consistent with XDG configuration semantics. Persist choices and last manual name, not detected colors. Specify atomic replacement/migration and failure rollback; do not mistake browser local storage or a plugin's generic key/value persistence for the complete approved durability contract. [P7]

**[INFERENCE]** Login startup should control the existing user-daemon integration explicitly, not register a shell as a second engine or infer opt-in from activation. Window-close cleanup must not forward Quit. Explicit Quit must wait for public engine success/refusal and preserve a visible busy/error explanation. Launcher, tray and notification entry points should open the same workspace and account/item context, without multiple controllers racing to consume destructive decisions.

### Evidence and acceptance-driver plan

**[INFERENCE]** Use the actual built candidate and existing public daemon commands/state, in isolated runtime/state directories with controlled accounts/provider and opener facilities already permitted by the parent specification. Do not point the tracer at personal accounts by default. Keep the tracer on its separate disposable branch; record immutable commit, dependency versions and exact replay commands in its evidence rather than merging prototype code into production.

- **Electron:** upstream documents WebDriver/ChromeDriver and other end-to-end automation. A desktop driver can operate real labelled DOM controls and capture the application's rendered window. Supplement it with Linux accessibility-tree/keyboard/Orca checks and native compositor evidence. Keep debug transports limited to owned test processes, not the shipping launcher. [E6]
- **Tauri:** upstream documents WebDriver options, including native `tauri-driver` on Linux and an embedded route. Choose and version-lock the driver appropriate to the exact runtime. Do not use its available command/IPC mocking features to claim real daemon acceptance. [T5]
- **GTK/Flutter/Qt:** use actual native keyboard/accessibility controls and owned-window capture. A toolkit widget test or Flutter semantic-tree test is not a substitute for its Linux embedder and daemon integration.
- For both backends, capture the same controlled scene and public before/after state around a safe selected-account action such as Pause/Resume. Verify another account remains unchanged and that Resume does not alter Work offline. Failures must remain visible, not be translated to generic success.
- Exercise controlled portal settings through the same desktop adapter used by the app: valid light/dark, each relevant accent, no preference, invalid/unavailable accent, live changes and provider loss/return. A scenario dropdown or JavaScript-assigned theme variable is only a simulation. Controlled D-Bus input does not establish installed GNOME/Plasma/Hyprland integration; record those separately.
- Record focus before/after live appearance changes, Tab/Shift-Tab order, radio arrows, Escape/modal restoration, accessible names/selected state and status announcements. A static accessibility-tree dump alone does not establish usable keyboard navigation or speech.
- Force/identify each native display backend for the pinned candidate. Electron documents Wayland restrictions on programmatic window positioning/focus/resize; acceptance should resize through actual supported window/compositor controls rather than treating a rejected resize call as a layout result. X11 through XWayland establishes that backend, not native Xorg. [E7, G4]

### Production migration, only after explicit approval

**[INFERENCE]** The clean cutover plan to approve is:

1. Agree on the exact shell/component set, preference provider policy, packaging target and evidence gaps. A shell tracer does not silently approve a new framework or a component library with unresolved maintenance risk.
2. Implement the approved workspace against existing public daemon commands, preserving bounded inventories, cancellation ordering, stale-review invalidation and engine safety. Add only the narrow public-contract/launcher/preference work actually required; do not reorganize the engine for toolkit convenience.
3. Prove the real installed app through the parent acceptance seam on supported backends/desktops, including app preferences, activation/conflict/disconnect and safe lifecycle behavior. Browser composition evidence remains useful but insufficient.
4. In a coordinated production change, route `syncjetty settings`, desktop launcher, tray and notification navigation to the selected graphical implementation. Remove the obsolete GTK graphical implementation/dependency and acceptance adapter only when their shipped replacement covers the approved behavior; retain unrelated GTK/GIO file-manager integration where still required. Do not leave a permanent toolkit-selector flag or two competing settings implementations.
5. Package coherent engine/frontend versions and define package-update rollback without weakening engine data safety. Remove disposable tracer code and development capture/debug hooks from production artifacts. Keep explicit user approval recorded separately from commits or automated passes.

Until that approval, this is a research-backed proposal, not permission to redesign, migrate production or close #85.

## Primary sources

Upstream pages and moving source branches below were consulted on the research date; they describe upstream capability, not versions installed or verified locally. Runtime evidence must pin the actual versions it uses.

### Repository authority and inspected implementation

- **R1:** [README: launch, GTK dependency and existing desktop acceptance](../README.md).
- **R2:** [Cargo manifest: current gtk-rs dependency](../Cargo.toml).
- **R3:** [Unix daemon client, framing, ownership and startup](../src/ipc.rs).

### Desktop interfaces

- **P1:** [XDG Settings portal: standardized keys, reads and change signals](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Settings.html).
- **P2:** [Portal backend selection and precedence](https://flatpak.github.io/xdg-desktop-portal/docs/portals.conf.html).
- **P3:** [GNOME interface settings schema](https://github.com/GNOME/gsettings-desktop-schemas/blob/master/schemas/org.gnome.desktop.interface.gschema.xml.in).
- **P4:** [KDE Settings portal implementation](https://invent.kde.org/plasma/xdg-desktop-portal-kde/-/raw/master/src/settings.cpp).
- **P5:** [GTK Settings portal implementation](https://github.com/flatpak/xdg-desktop-portal-gtk/blob/main/src/settings.c).
- **P6:** [Background portal: background/autostart request and results](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Background.html).
- **P7:** [XDG Base Directory Specification](https://specifications.freedesktop.org/basedir/latest/).

### GTK

- **G1:** [GTK CSS model and differences from web CSS](https://docs.gtk.org/gtk4/css-overview.html).
- **G2:** [Libadwaita StyleManager, accent support/version and properties](https://gnome.pages.gitlab.gnome.org/libadwaita/doc/main/class.StyleManager.html).
- **G3:** [GTK accessibility and AT-SPI](https://docs.gtk.org/gtk4/section-accessibility.html).
- **G4:** [GTK Wayland backend](https://docs.gtk.org/gtk4/wayland.html) and [X11 backend](https://docs.gtk.org/gtk4/x11.html).

### Material web components and framework

- **W1:** [Angular Material M3 theming, typography and density](https://material.angular.dev/guide/theming).
- **W2:** [Angular CDK accessibility implementation documentation](https://github.com/angular/components/blob/main/src/cdk/a11y/a11y.md).
- **W3:** [Angular Material dialog semantics, autofocus, restoration and animation controls](https://github.com/angular/components/blob/main/src/material/dialog/dialog.md).
- **W4:** [Material Web README and maintenance notice](https://github.com/material-components/material-web).
- **W5:** [Angular release, support and deprecation policy](https://angular.dev/reference/releases). Production selection must budget recurring supported-version migrations, not pin a framework indefinitely.

### Electron

- **E1:** [Security checklist and bundled-runtime update responsibility](https://www.electronjs.org/docs/latest/tutorial/security).
- **E2:** [nativeTheme scheme, update and contrast behavior](https://www.electronjs.org/docs/latest/api/native-theme).
- **E3:** [systemPreferences accent interfaces and platform annotations](https://www.electronjs.org/docs/latest/api/system-preferences).
- **E4:** [Accessibility](https://www.electronjs.org/docs/latest/tutorial/accessibility).
- **E5:** [Electron Forge CLI: development, package versus make](https://www.electronforge.io/cli).
- **E6:** [Electron automated testing](https://www.electronjs.org/docs/latest/tutorial/automated-testing).
- **E7:** [BrowserWindow platform notices, including Wayland restrictions](https://www.electronjs.org/docs/latest/api/browser-window).

### Tauri

- **T1:** [Architecture: Rust host, webview and message passing](https://v2.tauri.app/concept/architecture/).
- **T2:** [Linux development prerequisites, including Arch WebKitGTK](https://v2.tauri.app/start/prerequisites/).
- **T3:** [Capabilities and their security limits](https://v2.tauri.app/security/capabilities/).
- **T4:** [Build and distribution formats](https://v2.tauri.app/distribute/).
- **T5:** [WebDriver acceptance options](https://v2.tauri.app/develop/tests/webdriver/).

### Flutter

- **F1:** [First-party Material 3 migration/defaults](https://docs.flutter.dev/release/breaking-changes/material-3-migration).
- **F2:** [MaterialApp themeMode](https://api.flutter.dev/flutter/material/MaterialApp/themeMode.html).
- **F3:** [Linux settings-handler source](https://github.com/flutter/engine/blob/main/shell/platform/linux/fl_settings_handler.cc). This inspected source describes the handler, not a promise about a particular current SDK build.
- **F4:** [Accessibility guidance](https://docs.flutter.dev/ui/accessibility) and [assistive technologies, including Linux/Orca](https://docs.flutter.dev/ui/accessibility/assistive-technologies).
- **F5:** [Linux development setup](https://docs.flutter.dev/platform-integration/linux/setup).
- **F6:** [Linux build, native integration and complete release-bundle requirements](https://docs.flutter.dev/platform-integration/linux/building).

### Justified alternative: Qt Quick

- **Q1:** [Qt Quick Controls Material style and desktop density](https://doc.qt.io/qt-6/qtquickcontrols-material.html).
- **Q2:** [Qt Quick accessibility metadata and keyboard controls](https://doc.qt.io/qt-6/accessible-qtquick.html).
- **Q3:** [Qt Linux deployment and platform plugins](https://doc.qt.io/qt-6/linux-deployment.html).
- **Q4:** [Qt licensing and per-module differences](https://doc.qt.io/qt-6/licensing.html).
