//! Native GTK settings adapter. All durable decisions remain in the daemon.
use crate::{Account, Command, ContentState, DELETION_WARNING, MountState, Snapshot, UploadState, ipc::Client};
use anyhow::{Context, Result};
use gtk::{glib, prelude::*};
use std::{cell::{Cell, RefCell}, path::PathBuf, rc::Rc, sync::mpsc, time::Duration};

const GIB: u64 = 1024 * 1024 * 1024;

enum Request { Control(Command), Retry }
enum Update { State(Snapshot, bool), Error(String) }

struct Window {
    snapshot: RefCell<Snapshot>,
    selected: RefCell<Option<String>>,
    identities: RefCell<Vec<(String, String, String)>>,
    updating: Cell<bool>,
    busy: Cell<bool>,
    ready: Cell<bool>,
    sender: tokio::sync::mpsc::Sender<Request>,
    accounts: gtk::ListBox,
    detail: gtk::Box,
    cache_budget: Cell<Option<u64>>,
    heading: gtk::Label,
    status: gtk::TextView,
    notice: gtk::Label,
    error: gtk::Label,
    connect: gtk::Button,
    cancel: gtk::Button,
    retry: gtk::Button,
    review: gtk::Box,
    mount: gtk::Entry,
    cache: gtk::Entry,
    accept: gtk::ToggleButton,
    activate: gtk::Button,
    actions: gtk::Box,
    reconnect: gtk::Button,
    open: gtk::Button,
    mount_drive: gtk::Button,
    unmount: gtk::Button,
    pause: gtk::ToggleButton,
    offline: gtk::ToggleButton,
    sync: gtk::Button,
    save_cache: gtk::Button,
    clean: gtk::Button,
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_selectable(true);
    label
}

fn entry(name: &str) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    entry.update_property(&[gtk::accessible::Property::Label(name)]);
    entry
}

fn field(container: &gtk::Box, name: &str, entry: &gtk::Entry) {
    let caption = label(name);
    caption.set_mnemonic_widget(Some(entry));
    container.append(&caption);
    container.append(entry);
}

fn buttons(container: &gtk::Box, labels: &[&str]) -> Vec<gtk::Button> {
    let row = gtk::FlowBox::new();
    row.set_selection_mode(gtk::SelectionMode::None);
    row.set_max_children_per_line(3);
    row.set_min_children_per_line(1);
    row.set_row_spacing(6);
    row.set_column_spacing(6);
    let buttons = labels.iter().map(|text| {
        let button = gtk::Button::with_label(text);
        row.insert(&button, -1);
        button
    }).collect();
    container.append(&row);
    buttons
}

impl Window {
    fn account(&self) -> Option<Account> {
        let selected = self.selected.borrow();
        self.snapshot.borrow().accounts.iter().find(|account| Some(&account.identity.id) == selected.as_ref()).cloned()
    }

    fn send(&self, request: Request) {
        if self.busy.get() { return; }
        match self.sender.try_send(request) {
            Ok(()) => { self.busy.set(true); self.error.set_text(""); self.refresh(false); }
            Err(_) => self.error.set_text("Engine control queue unavailable. Retry the engine connection."),
        }
    }

    fn cache_bytes(&self) -> Option<u64> {
        match self.cache.text().trim().parse::<u64>().ok().and_then(|value| value.checked_mul(GIB)).filter(|value| *value > 0 && *value <= i64::MAX as u64) {
            Some(bytes) => Some(bytes),
            None => { self.error.set_text("Cache budget must be positive whole GiB, within the supported byte range."); None }
        }
    }

    fn bind(self: &Rc<Self>, button: &gtk::Button, action: impl Fn(&Self) + 'static) {
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| { if let Some(window) = weak.upgrade() { action(&window); } });
    }

    fn wire(self: &Rc<Self>) {
        self.bind(&self.connect, |ui| ui.send(Request::Control(Command::Connect { reconnect: None })));
        self.bind(&self.cancel, |ui| ui.send(Request::Control(Command::Cancel)));
        self.bind(&self.retry, |ui| ui.send(Request::Retry));
        self.bind(&self.activate, |ui| {
            if let (Some(account), Some(cache_bytes)) = (ui.account(), ui.cache_bytes()) {
                ui.send(Request::Control(Command::Activate { account_id: account.identity.id,
                    mount_path: PathBuf::from(ui.mount.text().as_str()), cache_bytes, accept_deletion: ui.accept.is_active() }));
            }
        });
        self.bind(&self.reconnect, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::Connect { reconnect: Some(account.identity.id) })); } });
        self.bind(&self.open, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::OpenStorage { account_id: account.identity.id })); } });
        self.bind(&self.mount_drive, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::Mount { account_id: account.identity.id })); } });
        self.bind(&self.unmount, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::Unmount { account_id: account.identity.id })); } });
        self.bind(&self.sync, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::SyncNow { account_id: account.identity.id })); } });
        self.bind(&self.save_cache, |ui| {
            if let (Some(account), Some(cache_bytes)) = (ui.account(), ui.cache_bytes()) { ui.send(Request::Control(Command::SetCacheBudget { account_id: account.identity.id, cache_bytes })); }
        });
        self.bind(&self.clean, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::CleanCache { account_id: account.identity.id })); } });
        let weak = Rc::downgrade(self);
        self.accounts.connect_row_selected(move |_, row| {
            if let Some(ui) = weak.upgrade() {
                if ui.updating.get() { return; }
                *ui.selected.borrow_mut() = row.and_then(|row| ui.identities.borrow().get(row.index() as usize).map(|identity| identity.0.clone()));
                ui.refresh(true);
            }
        });
        let weak = Rc::downgrade(self);
        self.pause.connect_toggled(move |button| {
            if let Some(ui) = weak.upgrade() {
                if !ui.updating.get() && let Some(account) = ui.account() { ui.send(Request::Control(Command::SetPaused { account_id: account.identity.id, paused: button.is_active() })); }
            }
        });
        let weak = Rc::downgrade(self);
        self.offline.connect_toggled(move |button| {
            if let Some(ui) = weak.upgrade() {
                if !ui.updating.get() && let Some(account) = ui.account() { ui.send(Request::Control(Command::SetOffline { account_id: account.identity.id, offline: button.is_active() })); }
            }
        });
        let weak = Rc::downgrade(self);
        self.accept.connect_toggled(move |_| { if let Some(ui) = weak.upgrade() { if !ui.updating.get() { ui.refresh(false); } } });
    }

    fn refresh(&self, mut selection_changed: bool) {
        self.updating.set(true);
        let snapshot = self.snapshot.borrow();
        let identities: Vec<_> = snapshot.accounts.iter().map(|account| (account.identity.id.clone(), account.identity.email.clone(), account.identity.name.clone())).collect();
        let accounts_changed = identities != *self.identities.borrow();
        if accounts_changed {
            while let Some(row) = self.accounts.first_child() { self.accounts.remove(&row); }
            for (_, email, name) in &identities {
                let text = label(&format!("{email}\n{name}"));
                text.set_margin_top(10); text.set_margin_bottom(10); text.set_margin_start(10); text.set_margin_end(10);
                self.accounts.append(&text);
            }
            if !identities.iter().any(|identity| Some(&identity.0) == self.selected.borrow().as_ref()) {
                *self.selected.borrow_mut() = identities.first().map(|identity| identity.0.clone());
                selection_changed = true;
            }
            let index = identities.iter().position(|identity| Some(&identity.0) == self.selected.borrow().as_ref());
            *self.identities.borrow_mut() = identities;
            if let Some(index) = index { self.accounts.select_row(self.accounts.row_at_index(index as i32).as_ref()); }
        }
        self.notice.set_text(snapshot.notice.as_deref().unwrap_or(if snapshot.authorizing { "Complete sign-in in your browser, or cancel sign-in." } else if snapshot.accounts.is_empty() { "No connected accounts. Connect Google to begin." } else { "" }));
        let enabled = self.ready.get() && !self.busy.get();
        self.connect.set_sensitive(enabled && !snapshot.authorizing && snapshot.accounts.len() < 4);
        self.cancel.set_sensitive(enabled && snapshot.authorizing);
        self.retry.set_sensitive(!self.busy.get());
        drop(snapshot);
        let selected = self.selected.borrow();
        let snapshot = self.snapshot.borrow();
        let account = snapshot.accounts.iter().find(|account| Some(&account.identity.id) == selected.as_ref());
        self.detail.set_visible(account.is_some());
        if let Some(account) = account {
            self.heading.set_text(&format!("{} — {}", account.identity.email, account.identity.name));
            let status = account_status(account);
            let buffer = self.status.buffer();
            if buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).as_str() != status {
                buffer.set_text(&status);
            }
            let can_review = !matches!(account.mount, MountState::Mounted | MountState::Mounting);
            self.review.set_visible(can_review);
            self.actions.set_visible(account.activated);
            if selection_changed {
                self.mount.set_text(&account.mount_path.to_string_lossy());
                self.cache_budget.set(None);
                self.accept.set_active(false);
            }
            if self.cache_budget.get() != Some(account.cache_bytes) {
                self.cache.set_text(&((account.cache_bytes.saturating_add(GIB - 1)) / GIB).to_string());
                self.cache_budget.set(Some(account.cache_bytes));
            }
            self.activate.set_sensitive(enabled && self.accept.is_active());
            self.mount.set_sensitive(enabled);
            self.cache.set_sensitive(enabled);
            self.accept.set_sensitive(enabled);
            let authorizing = self.snapshot.borrow().authorizing;
            self.reconnect.set_sensitive(enabled && !authorizing && !account.work_offline);
            self.open.set_sensitive(enabled && matches!(account.mount, MountState::Mounted));
            self.mount_drive.set_sensitive(enabled && !matches!(account.mount, MountState::Mounted | MountState::Mounting));
            self.unmount.set_sensitive(enabled && matches!(account.mount, MountState::Mounted));
            self.sync.set_sensitive(enabled && !account.work_offline && !account.needs_reconnect && !account.checking);
            self.pause.set_active(account.paused);
            self.offline.set_active(account.work_offline);
            self.pause.set_sensitive(enabled);
            self.offline.set_sensitive(enabled);
            self.save_cache.set_visible(account.activated);
            self.save_cache.set_sensitive(enabled);
            self.clean.set_sensitive(enabled);
        }
        self.updating.set(false);
    }
}

fn account_status(account: &Account) -> String {
    let mount = match &account.mount {
        MountState::Unmounted => "Unmounted — mount the drive to open storage".into(),
        MountState::Mounting => "Mounting…".into(),
        MountState::Mounted => "Mounted".into(),
        MountState::Failed(error) => format!("Mount failed: {error}. Resolve the error and retry Mount drive."),
    };
    let last = account.last_successful_check.map(|seconds| {
        glib::DateTime::from_unix_local(seconds as i64).and_then(|date| date.format("%Y-%m-%d %H:%M:%S %Z")).map(|date| date.to_string()).unwrap_or_else(|_| format!("Unix time {seconds}"))
    }).unwrap_or_else(|| "Not yet checked".into());
    let pending = account.uploads.iter().filter(|upload| upload.state != UploadState::Uploaded).count();
    let mut text = format!("{}\nAuthentication: {}\n{}; {}\nRemote check: {}\nLast successful check: {last}\nMount location: {}\nCache budget: {} bytes; evictable: {} bytes; protected: {} bytes\nPending uploads: {pending}; namespace changes: {}; conflicts: {}\nDownloads: {}; cached: {}\n",
        if account.activated { mount } else { "Pending activation review".into() },
        if account.needs_reconnect { "Reconnect Google required" } else { "Connected" },
        if account.paused { "Background paused" } else { "Background running" },
        if account.work_offline { "Work offline" } else { "Online" },
        if account.checking { "Checking…" } else { "Idle" }, account.mount_path.display(), account.cache_bytes,
        account.cache_usage.evictable_bytes, account.cache_usage.protected_bytes, account.namespace_changes.len(), account.conflicts.len(),
        account.downloads.iter().filter(|download| download.state == ContentState::Downloading).count(),
        account.downloads.iter().filter(|download| matches!(download.state, ContentState::Cached { .. })).count());
    if let Some(error) = &account.check_error { text.push_str(&format!("Check error: {error}\n")); }
    if let Some(error) = &account.shared_drive_error { text.push_str(&format!("Shared Drives: {error}\n")); }
    for listing in &account.listings { text.push_str(&format!("Discovery {}: {:?}; {} entries\n", listing.folder_id, listing.state, listing.entries.len())); }
    for upload in &account.uploads {
        if upload.state != UploadState::Uploaded { text.push_str(&format!("Upload {} ({} bytes): {:?}\n", upload.entry.name, upload.entry.size.as_deref().unwrap_or("unknown"), upload.state)); }
    }
    for change in &account.namespace_changes { if let Some(error) = &change.error { text.push_str(&format!("Pending {}: {error}\n", change.original.name)); } }
    for conflict in &account.conflicts { text.push_str(&format!("Conflict {}: {} — preserved pending explicit resolution\n", conflict.entry_id, conflict.reason)); }
    for (scope, error) in &account.discovery_holds { text.push_str(&format!("Held scope {scope}: {error}\n")); }
    for download in &account.downloads { if let ContentState::Failed(error) = &download.state { text.push_str(&format!("Download {}: {error}\n", download.entry_id)); } }
    for pin in &account.pins {
        text.push_str(&format!("Offline pin {}: {:?}\n", pin.entry_id, pin.state));
        if let Some(progress) = &pin.progress {
            for exception in &progress.exceptions { text.push_str(&format!("Pin exception {}: {}\n", exception.entry_id, exception.reason)); }
        }
    }
    text
}

/// Runs on the GTK/main thread, inside an active Tokio runtime. Closing this
/// window drops only this IPC adapter; it sends no cancel, quit or unmount.
pub fn run(client: Client) -> Result<()> {
    gtk::init().context("Open graphical settings: GTK requires a working Wayland or X11 display")?;
    let main_loop = glib::MainLoop::new(None, false);
    let window = gtk::Window::builder().title("Syncjetty Settings").default_width(900).default_height(780).build();
    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(16); root.set_margin_bottom(16); root.set_margin_start(16); root.set_margin_end(16);
    let header = label("Syncjetty — streamed Google Drive settings");
    header.add_css_class("title-2"); root.append(&header);
    let toolbar = buttons(&root, &["Connect Google", "Cancel sign-in", "Retry engine connection"]);
    root.append(&label("Up to four accounts. Closing this window leaves synchronization and pending work running.\nDisconnect is unavailable until pending-work-aware removal is implemented; no credentials or cached work are removed here."));
    let notice = label("Connecting to the background engine…"); root.append(&notice);
    let error = label(""); error.add_css_class("error"); root.append(&error);
    let scroll = gtk::ScrolledWindow::builder().vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let accounts = gtk::ListBox::new(); accounts.set_selection_mode(gtk::SelectionMode::Single);
    accounts.update_property(&[gtk::accessible::Property::Label("Google accounts")]);
    content.append(&label("Google accounts — select an account to review settings")); content.append(&accounts);
    let detail = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let heading = label(""); heading.add_css_class("title-3"); detail.append(&heading);
    heading.update_property(&[gtk::accessible::Property::Description("Selected account")]);
    let status = gtk::TextView::builder().editable(false).cursor_visible(false).wrap_mode(gtk::WrapMode::WordChar).build();
    let status_scroll = gtk::ScrolledWindow::builder().min_content_height(220).hscrollbar_policy(gtk::PolicyType::Never).child(&status).build();
    detail.append(&status_scroll);
    let review = gtk::Box::new(gtk::Orientation::Vertical, 8);
    review.append(&label("Activation review\nStorage: My Drive, Shared Drives and Shared with you. Metadata discovery does not upload, delete or bulk-download file contents.\nChoose a dedicated empty mount directory; existing contents cannot be adopted. Parent directories must already exist."));
    let mount = entry("Mount location"); field(&review, "Mount location", &mount);
    review.append(&label(DELETION_WARNING));
    review.append(&label("Remote folder deletion is unsupported and remains explained pending work; it is never reported as cloud completion."));
    let accept = gtk::ToggleButton::with_label("I understand permanent automatic deletion"); review.append(&accept);
    let activate = gtk::Button::with_label("Activate account"); review.append(&activate); detail.append(&review);
    let cache = entry("Cache budget (GiB)"); field(&detail, "Cache budget (GiB)", &cache);
    detail.append(&label("The evictable budget excludes protected pins and pending uploads. Cache eviction never deletes cloud content."));
    let save_cache = gtk::Button::with_label("Save cache budget"); detail.append(&save_cache);
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let reconnect = gtk::Button::with_label("Reconnect Google"); detail.append(&reconnect);
    let mut controls = vec![reconnect];
    controls.extend(buttons(&actions, &["Open streamed storage", "Mount drive", "Safely unmount", "Sync now", "Clean evictable cache"]));
    let pause = gtk::ToggleButton::with_label("Pause background work");
    let offline = gtk::ToggleButton::with_label("Work offline"); actions.append(&pause); actions.append(&offline);
    actions.append(&label("Pause stops background activity but permits explicit opens. Work offline prevents all network access. Already-started requests can finish.\nSaves are durable local pending work, not cloud completion. Safely unmount may fail while files or working directories are busy."));
    detail.append(&actions); content.append(&detail); scroll.set_child(Some(&content)); root.append(&scroll);
    window.set_child(Some(&root));
    let close = gtk::Button::with_label("Close settings");
    let close_loop = main_loop.clone();
    close.connect_clicked(move |_| close_loop.quit());
    root.append(&close);
    status.update_property(&[gtk::accessible::Property::Description("Account status")]);
    notice.update_property(&[gtk::accessible::Property::Description("Notice")]);
    error.update_property(&[gtk::accessible::Property::Description("Action error")]);
    let (sender, mut requests) = tokio::sync::mpsc::channel(8);
    let (updates, receiver) = mpsc::channel();
    let worker = tokio::spawn(async move {
        let initial = client.ensure_running().await;
        let mut connected = initial.is_ok();
        let send = |result: Result<Snapshot>, action| updates.send(match result { Ok(state) => Update::State(state, action), Err(error) => Update::Error(format!("{error:#}")) });
        if send(initial, true).is_err() { return; }
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                request = requests.recv() => {
                    let Some(request) = request else { break; };
                    let result = match request { Request::Control(command) => client.request(command).await, Request::Retry => client.ensure_running().await };
                    connected = result.is_ok() || connected;
                    if send(result, true).is_err() { break; }
                }
                _ = interval.tick(), if connected => {
                    let result = client.request(Command::Snapshot).await;
                    connected = result.is_ok();
                    if send(result, false).is_err() { break; }
                }
            }
        }
    });
    let ui = Rc::new(Window {
        snapshot: RefCell::new(Snapshot::default()), selected: RefCell::new(None), identities: RefCell::new(Vec::new()), updating: Cell::new(false), busy: Cell::new(false), ready: Cell::new(false), cache_budget: Cell::new(None), sender,
        accounts, detail, heading, status, notice, error,
        connect: toolbar[0].clone(), cancel: toolbar[1].clone(), retry: toolbar[2].clone(), review, mount, cache, accept, activate, actions,
        reconnect: controls[0].clone(), open: controls[1].clone(), mount_drive: controls[2].clone(), unmount: controls[3].clone(), sync: controls[4].clone(), clean: controls[5].clone(), pause, offline, save_cache,
    });
    ui.wire(); ui.refresh(false);
    let updater = glib::timeout_add_local(Duration::from_millis(50), move || {
        while let Ok(update) = receiver.try_recv() {
            match update {
                Update::State(snapshot, action) => { *ui.snapshot.borrow_mut() = snapshot; ui.ready.set(true); if action { ui.busy.set(false); ui.error.set_text(""); } }
                Update::Error(error) => { ui.busy.set(false); ui.error.set_text(&format!("Action/engine error: {error}. Retry after correcting the cause.")); }
            }
            ui.refresh(false);
        }
        glib::ControlFlow::Continue
    });
    let closing = main_loop.clone();
    window.connect_close_request(move |_| { closing.quit(); glib::Propagation::Proceed });
    window.present(); main_loop.run(); updater.remove(); worker.abort(); window.destroy();
    Ok(())
}
