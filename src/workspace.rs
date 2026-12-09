//! Narrow graphical transport: the daemon remains the only state/lifecycle authority.
use crate::{Account, AuthorizationOperation, AuthorizationOutcome, CacheUsage, Command, ContentState, Identity, MountState, PinState, Snapshot, UploadState, ipc::Client};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{os::unix::process::CommandExt, process::Stdio};
use gtk::{gio, glib::{self, variant::ToVariant}};
use std::{collections::HashMap, io::Write, path::PathBuf};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_ERRORS: usize = 20;
const MAX_ERROR_BYTES: usize = 1024;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status,
    Legacy { account_id: Option<String>, problem: LegacyProblem },
    ReserveSetup,
    Connect { operation_id: String },
    CancelSetup { operation_id: String },
    Activate { account_id: String, mount_path: std::path::PathBuf, cache_value: String, cache_unit: CacheUnit, accept_deletion: bool },
    Preferences,
    SavePreferences { choices: Choices },
    SetPaused { account_id: String, paused: bool },
    SetOffline { account_id: String, offline: bool },
    SyncNow { account_id: String },
    Reconnect { account_id: String },
    CancelReconnect { account_id: String, operation_id: String },
    Mount { account_id: String },
    Unmount { account_id: String },
    OpenStorage { account_id: String },
    Quit,
}

#[derive(Deserialize)]
enum CacheUnit { B, KiB, MiB, GiB, TiB }

impl CacheUnit {
    fn bytes(self, value: &str) -> Result<u64> {
        let multiplier = match self { Self::B => 1, Self::KiB => 1 << 10, Self::MiB => 1 << 20, Self::GiB => 1 << 30, Self::TiB => 1 << 40 };
        let bytes = value.trim().parse::<u64>().ok().and_then(|value| value.checked_mul(multiplier));
        bytes.filter(|value| *value > 0 && *value <= i64::MAX as u64)
            .context("Cache budget must be a positive whole number in B, KiB, MiB, GiB or TiB, within the supported byte range")
    }
}

// These are the explicit targets implemented by settings::run_targeted. Other
// notification kinds merely fall through to status; they are not deep links.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyProblem { Account, Authentication, Conflict, Scope, Name }

impl LegacyProblem {
    fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account", Self::Authentication => "authentication",
            Self::Conflict => "conflict", Self::Scope => "scope", Self::Name => "name",
        }
    }
}

#[derive(Serialize)]
struct Health<'a> {
    accounts: Vec<HealthAccount<'a>>,
    authorizing: bool,
    authorization_operation: &'a Option<AuthorizationOperation>,
    authorization_outcomes: &'a [AuthorizationOutcome],
    notice: &'a Option<String>,
}

#[derive(Serialize)]
struct HealthAccount<'a> {
    identity: &'a Identity,
    activated: bool,
    mount: &'a MountState,
    mount_path: &'a std::path::Path,
    needs_reconnect: bool,
    paused: bool,
    work_offline: bool,
    checking: bool,
    last_successful_check: Option<u64>,
    check_error: &'a Option<String>,
    pending_uploads: usize,
    pending_conflicts: usize,
    held_operations: usize,
    errors: Vec<String>,
    cache_usage: &'a CacheUsage,
}

impl<'a> Health<'a> {
    fn project(snapshot: &'a Snapshot) -> Self {
        Self {
            accounts: snapshot.accounts.iter().map(|account| HealthAccount::project(account, snapshot)).collect(),
            authorizing: snapshot.authorizing,
            authorization_operation: &snapshot.authorization_operation,
            authorization_outcomes: &snapshot.authorization_outcomes,
            notice: &snapshot.notice,
        }
    }
}

fn add_error(errors: &mut Vec<String>, prefix: &str, reason: &str) {
    if errors.len() == MAX_ERRORS { return; }
    let mut error = String::with_capacity((prefix.len() + reason.len()).min(MAX_ERROR_BYTES));
    for part in [prefix, reason] {
        let remaining = MAX_ERROR_BYTES - error.len();
        let mut end = part.len().min(remaining);
        while !part.is_char_boundary(end) { end -= 1; }
        error.push_str(&part[..end]);
        if end < part.len() { break; }
    }
    if !errors.contains(&error) { errors.push(error); }
}

impl<'a> HealthAccount<'a> {
    fn project(account: &'a Account, snapshot: &'a Snapshot) -> Self {
        let mut errors = Vec::new();
        if let MountState::Failed(reason) = &account.mount { add_error(&mut errors, "Mount: ", reason); }
        if let Some(reason) = snapshot.drive_unmount_errors.get(&account.identity.id) { add_error(&mut errors, "Safe unmount: ", reason); }
        if let Some(reason) = &account.check_error { add_error(&mut errors, "Metadata check: ", reason); }
        if let Some(reason) = &account.shared_drive_error { add_error(&mut errors, "Shared Drives: ", reason); }
        if let Some(reason) = &snapshot.drive_presentation_error { add_error(&mut errors, "Desktop devices: ", reason); }
        for conflict in &account.conflicts { add_error(&mut errors, "Conflict: ", &conflict.reason); }
        for upload in &account.uploads {
            if let UploadState::Failed(reason) = &upload.state { add_error(&mut errors, "Upload: ", reason); }
        }
        for change in &account.namespace_changes {
            if let Some(reason) = &change.error { add_error(&mut errors, "Pending operation: ", reason); }
        }
        // Hash-map iteration order is deliberately irrelevant to the count.
        for reason in account.discovery_holds.values() { add_error(&mut errors, "Discovery held: ", reason); }
        let mut unsafe_names = 0;
        for listing in &account.listings {
            for entry in &listing.entries {
                if let Some(reason) = account.entry_name_problem(listing, entry) {
                    unsafe_names += 1;
                    add_error(&mut errors, "", reason);
                }
            }
        }
        for download in &account.downloads {
            if let ContentState::Failed(reason) = &download.state { add_error(&mut errors, "Download: ", reason); }
        }
        for pin in &account.pins {
            if let PinState::Error(reason) = &pin.state { add_error(&mut errors, "Offline availability: ", reason); }
            if let Some(progress) = &pin.progress {
                for exception in &progress.exceptions { add_error(&mut errors, "Offline exception: ", &exception.reason); }
            }
        }
        for reason in account.shortcut_errors.values() { add_error(&mut errors, "Shortcut: ", reason); }
        Self {
            identity: &account.identity, activated: account.activated, mount: &account.mount,
            mount_path: &account.mount_path, needs_reconnect: account.needs_reconnect,
            paused: account.paused, work_offline: account.work_offline, checking: account.checking,
            last_successful_check: account.last_successful_check, check_error: &account.check_error,
            pending_uploads: account.uploads.iter().filter(|upload| upload.state != UploadState::Uploaded).count(),
            pending_conflicts: account.conflicts.len(),
            // Records, not distinct files: namespace intents, held scopes and
            // unsafe exposed names. A held scope does not count every child.
            held_operations: account.namespace_changes.len() + account.discovery_holds.len() + unsafe_names,
            errors, cache_usage: &account.cache_usage,
        }
    }
}

#[derive(Serialize)]
struct Success<T> { ok: T }
#[derive(Serialize)]
struct Failure { error: String }

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Appearance { System, Light, Dark }

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Accent { Indigo, Blue, Teal, Green, Rose, Amber }

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AccentSource { System, Manual }

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choices { appearance: Appearance, accent: AccentSource, last_manual_accent: Accent }

impl Default for Choices {
    fn default() -> Self {
        Self { appearance: Appearance::System, accent: AccentSource::System, last_manual_accent: Accent::Indigo }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreferenceFile { version: u32, choices: Choices }

struct Preferences { choices: Choices, load_error: Option<String> }

#[derive(Default)]
struct Desktop { dark: Option<bool>, accent: Option<Accent> }

#[derive(Serialize)]
struct PreferenceView {
    choices: Choices,
    dark: bool,
    effective_accent: Accent,
    appearance_label: String,
    accent_label: String,
    load_error: Option<String>,
}

impl Accent {
    fn name(self) -> &'static str {
        match self { Self::Indigo => "Indigo", Self::Blue => "Blue", Self::Teal => "Teal", Self::Green => "Green", Self::Rose => "Rose", Self::Amber => "Amber" }
    }
}

// Oklab Euclidean distance, in a fixed order for deterministic ties. Both the
// light and dark approved tones represent each name, so either desktop tone
// maps to its name without lightness overwhelming perceptual hue distance.
fn oklab(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
     1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
     0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s]
}

fn nearest_accent(rgb: [f64; 3]) -> Option<Accent> {
    if rgb.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v)) { return None; }
    let input = oklab(rgb);
    let tones = [
        (Accent::Indigo, [0x4f, 0x46, 0xa5], [0xc6, 0xbf, 0xff]),
        (Accent::Blue, [0x18, 0x5b, 0x9d], [0xa0, 0xca, 0xff]),
        (Accent::Teal, [0x00, 0x6b, 0x60], [0x82, 0xd5, 0xc6]),
        (Accent::Green, [0x38, 0x68, 0x3d], [0xa0, 0xd4, 0xa0]),
        (Accent::Rose, [0x98, 0x41, 0x67], [0xff, 0xb0, 0xd1]),
        (Accent::Amber, [0x7c, 0x57, 0x00], [0xf4, 0xc4, 0x59]),
    ];
    let mut best = (f64::INFINITY, Accent::Indigo);
    for (name, light, dark) in tones {
        for tone in [light, dark] {
            let lab = oklab(tone.map(|v| f64::from(v) / 255.0));
            let distance = input.iter().zip(lab).map(|(a, b)| (a - b).powi(2)).sum::<f64>();
            if distance < best.0 { best = (distance, name); }
        }
    }
    Some(best.1)
}

fn desktop_preferences() -> Desktop {
    // ReadAll is the read-only portal boundary. Do not autostart a missing
    // provider, write desktop configuration, or reuse colors after owner loss.
    let read = || -> Option<Desktop> {
        let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).ok()?;
        let reply = bus.call_sync(Some("org.freedesktop.portal.Desktop"), "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings", "ReadAll", Some(&(vec!["org.freedesktop.appearance"],).to_variant()),
            None, gio::DBusCallFlags::NO_AUTO_START, 500, None::<&gio::Cancellable>).ok()?;
        let (namespaces,) = reply.get::<(HashMap<String, HashMap<String, glib::Variant>>,)>()?;
        let appearance = namespaces.get("org.freedesktop.appearance")?;
        let dark = match appearance.get("color-scheme").and_then(|v| v.get::<u32>()) {
            Some(1) => Some(true), Some(2) => Some(false), _ => None,
        };
        let accent = appearance.get("accent-color").and_then(|v| v.get::<(f64, f64, f64)>())
            .and_then(|(r, g, b)| nearest_accent([r, g, b]));
        Some(Desktop { dark, accent })
    };
    read().unwrap_or_default()
}

fn preference_path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(value) => { let path = PathBuf::from(value); ensure!(path.is_absolute(), "XDG_CONFIG_HOME must be absolute"); path }
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is unavailable")?).join(".config"),
    };
    Ok(base.join("syncjetty/appearance.json"))
}

impl Preferences {
    fn load() -> Self {
        let load = || -> Result<Choices> {
            let path = preference_path()?;
            let file = match std::fs::File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Choices::default()),
                Err(error) => return Err(error.into()),
            };
            let stored: PreferenceFile = serde_json::from_reader(file)?;
            ensure!(stored.version == 1, "Unsupported appearance preference version {}", stored.version);
            Ok(stored.choices)
        };
        match load() {
            Ok(choices) => Self { choices, load_error: None },
            Err(error) => Self { choices: Choices::default(), load_error: Some(format!("Could not load preferences: {error:#}. Using System choices until you explicitly save.")) },
        }
    }

    fn save(&mut self, choices: Choices) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let failure = "Could not save preferences. Previous saved preferences remain; changes were reverted. Check configuration directory permissions and retry";
        let path = preference_path().context(failure)?;
        let directory = path.parent().context("Preference directory unavailable").context(failure)?;
        std::fs::create_dir_all(directory).context(failure)?;
        let directory_handle = std::fs::File::open(directory).context(failure)?;
        let temporary = directory.join(format!(".appearance-{}-{:016x}.tmp", std::process::id(), rand::random::<u64>()));
        let result = (|| -> Result<()> {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
            serde_json::to_writer(&mut file, &PreferenceFile { version: 1, choices })?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            std::fs::rename(&temporary, &path)?;
            Ok(())
        })();
        if result.is_err() { let _ = std::fs::remove_file(&temporary); }
        result.context("Could not save preferences. Previous saved preferences remain; changes were reverted. Check configuration directory permissions and retry")?;
        self.choices = choices;
        // A post-rename sync failure cannot truthfully claim rollback. Keep the
        // committed choice and explicitly qualify crash durability instead.
        self.load_error = directory_handle.sync_all().err().map(|error|
            format!("Preferences were written, but directory durability could not be confirmed: {error}. These choices are active; storage failure may affect recovery after a crash."));
        Ok(())
    }

    async fn view(&self) -> Result<PreferenceView> {
        let desktop = tokio::task::spawn_blocking(desktop_preferences).await?;
        let (dark, appearance_label) = match self.choices.appearance {
            Appearance::Light => (false, "Light — manual"),
            Appearance::Dark => (true, "Dark — manual"),
            Appearance::System => match desktop.dark {
                Some(true) => (true, "Dark — following system"), Some(false) => (false, "Light — following system"),
                None => (false, "Light — app fallback; system appearance unavailable"),
            },
        };
        let (effective_accent, accent_label) = match self.choices.accent {
            AccentSource::Manual => (self.choices.last_manual_accent, format!("{} — manual", self.choices.last_manual_accent.name())),
            AccentSource::System => match desktop.accent {
                Some(accent) => (accent, format!("System accent mapped to {}", accent.name())),
                None => (Accent::Indigo, "System accent unavailable; using Indigo — app default.".into()),
            },
        };
        Ok(PreferenceView { choices: self.choices, dark, effective_accent, appearance_label: appearance_label.into(), accent_label, load_error: self.load_error.clone() })
    }
}

async fn dispatch(client: &Client, request: Request, startup_attempted: &mut bool, preferences: &mut Preferences) -> Result<Vec<u8>> {
    match request {
        Request::Preferences => Ok(serde_json::to_vec(&Success { ok: preferences.view().await? })?),
        Request::SavePreferences { choices } => {
            preferences.save(choices)?;
            Ok(serde_json::to_vec(&Success { ok: preferences.view().await? })?)
        }
        Request::Status => {
            let snapshot = if !*startup_attempted {
                *startup_attempted = true;
                client.ensure_running().await?
            } else {
                client.request(Command::Snapshot).await?
            };
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::ReserveSetup => {
            // Reservation starts no browser work. The host retains this receipt
            // before a separate Connect can be accepted by the daemon.
            let snapshot = client.request(Command::ReserveAuthorization { reconnect: None }).await?;
            let operation = snapshot.authorization_reservation.as_ref().context("Engine did not reserve Google sign-in; no connection was started")?;
            #[derive(Serialize)]
            struct Reservation<'a> { operation_id: &'a str }
            Ok(serde_json::to_vec(&Success { ok: Reservation { operation_id: &operation.id } })?)
        }
        Request::Connect { operation_id } => {
            let snapshot = client.request(Command::ConnectAuthorization { operation_id, reconnect: None }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::CancelSetup { operation_id } => {
            // The exact receipt fences delayed Connect and waits for publication
            // even when a prior helper lost the acceptance response.
            let snapshot = client.request(Command::CancelAuthorizationAttempt { operation_id, reconnect: None }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::Activate { account_id, mount_path, cache_value, cache_unit, accept_deletion } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account is no longer connected; setup has not activated another identity")?;
            ensure!(!matches!(account.mount, MountState::Mounted | MountState::Mounting), "Safely unmount this account before reviewing its location again");
            let snapshot = client.request(Command::Activate { account_id, mount_path, cache_bytes: cache_unit.bytes(&cache_value)?, accept_deletion }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::Reconnect { account_id } => {
            let snapshot = client.request(Command::Connect { reconnect: Some(account_id) }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::CancelReconnect { account_id, operation_id } => {
            let snapshot = client.request(Command::CancelAuthorization { operation_id, reconnect: Some(account_id) }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        request @ (Request::SetPaused { .. } | Request::SetOffline { .. } | Request::SyncNow { .. }
            | Request::Mount { .. } | Request::Unmount { .. } | Request::OpenStorage { .. }) => {
            let command = match request {
                Request::SetPaused { account_id, paused } => Command::SetPaused { account_id, paused },
                Request::SetOffline { account_id, offline } => Command::SetOffline { account_id, offline },
                Request::SyncNow { account_id } => Command::SyncNow { account_id },
                Request::Mount { account_id } => Command::Mount { account_id },
                Request::Unmount { account_id } => Command::Unmount { account_id },
                Request::OpenStorage { account_id } => Command::OpenStorage { account_id },
                _ => unreachable!(),
            };
            let snapshot = client.request(command).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::Legacy { account_id, problem } => {
            ensure!(account_id.is_some() || matches!(problem, LegacyProblem::Account), "An account target is required for this legacy problem");
            if let Some(id) = &account_id {
                let snapshot = client.request(Command::Snapshot).await?;
                ensure!(snapshot.accounts.iter().any(|account| account.identity.id == *id), "Account is no longer connected; no account was changed");
            }
            let mut command = std::process::Command::new(std::env::current_exe()?);
            command.arg("settings");
            if let Some(id) = account_id { command.arg("--account").arg(id).arg("--problem").arg(problem.as_str()); }
            let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit())
                .process_group(0).spawn().context("Launch legacy graphical settings")?;
            // Settings is a separate lifetime owner, never a bridge-owned child.
            std::thread::spawn(move || { let _ = child.wait(); });
            Ok(serde_json::to_vec(&Success { ok: () })?)
        }
        Request::Quit => {
            // Lifecycle framing waits for the real safe-stop acknowledgement;
            // refusal is returned and leaves this bridge available for retry.
            client.request(Command::Quit).await?;
            Ok(serde_json::to_vec(&Success { ok: () })?)
        }
    }
}

enum Line { End, Request, TooLong }

async fn read_line(reader: &mut (impl AsyncBufRead + Unpin), line: &mut Vec<u8>) -> Result<Line> {
    line.clear();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if oversized { Line::TooLong } else if line.is_empty() { Line::End } else { Line::Request });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let bytes = newline.unwrap_or(available.len());
        if !oversized {
            if line.len() + bytes > MAX_REQUEST_BYTES { oversized = true; line.clear(); }
            else { line.extend_from_slice(&available[..bytes]); }
        }
        reader.consume(bytes + usize::from(newline.is_some()));
        if newline.is_some() { return Ok(if oversized { Line::TooLong } else { Line::Request }); }
    }
}

/// One allowlisted request and response per line; malformed/failed requests do
/// not terminate the session. Oversized lines are drained without buffering.
pub async fn bridge(client: Client) -> Result<()> {
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut line = Vec::new();
    // Start-or-attach only once. Subsequent loss is a real connection error,
    // never an empty account list or a silently restarted daemon.
    let mut startup_attempted = false;
    let mut preferences = Preferences::load();
    loop {
        let result = match read_line(&mut reader, &mut line).await? {
            Line::End => return Ok(()),
            Line::TooLong => Err(anyhow::anyhow!("Workspace request exceeds {MAX_REQUEST_BYTES} bytes")),
            Line::Request => match serde_json::from_slice::<Request>(&line) {
                Ok(request) => dispatch(&client, request, &mut startup_attempted, &mut preferences).await,
                Err(error) => Err(error).context("Invalid workspace request"),
            },
        };
        let response = match result {
            Ok(response) => response,
            Err(error) => serde_json::to_vec(&Failure { error: format!("{error:#}") })?,
        };
        output.write_all(&response).await?;
        output.write_all(b"\n").await?;
        output.flush().await?;
    }
}

/// Explicit staged graphical entry. Default settings/tray/notification routing
/// remains unchanged until the coordinated migration cutover.
pub fn launch() -> Result<()> {
    let engine = std::env::current_exe().context("Locate the Syncjetty engine")?;
    let bundle = engine.parent().context("Locate installed graphical bundle")?
        .join("syncjetty-workspace/syncjetty-workspace");
    let error = std::process::Command::new(&bundle).arg("--engine").arg(&engine).exec();
    Err(error).with_context(|| format!("Launch graphical workspace at {}. Install the graphical bundle alongside syncjetty; for source development follow README's explicit frontend launch command", bundle.display()))
}
