//! Daemon-owned desktop delivery. The journal tracks delivery, never resolution.
use crate::{Command, Engine, Snapshot, UploadState, PinState, ContentState, MountState};
use gtk::{gio, glib};
use glib::variant::ToVariant;
use serde::{Deserialize, Serialize};
use std::{collections::{HashMap, HashSet}, process::Stdio, time::{Duration, Instant}};
use gio::prelude::CancellableExt;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeliveryState {
    pub status: String,
    pub problems: Vec<Problem>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Problem {
    pub key: String,
    pub account_id: String,
    pub account_email: String,
    pub kind: String,
    pub reason: String,
    pub entry_id: Option<String>,
    pub outcome: Outcome,
    #[serde(default)]
    pub native_id: Option<u32>,
    #[serde(default)]
    pub server_owner: Option<String>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome { #[default] Pending, Attempted, Accepted, Uncertain }

// Called in the same transaction as the actual engine change: even a brief
// problem is durable before delivery; a failed commit cannot invent recovery.
pub(crate) fn reconcile(snapshot: &mut Snapshot) {
    let mut previous = HashMap::<_, HashMap<_, _>>::new();
    for problem in std::mem::take(&mut snapshot.notifications.problems) {
        previous.entry(problem.account_id.clone()).or_default().insert(problem.key.clone(), problem);
    }
    let mut problems = Vec::new();
    for a in &snapshot.accounts {
        // A staged removal has safely unmounted and fenced this account. Its
        // retained state is recovery evidence, not newly actionable work.
        if snapshot.disconnect_removals.iter().any(|removal| removal.identity.id == a.identity.id) { continue; }
        let mut previous = previous.remove(&a.identity.id).unwrap_or_default();
        let mut add = |kind: &str, entry: Option<&str>, reason: &str| {
            let key = serde_json::to_string(&(&a.identity.id, kind, entry)).unwrap();
            let mut problem = previous.remove(&key).unwrap_or_else(|| Problem { key, account_id: a.identity.id.clone(), account_email: a.identity.email.clone(), kind: kind.into(), reason: reason.into(), entry_id: entry.map(str::to_owned), outcome: Outcome::Pending, native_id: None, server_owner: None });
            problem.account_email.clone_from(&a.identity.email);
            problems.push(problem);
        };
        if a.needs_reconnect { add("authentication", None, "Google authorization needs reconnection. Pending work is preserved."); }
        if a.activated && matches!(a.mount, MountState::Failed(_)) { add("mount", None, "The streamed drive could not mount. Review the approved mount location and FUSE permissions, then retry mounting this account."); }
        if snapshot.drive_unmount_errors.contains_key(&a.identity.id) {
            add("unmount", None, "Safe unmount was refused. Close this account's open files, working directories and storage opener, then retry Unmount. The drive and pending contents remain available; review account status for the exact reason.");
        }
        for conflict in &a.conflicts { add("conflict", Some(&conflict.entry_id), "Incompatible local and Drive changes need an explicit choice. Both states remain held."); }
        for upload in &a.uploads {
            if upload.write_denied || matches!(upload.state, UploadState::Failed(_)) {
                add("upload", Some(&upload.entry_id), "A local save cannot upload. Review permissions, connectivity and pending work; local bytes are retained.");
            }
        }
        for operation in &a.namespace_changes { if operation.error.is_some() { add("namespace", Some(&operation.entry_id), "A file operation is blocked. Review permissions or the pending operation; no completion is claimed."); } }
        if a.check_error.is_some() && !a.work_offline && !a.paused && !a.needs_reconnect { add("check", None, "Drive synchronization could not complete its check. Review account status and retry."); }
        if a.shared_drive_error.is_some() { add("shared-drives", None, "Shared Drive discovery is blocked. Review account access; missing storage does not authorize deletion."); }
        for scope in a.discovery_holds.keys() { add("scope", Some(scope), "Storage access or discovery is uncertain. Pending work is held, not deleted."); }
        for listing in &a.listings { for entry in &listing.entries {
            if a.entry_name_problem(listing, entry).is_some() { add("name", Some(&entry.id), "A cloud name cannot be exposed safely. Review naming conflicts and permissions in this account."); }
        } }
        for pin in &a.pins { if matches!(pin.state, PinState::Error(_)) { add("pin", Some(&pin.entry_id), "Offline availability is incomplete. Review the pin exception and retry."); } }
        for download in &a.downloads { if matches!(download.state, ContentState::Failed(_)) { add("download", Some(&download.entry_id), "A file download is blocked. Review account status and retry; partial contents are not available."); } }
        // Retry admission is not recovery. Index current work once rather than
        // rescanning every work list for each interrupted delivery identity.
        if !previous.is_empty() {
            let uploads: HashSet<_> = a.uploads.iter().filter(|u| u.state != UploadState::Uploaded).map(|u| u.entry_id.as_str()).collect();
            let namespace: HashSet<_> = a.namespace_changes.iter().map(|n| n.entry_id.as_str()).collect();
            let pins: HashSet<_> = a.pins.iter().filter(|p| !matches!(p.state, PinState::Available { .. })).map(|p| p.entry_id.as_str()).collect();
            let downloads: HashSet<_> = a.downloads.iter().filter(|d| matches!(d.state, ContentState::Downloading)).map(|d| d.entry_id.as_str()).collect();
            for old in previous.into_values() {
                let entry = old.entry_id.as_deref().unwrap_or_default();
                let pending = match old.kind.as_str() {
                    "upload" => uploads.contains(entry),
                    "namespace" => namespace.contains(entry),
                    "check" => a.checking || a.check_error.is_some(),
                    "mount" => a.activated && !matches!(a.mount, MountState::Mounted),
                    "pin" => pins.contains(entry),
                    "download" => downloads.contains(entry),
                    _ => false,
                };
                if pending { problems.push(old); }
            }
        }
    }
    snapshot.notifications.problems = problems;
}

fn account_label(email: &str) -> String {
    // Never copy provider error strings, filenames, tokens or markup into a
    // desktop notification; only a bounded escaped account label and fixed text.
    glib::markup_escape_text(&email.chars().filter(|c| !c.is_control()).take(160).collect::<String>()).into()
}
const DEST: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
fn call(connection: &gio::DBusConnection, method: &str, parameters: Option<&glib::Variant>, cancel: &gio::Cancellable) -> Result<glib::Variant, glib::Error> {
    if cancel.is_cancelled() { return Err(glib::Error::new(gio::IOErrorEnum::Cancelled, "Notification worker is stopping")); }
    connection.call_sync(Some(DEST), PATH, DEST, method, parameters, None, gio::DBusCallFlags::NO_AUTO_START, 2000, Some(cancel))
}

pub(crate) struct Service { cancel: gio::Cancellable, worker: Option<std::thread::JoinHandle<()>> }
impl Drop for Service { fn drop(&mut self) { self.cancel.cancel(); } }
impl Service {
    pub(crate) async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() { let _ = tokio::task::spawn_blocking(move || worker.join()).await; }
    }
    pub(crate) fn start(engine: Engine, settings_program: std::path::PathBuf) -> Self {
        let cancel = gio::Cancellable::new();
        let stop = cancel.clone();
        let runtime = tokio::runtime::Handle::current();
        let worker = std::thread::spawn(move || {
            let context = glib::MainContext::new();
            let context_result = context.with_thread_default(|| {
                let mut connection = None;
                let mut subscription = None;
                let mut next_retry = Instant::now();
                let routes = std::rc::Rc::new(std::cell::RefCell::new(HashMap::<u32, Problem>::new()));
                let mut last_status = String::new();
                let action_failure = std::rc::Rc::new(std::cell::Cell::new(false));
                while !stop.is_cancelled() {
                    while !stop.is_cancelled() && context.pending() { context.iteration(false); }
                    if stop.is_cancelled() { break; }
                    if connection.as_ref().is_some_and(|bus: &gio::DBusConnection| bus.is_closed()) {
                        if let (Some(bus), Some(id)) = (connection.take(), subscription.take()) { bus.signal_unsubscribe(id); }
                        routes.borrow_mut().clear();
                        next_retry = Instant::now();
                    }
                    if connection.is_none() && Instant::now() >= next_retry {
                        next_retry = Instant::now() + Duration::from_secs(30);
                        connection = gio::bus_get_sync(gio::BusType::Session, Some(&stop)).ok();
                        if let Some(bus) = &connection {
                            bus.set_exit_on_close(false);
                            let routes = routes.clone();
                            let engine = engine.clone();
                            let runtime = runtime.clone();
                            let settings_program = settings_program.clone();
                            let action_failure = action_failure.clone();
                            let stop = stop.clone();
                            subscription = Some(bus.signal_subscribe(Some(DEST), Some(DEST), Some("ActionInvoked"), Some(PATH), None, gio::DBusSignalFlags::NONE, move |bus, _, _, _, _, value| {
                                if stop.is_cancelled() { return; }
                                if let Some((id, action)) = value.get::<(u32, String)>() {
                                    if action != "review" && action != "default" { return; }
                                    let Some(problem) = routes.borrow().get(&id).cloned() else { return; };
                                    let current = runtime.block_on(engine.command(Command::Snapshot));
                                    if !current.is_ok_and(|s| s.notifications.problems.iter().any(|p| p.key == problem.key)) {
                                        action_failure.set(true);
                                        let _ = runtime.block_on(engine.notification_delivery(None, Outcome::Pending, "Notification review is no longer available or the account is disconnected. Open Syncjetty workspace, refresh All accounts and inspect current pending work. No resolution was executed."));
                                        return;
                                    }
                                    if open_settings(bus, &problem, &settings_program, &stop).is_err() && !stop.is_cancelled() {
                                        action_failure.set(true);
                                        let _ = runtime.block_on(engine.notification_delivery(None, Outcome::Pending, "Notification action could not open the selected review. Install the graphical bundle, check display access, then run syncjetty workspace and select the affected account. Pending work is retained."));
                                    } else { action_failure.set(false); }
                                }
                            }));
                        }
                    }
                    let snapshot = match runtime.block_on(engine.command(Command::Snapshot)) { Ok(s) => s, Err(_) => break };
                    let mut status = "Desktop notifications unavailable. Problems remain pending; open settings or the TUI.".to_owned();
                    if let Some(bus) = &connection {
                        if let Ok(value) = call(bus, "GetCapabilities", None, &stop) {
                            if let Some((capabilities,)) = value.get::<(Vec<String>,)>() {
                                if stop.is_cancelled() { break; }
                                let owner = bus.call_sync(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner", Some(&(DEST,).to_variant()), None, gio::DBusCallFlags::NONE, 2000, Some(&stop)).ok().and_then(|v| v.get::<(String,)>()).map(|v| v.0);
                                routes.borrow_mut().retain(|_, p| p.server_owner == owner);
                                for problem in &snapshot.notifications.problems {
                                    if problem.server_owner == owner { if let Some(id) = problem.native_id { routes.borrow_mut().insert(id, problem.clone()); } }
                                }
                                let actions = capabilities.iter().any(|c| c == "actions");
                                status = if actions { "Desktop notification service available; delivery acknowledgement is not proof of display or recovery." } else { "Desktop notification service has no actions. Open syncjetty settings or the TUI to review pending problems." }.into();
                                // Clear only obsolete desktop messages, never engine work.
                                let obsolete: Vec<_> = routes.borrow().iter().filter(|(_, p)| !snapshot.notifications.problems.iter().any(|current| current.key == p.key)).map(|(id, _)| *id).collect();
                                for id in obsolete {
                                    if stop.is_cancelled() { break; }
                                    let _ = call(bus, "CloseNotification", Some(&(id,).to_variant()), &stop);
                                    routes.borrow_mut().remove(&id);
                                }
                                for problem in &snapshot.notifications.problems {
                                    if stop.is_cancelled() { break; }
                                    if problem.outcome != Outcome::Pending { continue; }
                                    // Commit the attempt first. A crash or uncertain reply
                                    // must not replay old problems as new notifications.
                                    if runtime.block_on(engine.notification_delivery(Some(&problem.key), Outcome::Attempted, &status)).is_err() { continue; }
                                    if stop.is_cancelled() { break; }
                                    let buttons: Vec<&str> = if actions { vec!["default", "Review pending work", "review", "Review pending work"] } else { vec![] };
                                    let hints = HashMap::<String, glib::Variant>::new();
                                    let summary = format!("Syncjetty — {}", account_label(&problem.account_email));
                                    let body = format!("{} Open Syncjetty workspace to review this account; no recovery choice is executed by opening it.", problem.reason);
                                    let parameters = ("Syncjetty", 0u32, "dialog-warning", summary, body, buttons, hints, -1i32).to_variant();
                                    match call(bus, "Notify", Some(&parameters), &stop).ok().and_then(|v| v.get::<(u32,)>()) {
                                        Some((id,)) => { let mut delivered = problem.clone(); delivered.native_id = Some(id); delivered.server_owner.clone_from(&owner); routes.borrow_mut().insert(id, delivered); let _ = runtime.block_on(engine.notification_accepted(&problem.key, id, owner.clone(), &status)); }
                                        None => { status = "Desktop delivery failed or is uncertain. No display is claimed; problems remain pending in settings/TUI.".into(); let _ = runtime.block_on(engine.notification_delivery(Some(&problem.key), Outcome::Uncertain, &status)); }
                                    }
                                }
                            }
                                if snapshot.notifications.problems.iter().any(|p| matches!(p.outcome, Outcome::Attempted | Outcome::Uncertain)) {
                                    status = "One or more desktop deliveries failed or are uncertain (including interrupted attempts). No display is claimed; review pending problems in settings/TUI.".into();
                                }
                        }
                    }
                    if action_failure.get() { status.push_str(" Notification action could not open the selected review, or it is no longer available. Install the graphical bundle, check the display/connection, then run syncjetty workspace and select the affected account. No resolution was executed."); }
                    if !stop.is_cancelled() && status != last_status { let _ = runtime.block_on(engine.notification_delivery(None, Outcome::Pending, &status)); last_status = status; }
                    if !stop.is_cancelled() { std::thread::sleep(Duration::from_millis(500)); }
                }
                if let (Some(bus), Some(id)) = (connection, subscription) { bus.signal_unsubscribe(id); }
            });
            if context_result.is_err() { let _ = runtime.block_on(engine.notification_delivery(None, Outcome::Pending, "Desktop notification worker unavailable. Open settings or the TUI; pending work is retained.")); }
        });
        Self { cancel, worker: Some(worker) }
    }
}

// A per-runtime surface name keeps isolated sessions and accounts from routing
// into a different daemon's window. No account data is written by this bridge.
pub(crate) fn surface_name() -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for key in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME"] {
        let value = std::env::var_os(key).unwrap_or_default();
        let bytes = value.as_encoded_bytes();
        hash.update(bytes.len().to_le_bytes());
        hash.update(bytes);
    }
    let digest = hash.finalize();
    format!("io.github.syncjetty.Settings.s{:x}", digest)
}
fn open_settings(_bus: &gio::DBusConnection, problem: &Problem, program: &std::path::Path, cancel: &gio::Cancellable) -> anyhow::Result<()> {
    anyhow::ensure!(!cancel.is_cancelled(), "Notification worker is stopping");
    // The Rust launcher acknowledges the actual selected renderer review, not
    // process creation. No Gtk surface fallback can silently lose the target.
    let mut command = std::process::Command::new(program);
    command.args(["workspace", "--account", &problem.account_id, "--problem", &problem.kind]);
    if let Some(entry) = &problem.entry_id { command.arg("--entry").arg(entry); }
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(18);
    while !cancel.is_cancelled() && Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(status.success(), "Workspace did not open the selected review: {status}; install the graphical bundle and check display/connection");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::spawn(move || { let _ = child.wait(); });
    anyhow::bail!("Workspace did not acknowledge the selected review; pending work is retained")
}
