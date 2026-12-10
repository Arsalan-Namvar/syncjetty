//! Native GTK settings adapter. All durable decisions remain in the daemon.
use crate::{Account, Command, ConflictChoice, ConflictReview, ContentState, DELETION_WARNING, DeletionChoice, DeletionReview, Entry, MountState, PinState, RemoteFile, SHARED_DRIVES_ROOT, SHARED_FOLDER_ID, Snapshot, UploadState, ipc::Client};
use anyhow::{Context, Result};
use gtk::{glib, prelude::*};
use std::{cell::{Cell, Ref, RefCell}, collections::HashMap, fmt::Write, path::PathBuf, rc::Rc, sync::mpsc, time::Duration};

const GIB: u64 = 1024 * 1024 * 1024;

enum Request { Control(Command), Retry }
enum Update { State(Snapshot, Vec<String>, Option<u64>), Error(String, Option<u64>) }

struct Window {
    snapshot: RefCell<Snapshot>,
    summaries: RefCell<Vec<String>>,
    selected: RefCell<Option<String>>,
    identities: RefCell<Vec<(String, String, String)>>,
    updating: Cell<bool>,
    busy: Cell<bool>,
    ready: Cell<bool>,
    sender: tokio::sync::mpsc::Sender<(u64, Request)>,
    accounts: gtk::ListBox,
    detail: gtk::Box,
    cache_budget: Cell<Option<u64>>,
    cache_dirty: Cell<bool>,
    cache_submitted: Cell<Option<u64>>,
    cache_edit_status: gtk::Label,
    sync_status: gtk::Label,
    control_result: gtk::Label,
    pending_result: RefCell<Option<String>>,
    control_serial: Cell<u64>,
    inventory: OfflinePanel,
    durable: DurablePanel,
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
    conflicts: gtk::Box,
    names: gtk::Box,
    blocked: gtk::Label,
    conflict_state: RefCell<Vec<u8>>,
    name_state: RefCell<Vec<u8>>,
    confirmation: gtk::Box,
    confirmation_text: gtk::Label,
    confirm: gtk::Button,
    dismiss: gtk::Button,
    decision: RefCell<Option<Command>>,
    name_edits: RefCell<std::collections::HashMap<(String, String, bool), String>>,
    disconnect_review: gtk::Button,
    disconnect_text: gtk::Label,
    disconnect_path: gtk::Entry,
    disconnect_export: gtk::Button,
    disconnect_accept: gtk::ToggleButton,
    disconnect: gtk::Button,
}

// Bounded pages keep both widget work and accessibility trees independent of
// total inventory size. Refresh never recreates controls or the selected row.
const INVENTORY_PAGE: usize = 100;
struct OfflinePanel {
    folders: RefCell<HashMap<String, Vec<(String, String)>>>,
    page: Cell<usize>,
    exception_page: Cell<usize>,
    rows: RefCell<Vec<(String, String)>>,
    selected: RefCell<Option<String>>,
    list: gtk::ListBox,
    location: gtk::Label,
    status: gtk::Label,
    home: gtk::Button,
    shared: gtk::Button,
    drives: gtk::Button,
    parent: gtk::Button,
    browse: gtk::Button,
    refresh: gtk::Button,
    more: gtk::Button,
    previous: gtk::Button,
    next: gtk::Button,
    previous_exception: gtk::Button,
    next_exception: gtk::Button,
    pin: gtk::Button,
    unpin: gtk::Button,
}

impl OfflinePanel {
    fn new(container: &gtk::Box) -> Self {
        container.append(&label("Offline availability"));
        container.append(&label("Choose an ordinary file, folder, or Drive shortcut. Folder intent includes future ordinary-file descendants; shortcut targets use only the originating account. Native Google documents remain browser-only. Unpinning permits cache eviction, never cloud deletion."));
        let locations = buttons(container, &["My Drive", "Shared with you", "Shared Drives", "Parent folder", "Refresh folder", "Load more remote entries"]);
        let location = label(""); container.append(&location);
        location.update_property(&[gtk::accessible::Property::Description("Offline folder status")]);
        let list = gtk::ListBox::new(); list.set_selection_mode(gtk::SelectionMode::Single);
        list.update_property(&[gtk::accessible::Property::Label("Offline inventory")]);
        let scroll = gtk::ScrolledWindow::builder().min_content_height(180).max_content_height(260).propagate_natural_height(true).hscrollbar_policy(gtk::PolicyType::Never).child(&list).build();
        container.append(&scroll);
        let pages = buttons(container, &["Previous inventory page", "Next inventory page"]);
        let status = label("Select an item to see offline availability and exceptions.");
        status.update_property(&[gtk::accessible::Property::Description("Offline item status")]);
        container.append(&status);
        let exceptions = buttons(container, &["Previous pin exceptions", "Next pin exceptions"]);
        let actions = buttons(container, &["Browse selected folder", "Make available offline", "Remove offline pin"]);
        Self { folders: RefCell::new(HashMap::new()), page: Cell::new(0), exception_page: Cell::new(0), rows: RefCell::new(Vec::new()), selected: RefCell::new(None),
            list, location, status, home: locations[0].clone(), shared: locations[1].clone(), drives: locations[2].clone(), parent: locations[3].clone(), refresh: locations[4].clone(), more: locations[5].clone(),
            previous: pages[0].clone(), next: pages[1].clone(), previous_exception: exceptions[0].clone(), next_exception: exceptions[1].clone(), browse: actions[0].clone(), pin: actions[1].clone(), unpin: actions[2].clone() }
    }
}

const DURABLE_PAGE: usize = 20;
struct DurablePanel {
    pending_page: Cell<usize>,
    pending_status: gtk::Label,
    pending_previous: gtk::Button,
    pending_next: gtk::Button,
    pin_page: Cell<usize>,
    pin_rows: RefCell<Vec<(String, String)>>,
    pin_selected: RefCell<Option<String>>,
    pins: gtk::ListBox,
    pin_status: gtk::Label,
    pin_previous: gtk::Button,
    pin_next: gtk::Button,
    unpin: gtk::Button,
}

impl DurablePanel {
    fn new(container: &gtk::Box) -> Self {
        container.append(&label("Pending operations — including items no longer in the mounted namespace"));
        let pending_status = label("");
        pending_status.update_property(&[gtk::accessible::Property::Description("Pending operation details")]);
        container.append(&pending_status);
        let pending = buttons(container, &["Previous pending operations", "Next pending operations"]);
        container.append(&label("Retained offline pins — intent remains manageable when access or discovery is lost"));
        let pins = gtk::ListBox::new(); pins.set_selection_mode(gtk::SelectionMode::Single);
        pins.update_property(&[gtk::accessible::Property::Label("Retained offline pins")]);
        let scroll = gtk::ScrolledWindow::builder().min_content_height(120).max_content_height(220).propagate_natural_height(true).hscrollbar_policy(gtk::PolicyType::Never).child(&pins).build();
        container.append(&scroll);
        let pin_status = label("Select a retained pin to inspect or remove its offline intent.");
        pin_status.update_property(&[gtk::accessible::Property::Description("Retained pin status")]);
        container.append(&pin_status);
        let controls = buttons(container, &["Previous retained pins", "Next retained pins", "Remove retained offline pin"]);
        Self { pending_page: Cell::new(0), pending_status, pending_previous: pending[0].clone(), pending_next: pending[1].clone(),
            pin_page: Cell::new(0), pin_rows: RefCell::new(Vec::new()), pin_selected: RefCell::new(None), pins, pin_status,
            pin_previous: controls[0].clone(), pin_next: controls[1].clone(), unpin: controls[2].clone() }
    }
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_focusable(true);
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

fn described(text: &str, description: &str) -> gtk::Label {
    let value = label(text);
    value.update_property(&[gtk::accessible::Property::Description(description)]);
    value
}

fn local_version(entry: &Entry, generation: u64, digest: Option<&str>) -> String {
    format!("LOCAL | name: {:?} | ID: {} | parents: {} | generation: {} | bytes: {} | SHA-256: {}",
        entry.name, entry.id, entry.parents.join(", "), generation, entry.size.as_deref().unwrap_or("unknown"), digest.unwrap_or("deleted / not applicable"))
}

fn drive_version(remote: &RemoteFile) -> String {
    format!("DRIVE | name: {:?} | ID: {} | parents: {} | version: {} | bytes: {} | modified: {} | validator: {}",
        remote.entry.name, remote.entry.id, remote.entry.parents.join(", "), remote.entry.version.as_deref().unwrap_or("unknown"),
        remote.entry.size.as_deref().unwrap_or("unknown"), remote.entry.modified_time.as_deref().unwrap_or("unknown"), remote.revision)
}

fn content_review(review: &ConflictReview) -> String {
    format!("{}\n{}", local_version(&review.local, review.local_generation, Some(&review.local_digest)), drive_version(&review.remote))
}

fn deletion_review(review: &DeletionReview) -> String {
    let direction = if review.local_deleted { "LOCAL deletion versus edited DRIVE file" }
        else if review.remote.trashed { "DRIVE deletion versus edited LOCAL file" } else { "DRIVE move outside exposed storage versus edited LOCAL file" };
    let mut text = format!("{direction}\n{}\n{} | trashed: {}\nKeep edited restores the survivor on both sides at the original local name {:?}, parents: {}. Delete both permanently deletes the surviving file; no Trash or recovery copy. Neither choice deletes shortcut targets. Remote folder deletion remains held.",
        local_version(&review.local, review.local_generation, review.local_digest.as_deref()), drive_version(&review.remote.file), review.remote.trashed, review.local.name, review.local.parents.join(", "));
    if let Some(restored) = &review.restored { text.push_str(&format!("\nInterrupted restoration: {}. Keep edited conditionally reapplies the reviewed survivor; newer edits reject this decision.", drive_version(restored))); }
    text
}

impl Window {
    fn account(&self) -> Option<Ref<'_, Account>> {
        let selected = self.selected.borrow();
        Ref::filter_map(self.snapshot.borrow(), |snapshot| snapshot.accounts.iter().find(|account| Some(&account.identity.id) == selected.as_ref())).ok()
    }

    fn send(self: &Rc<Self>, request: Request) {
        if self.busy.get() { return; }
        let result = match &request {
            Request::Control(Command::PinFile { account_id, entry_id, pinned }) | Request::Control(Command::PinShortcut { account_id, entry_id, pinned }) => {
                let retry = self.snapshot.borrow().accounts.iter().find(|account| &account.identity.id == account_id)
                    .is_some_and(|account| account.pins.iter().any(|pin| &pin.entry_id == entry_id && matches!(pin.state, PinState::Error(_))));
                Some(format!("{} for {entry_id}. This acknowledges offline intent only; completed availability is reported separately.",
                    if !pinned { "Offline unpin accepted" } else if retry { "Offline retry accepted" } else { "Offline pin accepted" }))
            }
            _ => None,
        };
        let serial = self.control_serial.get() + 1;
        match self.sender.try_send((serial, request)) {
            Ok(()) => {
                self.control_serial.set(serial);
                *self.pending_result.borrow_mut() = result;
                self.control_result.set_text(&format!("Applying control {}…", self.control_serial.get()));
                self.busy.set(true); self.error.set_text(""); self.refresh(false);
            }
            Err(_) => self.error.set_text("Engine control queue unavailable. Retry the engine connection."),
        }
    }

    fn cache_bytes(&self) -> Option<u64> {
        match self.cache.text().trim().parse::<u64>().ok().and_then(|value| value.checked_mul(GIB)).filter(|value| *value > 0 && *value <= i64::MAX as u64) {
            Some(bytes) => Some(bytes),
            None => { self.error.set_text("Cache budget must be positive whole GiB, within the supported byte range."); None }
        }
    }

    fn bind(self: &Rc<Self>, button: &gtk::Button, action: impl Fn(&Rc<Self>) + 'static) {
        let weak = Rc::downgrade(self);
        button.connect_clicked(move |_| { if let Some(window) = weak.upgrade() { action(&window); } });
    }

    fn wire(self: &Rc<Self>) {
        self.bind(&self.connect, |ui| ui.send(Request::Control(Command::Connect { reconnect: None })));
        self.bind(&self.cancel, |ui| ui.send(Request::Control(Command::Cancel)));
        self.bind(&self.retry, |ui| ui.send(Request::Retry));
        self.bind(&self.activate, |ui| {
            if let (Some(account), Some(cache_bytes)) = (ui.account(), ui.cache_bytes()) {
                ui.cache_submitted.set(Some(cache_bytes));
                ui.send(Request::Control(Command::Activate { account_id: account.identity.id.clone(),
                    mount_path: PathBuf::from(ui.mount.text().as_str()), cache_bytes, accept_deletion: ui.accept.is_active() }));
            }
        });
        self.bind(&self.reconnect, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::Connect { reconnect: Some(account.identity.id.clone()) })); } });
        self.bind(&self.open, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::OpenStorage { account_id: account.identity.id.clone() })); } });
        self.bind(&self.mount_drive, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::Mount { account_id: account.identity.id.clone() })); } });
        self.bind(&self.unmount, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::Unmount { account_id: account.identity.id.clone() })); } });
        self.bind(&self.disconnect_review, |ui| {
            ui.disconnect_accept.set_active(false);
            if let Some(account) = ui.account() { ui.send(Request::Control(Command::ReviewDisconnect { account_id: account.identity.id.clone() })); }
        });
        self.bind(&self.disconnect_export, |ui| {
            if let Some(account) = ui.account() {
                let command = ui.snapshot.borrow().disconnect_reviews.iter().find(|review| review.identity.id == account.identity.id).map(|review|
                    Command::ExportDisconnect { account_id: review.identity.id.clone(), review: review.revision.clone(), destination: PathBuf::from(ui.disconnect_path.text().as_str()) });
                ui.disconnect_accept.set_active(false);
                if let Some(command) = command { ui.send(Request::Control(command)); }
            }
        });
        self.bind(&self.disconnect, |ui| {
            if !ui.disconnect_accept.is_active() { return; }
            if let Some(account) = ui.account() {
                let command = ui.snapshot.borrow().disconnect_reviews.iter().find(|review| review.identity.id == account.identity.id).map(|review|
                    Command::Disconnect { account_id: review.identity.id.clone(), review: review.revision.clone() });
                ui.disconnect_accept.set_active(false);
                if let Some(command) = command { ui.send(Request::Control(command)); }
            }
        });
        let weak = Rc::downgrade(self);
        self.disconnect_accept.connect_toggled(move |button| { if let Some(ui) = weak.upgrade() { ui.disconnect.set_sensitive(ui.ready.get() && !ui.busy.get() && button.is_active()); } });
        self.bind(&self.sync, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::SyncNow { account_id: account.identity.id.clone() })); } });
        self.bind(&self.save_cache, |ui| {
            if let (Some(account), Some(cache_bytes)) = (ui.account(), ui.cache_bytes()) {
                ui.cache_submitted.set(Some(cache_bytes));
                ui.send(Request::Control(Command::SetCacheBudget { account_id: account.identity.id.clone(), cache_bytes }));
            }
        });
        self.bind(&self.clean, |ui| { if let Some(account) = ui.account() { ui.send(Request::Control(Command::CleanCache { account_id: account.identity.id.clone() })); } });
        let weak = Rc::downgrade(self);
        self.cache.connect_changed(move |_| {
            if let Some(ui) = weak.upgrade() { if !ui.updating.get() {
                ui.cache_dirty.set(true); ui.cache_submitted.set(None);
                ui.cache_edit_status.set_text("Unsaved cache budget. Save to apply to this account; refresh will preserve this edit.");
            } }
        });
        self.bind(&self.inventory.home, |ui| ui.navigate_root(None));
        self.bind(&self.inventory.shared, |ui| ui.navigate_root(Some((SHARED_FOLDER_ID, "Shared with you"))));
        self.bind(&self.inventory.drives, |ui| ui.navigate_root(Some((SHARED_DRIVES_ROOT, "Shared Drives"))));
        self.bind(&self.inventory.parent, |ui| {
            if let Some(account) = ui.account() {
                if let Some(stack) = ui.inventory.folders.borrow_mut().get_mut(&account.identity.id) { stack.pop(); }
            }
            ui.inventory.page.set(0); *ui.inventory.selected.borrow_mut() = None;
            ui.browse_folder(false); ui.refresh(false);
        });
        self.bind(&self.inventory.refresh, |ui| ui.browse_folder(false));
        self.bind(&self.inventory.more, |ui| ui.browse_folder(true));
        self.bind(&self.inventory.browse, |ui| {
            if let Some(account) = ui.account() {
                if let Some(entry) = ui.selected_entry(&account).filter(|entry| entry.is_folder()) {
                    ui.inventory.folders.borrow_mut().entry(account.identity.id.clone()).or_default().push((entry.id.clone(), entry.name.clone()));
                }
            }
            ui.inventory.page.set(0); *ui.inventory.selected.borrow_mut() = None;
            ui.browse_folder(false); ui.refresh(false);
        });
        self.bind(&self.inventory.previous, |ui| { ui.inventory.page.set(ui.inventory.page.get().saturating_sub(1)); *ui.inventory.selected.borrow_mut() = None; ui.refresh(false); });
        self.bind(&self.inventory.next, |ui| { ui.inventory.page.set(ui.inventory.page.get() + 1); *ui.inventory.selected.borrow_mut() = None; ui.refresh(false); });
        self.bind(&self.inventory.previous_exception, |ui| { ui.inventory.exception_page.set(ui.inventory.exception_page.get().saturating_sub(1)); ui.refresh(false); });
        self.bind(&self.inventory.next_exception, |ui| { ui.inventory.exception_page.set(ui.inventory.exception_page.get() + 1); ui.refresh(false); });
        self.bind(&self.inventory.pin, |ui| ui.set_pin(true));
        self.bind(&self.inventory.unpin, |ui| ui.set_pin(false));
        self.bind(&self.durable.pending_previous, |ui| { ui.durable.pending_page.set(ui.durable.pending_page.get().saturating_sub(1)); ui.refresh(false); });
        self.bind(&self.durable.pending_next, |ui| { ui.durable.pending_page.set(ui.durable.pending_page.get() + 1); ui.refresh(false); });
        self.bind(&self.durable.pin_previous, |ui| { ui.durable.pin_page.set(ui.durable.pin_page.get().saturating_sub(1)); *ui.durable.pin_selected.borrow_mut() = None; ui.refresh(false); });
        self.bind(&self.durable.pin_next, |ui| { ui.durable.pin_page.set(ui.durable.pin_page.get() + 1); *ui.durable.pin_selected.borrow_mut() = None; ui.refresh(false); });
        self.bind(&self.durable.unpin, |ui| {
            if let Some(account) = ui.account() {
                if let Some(entry_id) = ui.durable.pin_selected.borrow().as_ref() {
                    ui.send(Request::Control(Command::PinFile { account_id: account.identity.id.clone(), entry_id: entry_id.clone(), pinned: false }));
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.durable.pins.connect_row_selected(move |_, row| {
            if let Some(ui) = weak.upgrade() { if !ui.updating.get() {
                *ui.durable.pin_selected.borrow_mut() = row.and_then(|row| ui.durable.pin_rows.borrow().get(row.index() as usize).map(|row| row.0.clone()));
                ui.refresh(false);
            } }
        });
        let weak = Rc::downgrade(self);
        self.inventory.list.connect_row_selected(move |_, row| {
            if let Some(ui) = weak.upgrade() { if !ui.updating.get() {
                *ui.inventory.selected.borrow_mut() = row.and_then(|row| ui.inventory.rows.borrow().get(row.index() as usize).map(|row| row.0.clone()));
                ui.inventory.exception_page.set(0);
                ui.refresh(false);
            } }
        });
        self.bind(&self.confirm, |ui| {
            let decision = ui.decision.borrow_mut().take();
            ui.confirmation.set_visible(false);
            if let Some(command) = decision { ui.send(Request::Control(command)); }
        });
        self.bind(&self.dismiss, |ui| { ui.decision.borrow_mut().take(); ui.confirmation.set_visible(false); });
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
                if !ui.updating.get() && let Some(account) = ui.account() { ui.send(Request::Control(Command::SetPaused { account_id: account.identity.id.clone(), paused: button.is_active() })); }
            }
        });
        let weak = Rc::downgrade(self);
        self.offline.connect_toggled(move |button| {
            if let Some(ui) = weak.upgrade() {
                if !ui.updating.get() && let Some(account) = ui.account() { ui.send(Request::Control(Command::SetOffline { account_id: account.identity.id.clone(), offline: button.is_active() })); }
            }
        });
        let weak = Rc::downgrade(self);
        self.accept.connect_toggled(move |_| { if let Some(ui) = weak.upgrade() { if !ui.updating.get() { ui.refresh(false); } } });
    }

    fn folder(&self, account: &Account) -> (String, String) {
        self.inventory.folders.borrow().get(&account.identity.id).and_then(|stack| stack.last()).cloned()
            .unwrap_or_else(|| (account.identity.root_id.clone(), "My Drive".into()))
    }

    fn selected_entry<'a>(&self, account: &'a Account) -> Option<&'a Entry> {
        let selected = self.inventory.selected.borrow();
        let (folder, _) = self.folder(account);
        account.listings.iter().find(|listing| listing.folder_id == folder)?.entries.iter().find(|entry| Some(&entry.id) == selected.as_ref())
    }

    fn navigate_root(self: &Rc<Self>, root: Option<(&str, &str)>) {
        if let Some(account) = self.account() {
            let stack = root.map(|(id, name)| vec![(id.into(), name.into())]).unwrap_or_default();
            self.inventory.folders.borrow_mut().insert(account.identity.id.clone(), stack);
        }
        self.inventory.page.set(0); *self.inventory.selected.borrow_mut() = None;
        self.browse_folder(false); self.refresh(false);
    }

    fn browse_folder(self: &Rc<Self>, more: bool) {
        if let Some(account) = self.account() {
            let (folder_id, _) = self.folder(&account);
            self.send(Request::Control(Command::Browse { account_id: account.identity.id.clone(), folder_id, more }));
        }
    }

    fn set_pin(self: &Rc<Self>, pinned: bool) {
        if let Some(account) = self.account() {
            if let Some(entry) = self.selected_entry(&account) {
                let account_id = account.identity.id.clone(); let entry_id = entry.id.clone();
                self.send(Request::Control(if entry.is_shortcut() { Command::PinShortcut { account_id, entry_id, pinned } }
                    else { Command::PinFile { account_id, entry_id, pinned } }));
            }
        }
    }

    fn refresh_inventory(&self, account: &Account, selection_changed: bool, enabled: bool) {
        let panel = &self.inventory;
        if selection_changed { panel.page.set(0); *panel.selected.borrow_mut() = None; panel.rows.borrow_mut().clear(); }
        let (folder, name) = self.folder(account);
        let listing = account.listings.iter().find(|listing| listing.folder_id == folder);
        let count = listing.map_or(0, |listing| listing.entries.len());
        let page = panel.page.get().min(count.saturating_sub(1) / INVENTORY_PAGE); panel.page.set(page);
        let start = page * INVENTORY_PAGE;
        let entries = listing.map_or(&[][..], |listing| &listing.entries[start..(start + INVENTORY_PAGE).min(count)]);
        let rows: Vec<_> = entries.iter().map(|entry| (entry.id.clone(), format!("{}\n{}", entry.name,
            if entry.is_shortcut() { "Drive shortcut — target in this account" } else if entry.is_folder() { "Folder" }
            else if entry.mime_type.starts_with("application/vnd.google-apps.") { "Google document — browser only" } else { "Ordinary file" }))).collect();
        if selection_changed || rows != *panel.rows.borrow() {
            while let Some(row) = panel.list.first_child() { panel.list.remove(&row); }
            for (_, text) in &rows { let row = label(text); row.set_margin_top(6); row.set_margin_bottom(6); panel.list.append(&row); }
            let selected = rows.iter().position(|row| Some(&row.0) == panel.selected.borrow().as_ref());
            *panel.rows.borrow_mut() = rows;
            if let Some(index) = selected { panel.list.select_row(panel.list.row_at_index(index as i32).as_ref()); }
            else { *panel.selected.borrow_mut() = None; }
        }
        // Same-root navigation clears logical selection without changing rows.
        if panel.selected.borrow().is_none() { panel.list.unselect_all(); }
        panel.location.set_text(&format!("{name} — {} — entries {}–{} of {count}. Only this page is displayed.",
            listing.map_or_else(|| "Not discovered; Refresh folder to load metadata".into(), |listing| format!("{:?}", listing.state)),
            if count == 0 { 0 } else { start + 1 }, (start + INVENTORY_PAGE).min(count)));
        let can_browse = enabled && account.activated;
        for button in [&panel.home, &panel.shared, &panel.drives, &panel.refresh] { button.set_sensitive(can_browse); }
        panel.parent.set_sensitive(can_browse && panel.folders.borrow().get(&account.identity.id).is_some_and(|stack| !stack.is_empty()));
        panel.more.set_sensitive(can_browse && !account.work_offline && !account.needs_reconnect && listing.is_some_and(|listing| listing.next_page.is_some() || listing.replay_pending));
        panel.previous.set_sensitive(page > 0);
        panel.next.set_sensitive(start + INVENTORY_PAGE < count);
        let entry = self.selected_entry(account);
        panel.browse.set_sensitive(can_browse && entry.is_some_and(Entry::is_folder));
        let pin = entry.and_then(|entry| account.pins.iter().find(|pin| pin.entry_id == entry.id));
        let pinned = pin.is_some() || entry.is_some_and(|entry| account.pinned_shortcuts.contains(&entry.id));
        let exception_count = pin.and_then(|pin| pin.progress.as_ref()).map_or(0, |progress| progress.exceptions.len());
        let exception_page = panel.exception_page.get().min(exception_count.saturating_sub(1) / 40);
        panel.exception_page.set(exception_page);
        panel.previous_exception.set_sensitive(exception_page > 0);
        panel.next_exception.set_sensitive((exception_page + 1) * 40 < exception_count);
        let failed = pin.is_some_and(|pin| matches!(pin.state, PinState::Error(_)));
        panel.pin.set_label(if failed { "Retry offline download" } else { "Make available offline" });
        panel.pin.set_sensitive(can_browse && entry.is_some_and(|entry| entry.is_folder() || entry.is_shortcut() || !entry.mime_type.starts_with("application/vnd.google-apps.")) && (!pinned || failed));
        panel.unpin.set_sensitive(can_browse && pinned);
        let text = entry.map(|entry| offline_status(account, entry, exception_page)).unwrap_or_else(|| "Select an item to see offline availability and exceptions.".into());
        if panel.status.text().as_str() != text { panel.status.set_text(&text); }
    }

    fn refresh_durable(&self, account: &Account, selection_changed: bool, enabled: bool) {
        let panel = &self.durable;
        if selection_changed {
            panel.pending_page.set(0); panel.pin_page.set(0); *panel.pin_selected.borrow_mut() = None;
        }
        let count = account.namespace_changes.len();
        let page = panel.pending_page.get().min(count.saturating_sub(1) / DURABLE_PAGE); panel.pending_page.set(page);
        let first = page * DURABLE_PAGE;
        let mut text = format!("Pending operations {}–{} of {count}. All remain pending until confirmed complete.\n", if count == 0 { 0 } else { first + 1 }, (first + DURABLE_PAGE).min(count));
        for change in account.namespace_changes.iter().skip(first).take(DURABLE_PAGE) {
            let _ = writeln!(text, "{} — {} — {}\n{}", change.entry_id, change.original.name,
                match &change.desired { None => "Permanent deletion pending", Some(desired) if desired.is_folder() => "Folder rename/move pending", Some(_) => "File rename/move pending" },
                change.error.as_deref().unwrap_or("Awaiting synchronization; not cloud completion"));
        }
        if panel.pending_status.text().as_str() != text { panel.pending_status.set_text(&text); }
        panel.pending_previous.set_sensitive(page > 0);
        panel.pending_next.set_sensitive(first + DURABLE_PAGE < count);
        let count = account.pins.len();
        let page = panel.pin_page.get().min(count.saturating_sub(1) / DURABLE_PAGE); panel.pin_page.set(page);
        let first = page * DURABLE_PAGE;
        let rows: Vec<_> = account.pins.iter().skip(first).take(DURABLE_PAGE).map(|pin| {
            let metadata = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.cached_entries).chain(&account.shortcut_targets)
                .chain(account.remote_files.iter().map(|file| &file.entry)).find(|entry| entry.id == pin.entry_id);
            let kind = if account.pinned_shortcuts.contains(&pin.entry_id) { "Shortcut target" }
                else if metadata.is_some_and(Entry::is_folder) || pin.progress.is_some() { "Folder" } else { "Ordinary file" };
            (pin.entry_id.clone(), format!("{}\n{kind} — {}", pin.entry_id, metadata.map_or("Metadata unavailable; retained identity", |entry| entry.name.as_str())))
        }).collect();
        if selection_changed || rows != *panel.pin_rows.borrow() {
            while let Some(row) = panel.pins.first_child() { panel.pins.remove(&row); }
            for (_, text) in &rows { panel.pins.append(&label(text)); }
            let selected = rows.iter().position(|row| Some(&row.0) == panel.pin_selected.borrow().as_ref());
            *panel.pin_rows.borrow_mut() = rows;
            if let Some(index) = selected { panel.pins.select_row(panel.pins.row_at_index(index as i32).as_ref()); }
            else { *panel.pin_selected.borrow_mut() = None; }
        }
        if panel.pin_selected.borrow().is_none() { panel.pins.unselect_all(); }
        panel.pin_previous.set_sensitive(page > 0);
        panel.pin_next.set_sensitive(first + DURABLE_PAGE < count);
        let selected = panel.pin_selected.borrow();
        let pin = account.pins.iter().find(|pin| Some(&pin.entry_id) == selected.as_ref());
        let text = pin.map(|pin| format!("{}\nAccount: {}\n{}\nRemoving offline intent permits eviction only; it never deletes cloud content or pending uploads. This action does not require current metadata, network access or permission to download.", pin.entry_id, account.identity.email, pin_state(&pin.state)))
            .unwrap_or_else(|| format!("Retained pins {}–{} of {count}. Select a pin to inspect or remove its intent.", if count == 0 { 0 } else { first + 1 }, (first + DURABLE_PAGE).min(count)));
        if panel.pin_status.text().as_str() != text { panel.pin_status.set_text(&text); }
        panel.unpin.set_sensitive(enabled && pin.is_some());
    }

    fn refresh(self: &Rc<Self>, mut selection_changed: bool) {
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
        let notice = snapshot.notice.as_deref().unwrap_or(if snapshot.authorizing { "Complete sign-in in your browser, or cancel sign-in." } else if snapshot.accounts.is_empty() { "No connected accounts. Connect Google to begin." } else { "" });
        self.notice.set_text(&match &snapshot.drive_presentation_error { Some(error) => format!("{notice}\nDesktop devices: {error}"), None => notice.into() });
        if let Some(error) = self.selected.borrow().as_ref().and_then(|id| snapshot.drive_unmount_errors.get(id)) {
            self.notice.set_text(&format!("{}\n{error}", self.notice.text()));
        }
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
            let summaries = self.summaries.borrow();
            let status = snapshot.accounts.iter().position(|item| item.identity.id == account.identity.id).and_then(|index| summaries.get(index)).map(String::as_str).unwrap_or("");
            let buffer = self.status.buffer();
            if buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).as_str() != status {
                buffer.set_text(&status);
            }
            let can_review = !matches!(account.mount, MountState::Mounted | MountState::Mounting);
            self.review.set_visible(can_review);
            self.actions.set_visible(account.activated);
            if selection_changed {
                self.mount.set_text(&account.mount_path.to_string_lossy());
                self.cache_budget.set(None); self.cache_dirty.set(false); self.cache_submitted.set(None);
                self.accept.set_active(false);
            }
            if self.cache_submitted.get() == Some(account.cache_bytes) { self.cache_dirty.set(false); self.cache_submitted.set(None); }
            if self.cache_budget.get() != Some(account.cache_bytes) {
                if !self.cache_dirty.get() { self.cache.set_text(&((account.cache_bytes.saturating_add(GIB - 1)) / GIB).to_string()); }
                self.cache_budget.set(Some(account.cache_bytes));
            }
            self.cache_edit_status.set_text(&if self.cache_dirty.get() {
                format!("Unsaved cache budget; currently applied: {} bytes. Save to apply your edit. External changes do not replace this edit.", account.cache_bytes)
            } else { format!("Applied to this account: {} bytes. Default for new accounts: 10 GiB.", account.cache_bytes) });
            self.activate.set_sensitive(enabled && self.accept.is_active());
            self.mount.set_sensitive(enabled);
            self.cache.set_sensitive(enabled);
            self.accept.set_sensitive(enabled);
            let authorizing = self.snapshot.borrow().authorizing;
            self.reconnect.set_sensitive(enabled && !authorizing && !account.work_offline);
            self.open.set_sensitive(enabled && matches!(account.mount, MountState::Mounted));
            self.mount_drive.set_sensitive(enabled && !matches!(account.mount, MountState::Mounted | MountState::Mounting));
            self.unmount.set_sensitive(enabled && matches!(account.mount, MountState::Mounted));
            self.disconnect_review.set_sensitive(enabled);
            let snapshot = self.snapshot.borrow();
            let reviewed = snapshot.disconnect_reviews.iter().find(|review| review.identity.id == account.identity.id);
            if selection_changed { self.disconnect_accept.set_active(false); self.disconnect_path.set_text(""); }
            if self.disconnect_accept.is_active() && reviewed.is_none() { self.disconnect_accept.set_active(false); }
            self.disconnect_export.set_sensitive(enabled && reviewed.is_some_and(|review| !review.removing));
            self.disconnect.set_sensitive(enabled && reviewed.is_some() && self.disconnect_accept.is_active());
            self.disconnect_text.set_text(&reviewed.map_or_else(|| "Review the selected identity before exporting or disconnecting.".into(), |review| format!(
                "Disconnect ONLY {} ({})\nStable account ID: {}\nMount: {} — {:?}\nPending uploads: {} | Conflicts: {} | Namespace work: {}\n{}\n{}\nNo remote contents are deleted. New work, missing bytes, export failure or busy files refuse removal.",
                review.identity.email, review.identity.name, review.identity.id, review.mount_path.display(), review.mount,
                review.pending_uploads, review.conflicts, review.namespace_changes,
                if review.removing { "Interrupted removal: this account is fenced. Confirm again to finish; other accounts remain usable." } else { "Resolve pending work or explicitly export it. Export is a recovery copy, NOT a successful cloud upload." },
                review.export.as_ref().map_or_else(|| "No durable export of this review.".into(), |export| format!("Durable export: {}", export.destination.display())))));
            self.sync.set_sensitive(enabled && !account.work_offline && !account.needs_reconnect && !account.checking);
            self.sync_status.set_text(if account.work_offline { "Sync now blocked: Work offline prohibits all new network access. Cached reads and durable local saves remain available." }
                else if account.needs_reconnect { "Sync now blocked: reconnect this account. Pending work and cached contents are preserved." }
                else if account.checking { "Sync now: checking remote metadata; pending uploads and pin requests are not proof of completion." }
                else if account.paused { "Background paused: uploads, automatic checks and pin downloads are held. Explicit on-demand opens and Sync now metadata checks remain available." }
                else { "Background running. Sync now requests a remote metadata check; completed uploads and offline availability are reported separately." });
            self.pause.set_active(account.paused);
            self.pause.set_label(if account.paused { "Resume background work" } else { "Pause background work" });
            self.offline.set_active(account.work_offline);
            self.pause.set_sensitive(enabled);
            self.conflicts.set_sensitive(enabled && !account.work_offline && !account.needs_reconnect);
            self.names.set_sensitive(enabled && !account.work_offline && !account.needs_reconnect);
            self.confirm.set_sensitive(enabled && !account.work_offline && !account.needs_reconnect);
            if selection_changed { self.decision.borrow_mut().take(); self.confirmation.set_visible(false); }
            self.pending_panels(account);
            self.offline.set_sensitive(enabled);
            self.save_cache.set_visible(account.activated);
            self.save_cache.set_sensitive(enabled);
            self.clean.set_sensitive(enabled);
            self.refresh_inventory(account, selection_changed, enabled);
            self.refresh_durable(account, selection_changed, enabled);
        }
        self.updating.set(false);
    }

    fn propose(&self, command: Command, text: String) {
        *self.decision.borrow_mut() = Some(command);
        self.confirmation_text.set_text(&format!("{text}\n\nApply reviewed choice confirms exactly THESE states. Newer local or Drive changes reject the decision and require a fresh review. Cancel makes no changes."));
        self.confirmation.set_visible(true);
        self.confirm.grab_focus();
    }

    fn choice(self: &Rc<Self>, card: &gtk::Box, title: &str, command: Command, text: String) {
        let button = gtk::Button::with_label(title);
        self.bind(&button, move |ui| ui.propose(command.clone(), text.clone()));
        card.append(&button);
    }

    fn name_input(self: &Rc<Self>, account: &str, item: &str, inspection: bool) -> gtk::Entry {
        let description = format!("{} — {item}", if inspection { "Inspection destination" } else { "Remote name" });
        let input = entry(&description);
        input.update_property(&[gtk::accessible::Property::Description(&description)]);
        let key = (account.to_owned(), item.to_owned(), inspection);
        if let Some(text) = self.name_edits.borrow().get(&key) { input.set_text(text); }
        let weak = Rc::downgrade(self);
        input.connect_changed(move |input| {
            if let Some(ui) = weak.upgrade() { ui.name_edits.borrow_mut().insert(key.clone(), input.text().to_string()); }
        });
        input
    }

    fn pending_panels(self: &Rc<Self>, account: &Account) {
        let mut blocked = String::from("Pending work stays protected. Ask the owner to restore item permissions, then Sync now to revalidate and retry. Reconnect repairs authorization only, not item permissions. No Trash or access-removal substitution. Remote folder deletion is unsupported and remains held.\n");
        for upload in &account.uploads {
            if let UploadState::Failed(error) = &upload.state { blocked.push_str(&format!("Upload {:?} | ID: {} | {error}\n", upload.entry.name, upload.entry_id)); }
        }
        for change in &account.namespace_changes {
            if let Some(error) = &change.error { blocked.push_str(&format!("Namespace {:?} | ID: {} | {error}\n", change.original.name, change.entry_id)); }
        }
        for (scope, error) in &account.discovery_holds { blocked.push_str(&format!("Held scope {scope}: {error}\n")); }
        self.blocked.set_text(&blocked);
        let changes: Vec<_> = account.namespace_changes.iter().filter(|change| account.conflicts.iter().any(|conflict| conflict.entry_id == change.entry_id)).collect();
        let key = serde_json::to_vec(&(&account.identity.id, &account.conflicts, changes)).expect("persistent conflict state serializes");
        if *self.conflict_state.borrow() != key {
            *self.conflict_state.borrow_mut() = key;
            while let Some(child) = self.conflicts.first_child() { self.conflicts.remove(&child); }
            self.conflicts.append(&label("Conflicts — choices preserve only the reviewed states. Unrelated eligible work continues syncing."));
            if account.conflicts.is_empty() { self.conflicts.append(&described("No pending conflicts.", "Conflict status")); }
            for conflict in &account.conflicts {
                let id = &conflict.entry_id;
                let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
                card.set_margin_top(8); card.set_margin_bottom(8);
                card.append(&described(&format!("Account: {} | stable ID: {}\nItem ID: {id}\nPending: {}", account.identity.email, account.identity.id, conflict.reason), &format!("Conflict — {id}")));
                let namespace = account.namespace_changes.iter().find(|change| change.entry_id == *id);
                let deletion = conflict.deletion_review.is_some() || conflict.deletion_journal.is_some()
                    || namespace.is_some_and(|change| change.desired.is_none())
                    || ["deletion versus", "move outside"].iter().any(|needle| conflict.reason.to_ascii_lowercase().contains(needle));
                let review_button = gtk::Button::with_label(&format!("Review versions — {id}"));
                let command = if deletion { Command::ReviewDeletionConflict { account_id: account.identity.id.clone(), entry_id: id.clone() } }
                    else { Command::ReviewConflict { account_id: account.identity.id.clone(), entry_id: id.clone() } };
                self.bind(&review_button, move |ui| ui.send(Request::Control(command.clone())));
                if namespace.is_none() || deletion { card.append(&review_button); }
                let identity = format!("Account: {} | stable ID: {} | item ID: {id}", account.identity.email, account.identity.id);
                if let Some(journal) = &conflict.journal {
                    card.append(&described(&format!("Saved {:?} resolution is pending / may be partially applied. Immutable saved versions and {} Drive preservation copies remain journaled across restart. Review current versions and retry the SAME choice; errors do not roll back completed remote steps or authorize another choice.\n{}", journal.choice, journal.copies.len(), conflict.reason), &format!("Pending resolution — {id}")));
                }
                if let Some(journal) = &conflict.deletion_journal {
                    card.append(&described(&format!("Saved {:?} resolution remains pending / may be partially applied. Survivor and intended destination are saved across restart. Attempted: {}; result recorded: {}; deletion recorded: {}. Review and retry the SAME choice.\n{}", journal.choice, journal.attempted, journal.result.is_some(), journal.deleted, conflict.reason), &format!("Pending resolution — {id}")));
                }
                if deletion {
                    if let Some(review) = &conflict.deletion_review {
                        let text = deletion_review(review);
                        card.append(&described(&text, &format!("Reviewed versions — {id}")));
                        for (title, choice) in [("Delete both", DeletionChoice::DeleteBoth), ("Keep edited on both", DeletionChoice::KeepEdited)] {
                            if conflict.deletion_journal.as_ref().is_some_and(|journal| journal.choice != choice) { continue; }
                            self.choice(&card, &format!("{title} — {id}"), Command::ResolveDeletionConflict { account_id: account.identity.id.clone(), entry_id: id.clone(), review: review.clone(), choice }, format!("{identity}\n{title}\n{text}"));
                        }
                    } else { card.append(&label("Review both sides before choosing. Missing access or uncertain disappearance never authorizes deletion.")); }
                } else if let Some(change) = namespace {
                    let local = change.desired.as_ref().map(|entry| format!("LOCAL namespace: {:?} | parents: {}", entry.name, entry.parents.join(", "))).unwrap_or_default();
                    if let Some(remote) = &change.observed {
                        let text = format!("{local}\n{}", drive_version(remote));
                        card.append(&described(&text, &format!("Reviewed versions — {id}")));
                        for (title, keep_local) in [("Keep local", true), ("Keep Drive", false)] {
                            self.choice(&card, &format!("{title} — {id}"), Command::ResolveNamespace { account_id: account.identity.id.clone(), entry_id: id.clone(), local: change.desired.clone().expect("namespace review has a desired entry"), remote: remote.clone(), keep_local }, format!("{identity}\n{title}: {}\n{text}", if keep_local { "apply the reviewed local rename/move" } else { "discard local namespace intent and restore reviewed Drive placement" }));
                        }
                    } else { card.append(&label("Drive state is uncertain. Sync now to revalidate; no namespace choice can be applied.")); }
                } else if let Some(review) = &conflict.review {
                    let text = content_review(review);
                    card.append(&described(&text, &format!("Reviewed versions — {id}")));
                    for (title, choice, consequence) in [("Keep local", ConflictChoice::KeepLocal, "Replace reviewed Drive contents with local bytes"), ("Keep Drive", ConflictChoice::KeepDrive, "Replace local bytes with reviewed Drive contents"), ("Keep both", ConflictChoice::KeepBoth, "Local keeps its original name; Drive version receives a dated Drive-conflict suffix with a collision counter, preserved on BOTH sides")] {
                        if conflict.journal.as_ref().is_some_and(|journal| journal.choice != choice) { continue; }
                        self.choice(&card, &format!("{title} — {id}"), Command::ResolveConflict { account_id: account.identity.id.clone(), entry_id: id.clone(), review: review.clone(), choice }, format!("{identity}\n{title}: {consequence}\n{text}"));
                    }
                } else { card.append(&label("Current review unavailable. Review versions to inspect both surviving states; no choice is applied by refreshing.")); }
                self.conflicts.append(&card);
                self.conflicts.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
        }
        let held: Vec<_> = account.listings.iter().flat_map(|listing| listing.entries.iter().filter_map(move |item| account.entry_hold(listing, item).map(|reason| (&listing.folder_id, &listing.state, listing.next_page.is_some() || listing.replay_pending, item, reason)))).collect();
        let key = serde_json::to_vec(&(&account.identity.id, held)).expect("persistent naming state serializes");
        if *self.name_state.borrow() != key {
            *self.name_state.borrow_mut() = key;
            while let Some(child) = self.names.first_child() { self.names.remove(&child); }
            self.names.append(&label("Naming blocks — duplicate or Linux-incompatible names are not silently remapped. Explicit remote rename is required for mounted exposure. Owner-denied rename does not prevent a permitted inspection download."));
            for listing in &account.listings {
                for item in &listing.entries {
                    let Some(reason) = account.entry_hold(listing, item) else { continue; };
                    let id = &item.id;
                    let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
                    card.set_margin_top(8); card.set_margin_bottom(8);
                    card.append(&described(&format!("Account: {} | stable ID: {}\nRemote name: {:?} | ID: {id} | parents: {} | version: {}\n{reason}\nReview permissions for current owner restrictions. Rename is conditional, never overwrites a sibling. Inspection is a separate copy, not a local name mapping or an upload.", account.identity.email, account.identity.id, item.name, item.parents.join(", "), item.version.as_deref().unwrap_or("unknown")), &format!("Naming block — {id}")));
                    let review = gtk::Button::with_label(&format!("Review permissions — {id}"));
                    let command = Command::ReviewName { account_id: account.identity.id.clone(), entry_id: id.clone() };
                    self.bind(&review, move |ui| ui.send(Request::Control(command.clone()))); card.append(&review);
                    let refresh = gtk::Button::with_label(&format!("Refresh folder — {id}"));
                    let command = Command::Browse { account_id: account.identity.id.clone(), folder_id: listing.folder_id.clone(), more: listing.next_page.is_some() || listing.replay_pending };
                    self.bind(&refresh, move |ui| ui.send(Request::Control(command.clone()))); card.append(&refresh);
                    let name = self.name_input(&account.identity.id, id, false); field(&card, "New Linux-compatible remote name", &name);
                    let rename = gtk::Button::with_label(&format!("Rename on Drive — {id}"));
                    let account_id = account.identity.id.clone(); let entry_id = id.clone(); let reviewed = item.clone();
                    self.bind(&rename, move |ui| {
                        let name = name.text().to_string();
                        ui.propose(Command::RenameRemote { account_id: account_id.clone(), entry_id: entry_id.clone(), reviewed: reviewed.clone(), name: name.clone() },
                            format!("Account ID: {account_id} | item ID: {entry_id}\nRename on Drive: {:?} → {name:?}\nReviewed version: {} | parents: {}. Owner permission and sibling collisions are revalidated; no existing sibling is overwritten.", reviewed.name, reviewed.version.as_deref().unwrap_or("unknown"), reviewed.parents.join(", ")));
                    }); card.append(&rename);
                    if !item.is_folder() && item.native_kind().is_none() {
                        let destination = self.name_input(&account.identity.id, id, true); field(&card, "Absolute inspection-copy path (existing parent, new filename)", &destination);
                        let inspect = gtk::Button::with_label(&format!("Save inspection copy — {id}"));
                        let account_id = account.identity.id.clone(); let entry_id = id.clone(); let reviewed = item.clone();
                        self.bind(&inspect, move |ui| {
                            let destination = PathBuf::from(destination.text().as_str());
                            ui.propose(Command::InspectName { account_id: account_id.clone(), entry_id: entry_id.clone(), reviewed: reviewed.clone(), destination: destination.clone() },
                                format!("Account ID: {account_id} | item ID: {entry_id}\nSave inspection copy of {:?} | version: {} | bytes: {}\nDestination: {}\nThis saves permitted contents to a new local file; it does not rename Drive, repair permissions, upload, or overwrite an existing destination.", reviewed.name, reviewed.version.as_deref().unwrap_or("unknown"), reviewed.size.as_deref().unwrap_or("unknown"), destination.display()));
                        }); card.append(&inspect);
                    }
                    self.names.append(&card); self.names.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                }
            }
        }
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
    let mut text = format!("{}\nAuthentication: {}\n{}; {}\nRemote check: {}\nLast successful check: {last}\nMount location: {}\nCache budget: {} bytes; evictable: {} bytes; protected: {} bytes; reclaimable now: {} bytes\nPending uploads: {pending}; namespace changes: {}; conflicts: {}\nDownloads: {}; cached: {}; offline pins: {}\n",
        if account.activated { mount } else { "Pending activation review".into() },
        if account.needs_reconnect { "Reconnect Google required" } else { "Connected" },
        if account.paused { "Background paused" } else { "Background running" },
        if account.work_offline { "Work offline" } else { "Online" },
        if account.checking { "Checking…" } else { "Idle" }, account.mount_path.display(), account.cache_bytes,
        account.cache_usage.evictable_bytes, account.cache_usage.protected_bytes, account.cache_usage.reclaimable_bytes,
        account.namespace_changes.len(), account.conflicts.len(),
        account.downloads.iter().filter(|download| download.state == ContentState::Downloading).count(),
        account.downloads.iter().filter(|download| matches!(download.state, ContentState::Cached { .. })).count(), account.pins.len());
    if let Some(error) = &account.check_error { let _ = writeln!(text, "Check error: {error}"); }
    if let Some(error) = &account.shared_drive_error { let _ = writeln!(text, "Shared Drives: {error}"); }
    // Keep layout bounded, not just string construction: complete inventories and
    // individual pin exceptions remain navigable in the metadata browser below.
    let _ = writeln!(text, "Discovered folders: {}. Up to 20 current items per category are shown below; select an item for offline details.", account.listings.len());
    for listing in account.listings.iter().filter(|listing| listing.state != crate::Discovery::Complete).take(20) { let _ = writeln!(text, "Discovery {}: {:?}; {} entries", listing.folder_id, listing.state, listing.entries.len()); }
    for upload in account.uploads.iter().filter(|upload| upload.state != UploadState::Uploaded).take(20) {
        let _ = writeln!(text, "Upload {} ({} bytes): {:?}", upload.entry.name, upload.entry.size.as_deref().unwrap_or("unknown"), upload.state);
    }
    if !account.namespace_changes.is_empty() { text.push_str("All namespace changes and their current errors are navigable in Pending operations below.\n"); }
    for conflict in account.conflicts.iter().take(20) { let _ = writeln!(text, "Conflict {}: {} — preserved pending explicit resolution", conflict.entry_id, conflict.reason); }
    for (scope, error) in account.discovery_holds.iter().take(20) { let _ = writeln!(text, "Held scope {scope}: {error}"); }
    for download in account.downloads.iter().filter(|download| matches!(download.state, ContentState::Failed(_))).take(20) { if let ContentState::Failed(error) = &download.state { let _ = writeln!(text, "Download {}: {error}", download.entry_id); } }
    for pin in account.pins.iter().filter(|pin| matches!(pin.state, PinState::Error(_))).take(20) { let _ = writeln!(text, "Offline pin {}: {}", pin.entry_id, pin_state(&pin.state)); }
    text
}

fn pin_state(state: &PinState) -> String {
    match state {
        PinState::Queued => "Queued — offline intent saved, contents not yet available".into(),
        PinState::Downloading { bytes, total } => format!("Downloading {bytes}/{total} bytes — partial contents are not available offline"),
        PinState::Available { bytes } => format!("Available offline — {bytes} completed bytes"),
        PinState::Error(error) => format!("Offline availability incomplete: {error}"),
    }
}

fn offline_status(account: &Account, entry: &Entry, exception_page: usize) -> String {
    let mut text = format!("{}\nAccount: {}\n", entry.name, account.identity.email);
    if entry.is_folder() { text.push_str("Folder pin intent includes future ordinary-file descendants.\n"); }
    if let Some(upload) = account.uploads.iter().find(|upload| upload.entry_id == entry.id || upload.remote_id.as_deref() == Some(entry.id.as_str())) {
        let _ = writeln!(text, "Upload: {:?}. Acknowledged local saves are durable pending work, not cloud completion.", upload.state);
    }
    if let Some(conflict) = account.conflicts.iter().find(|conflict| conflict.entry_id == entry.id) {
        let _ = writeln!(text, "Conflict held: {}. Cached local contents are preserved pending explicit resolution.", conflict.reason);
    }
    if entry.is_shortcut() { text.push_str("Shortcut target uses only the originating account; no account switching.\n"); }
    if !entry.is_folder() && !entry.is_shortcut() && entry.mime_type.starts_with("application/vnd.google-apps.") {
        text.push_str("Native Google document: browser only; offline file pinning and editing are unsupported.\n");
    }
    if let Some(pin) = account.pins.iter().find(|pin| pin.entry_id == entry.id) {
        let _ = writeln!(text, "{}", pin_state(&pin.state));
        if let Some(progress) = &pin.progress {
            let available = progress.entries.iter().filter(|entry| matches!(entry.state, PinState::Available { .. })).count();
            let bytes = progress.entries.iter().fold(0u64, |sum, entry| sum.saturating_add(match entry.state { PinState::Available { bytes } | PinState::Downloading { bytes, .. } => bytes, _ => 0 }));
            let _ = writeln!(text, "{available}/{} ordinary files available; {bytes} bytes downloaded; discovery {}; {} exceptions.", progress.entries.len(), if progress.discovery_complete { "complete" } else { "incomplete" }, progress.exceptions.len());
            let first = exception_page * 40;
            for exception in progress.exceptions.iter().skip(first).take(40) { let _ = writeln!(text, "Exception {}: {}", exception.entry_id, exception.reason); }
            if progress.exceptions.len() > 40 { let _ = writeln!(text, "Showing exceptions {}–{} of {}. Previous/Next pin exceptions reads every retained exception.", first + 1, (first + 40).min(progress.exceptions.len()), progress.exceptions.len()); }
        }
        if account.work_offline { text.push_str("Work offline: further downloads blocked; existing availability above is unchanged.\n"); }
        else if account.paused { text.push_str("Background paused: pin downloads held; explicit on-demand opens are allowed.\n"); }
        else if account.needs_reconnect { text.push_str("Authentication required: reconnect to continue downloads.\n"); }
    } else {
        if let Some((parent, state)) = account.pins.iter().find_map(|pin| pin.progress.as_ref().and_then(|progress| progress.entries.iter().find(|item| item.entry_id == entry.id)).map(|item| (&pin.entry_id, &item.state))) {
            let _ = writeln!(text, "Covered by folder/shortcut pin {parent}: {}. Unpin the parent to remove inherited protection, or add an independent pin here.", pin_state(state));
        } else { text.push_str("Not pinned. Cached copies may be evicted; no continued offline guarantee.\n"); }
        if let Some(download) = account.downloads.iter().find(|download| download.entry_id == entry.id && download.version == entry.version) {
            let _ = writeln!(text, "Content: {:?}", download.state);
        }
    }
    if let Some(error) = account.shortcut_errors.get(&entry.id) { let _ = writeln!(text, "Shortcut exception: {error}"); }
    text
}

/// Runs on the GTK/main thread, inside an active Tokio runtime. Closing this
/// window drops only this IPC adapter; it sends no cancel, quit or unmount.
/// Select an account and problem without applying any engine action.
pub fn run_targeted(client: Client, requested_route: Option<(String, String)>) -> Result<()> {
    gtk::init().context("Open graphical settings: GTK requires a working Wayland or X11 display")?;
    // Unique application activation launches the real settings window once and
    // presents it again from tray actions instead of accumulating duplicates.
    // Isolated runtime/state instances must never present another instance's
    // accounts (including acceptance fixtures sharing the user's session bus).
    use std::hash::{Hash, Hasher};
    let mut instance = std::collections::hash_map::DefaultHasher::new();
    std::env::var_os("XDG_RUNTIME_DIR").hash(&mut instance);
    std::env::var_os("XDG_STATE_HOME").hash(&mut instance);
    let application = gtk::Application::builder().application_id(format!("org.syncjetty.Settings.instance{:x}", instance.finish())).build();
    let pending_target = Rc::new(RefCell::new(requested_route.clone()));
    let timestamp = std::env::var("SYNCJETTY_ACTIVATION_TIMESTAMP").ok().and_then(|value| value.parse::<u32>().ok()).unwrap_or(0);
    let requested_timestamp = Rc::new(Cell::new(timestamp));
    let show_settings = gtk::gio::SimpleAction::new("show-settings", Some(<(String, String, u32)>::static_variant_type().as_ref()));
    let requested = pending_target.clone(); let requested_time = requested_timestamp.clone();
    show_settings.connect_activate(move |_, value| {
        if let Some((account, kind, timestamp)) = value.and_then(|v| v.get::<(String, String, u32)>()) {
            if !account.is_empty() { *requested.borrow_mut() = Some((account, kind)); }
            requested_time.set(timestamp);
        }
    });
    application.add_action(&show_settings);
    application.register(gtk::gio::Cancellable::NONE).context("Register graphical settings activation")?;
    if application.is_remote() {
        let (account, kind) = requested_route.unwrap_or_default();
        application.activate_action("show-settings", Some(&(account, kind, timestamp).to_variant()));
        // run() activates the primary with GTK's startup platform data and then
        // flushes/unregisters this remote invocation before it exits.
        let status = application.run_with_args(&["syncjetty-settings"]);
        if status != glib::ExitCode::SUCCESS { anyhow::bail!("Graphical settings activation exited with {status:?}"); }
        return Ok(());
    }
    // GtkApplication owns the window lifetime, activation and D-Bus shutdown.
    let window = gtk::Window::builder().title("Syncjetty Settings").default_width(900).default_height(780).build();
    window.set_application(Some(&application));
    let activate_window = window.downgrade();
    application.connect_activate(move |_| {
        if let Some(window) = activate_window.upgrade() {
            let timestamp = requested_timestamp.replace(0);
            if timestamp == 0 { window.present(); } else { window.present_with_time(timestamp); }
        }
    });
    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(16); root.set_margin_bottom(16); root.set_margin_start(16); root.set_margin_end(16);
    let header = label("Syncjetty — streamed Google Drive settings");
    header.add_css_class("title-2"); root.append(&header);
    let toolbar = buttons(&root, &["Connect Google", "Cancel sign-in", "Retry engine connection"]);
    root.append(&label("Up to four accounts. Closing this window leaves synchronization and pending work running.\nDisconnect reviews the selected identity and requires pending work resolved or explicitly exported before credentials/cache removal."));
    let notice = label("Connecting to the background engine…"); root.append(&notice);
    let error = label(""); error.add_css_class("error"); root.append(&error);
    let control_result = label(""); control_result.update_property(&[gtk::accessible::Property::Description("Control result")]); root.append(&control_result);
    let delivery = described("", "Desktop notification delivery"); root.append(&delivery);
    let scroll = gtk::ScrolledWindow::builder().vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let accounts = gtk::ListBox::new(); accounts.set_selection_mode(gtk::SelectionMode::Single);
    accounts.update_property(&[gtk::accessible::Property::Label("Google accounts")]);
    content.append(&label("Google accounts — select an account to review settings")); content.append(&accounts);
    let detail = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let heading = label(""); heading.add_css_class("title-3"); detail.append(&heading);
    heading.update_property(&[gtk::accessible::Property::Description("Selected account")]);
    let show_conflicts = gtk::Button::with_label("Show conflicts and naming"); detail.append(&show_conflicts);
    let navigation = described("", "Conflict navigation"); detail.append(&navigation);
    let show_offline = gtk::Button::with_label("Show offline availability"); detail.append(&show_offline);
    let status = gtk::TextView::builder().editable(false).cursor_visible(false).wrap_mode(gtk::WrapMode::WordChar).build();
    let status_scroll = gtk::ScrolledWindow::builder().min_content_height(220).hscrollbar_policy(gtk::PolicyType::Never).child(&status).build();
    detail.append(&status_scroll);
    let blocked = described("", "Blocked pending work"); detail.append(&blocked);
    let confirmation = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let confirmation_text = described("", "Resolution confirmation"); confirmation.append(&confirmation_text);
    let confirmation_buttons = buttons(&confirmation, &["Apply reviewed choice", "Cancel reviewed choice"]);
    confirmation.set_visible(false); detail.append(&confirmation);
    let conflicts = gtk::Box::new(gtk::Orientation::Vertical, 10); detail.append(&conflicts);
    let names = gtk::Box::new(gtk::Orientation::Vertical, 10); detail.append(&names);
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
    let cache_edit_status = label(""); cache_edit_status.update_property(&[gtk::accessible::Property::Description("Cache budget edit status")]); detail.append(&cache_edit_status);
    let actions = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let reconnect = gtk::Button::with_label("Reconnect Google"); detail.append(&reconnect);
    let disconnect_review = gtk::Button::with_label("Review disconnect"); detail.append(&disconnect_review);
    let disconnect_text = described("", "Disconnect review"); detail.append(&disconnect_text);
    let disconnect_path = entry("Disconnect export directory"); field(&detail, "Disconnect export directory", &disconnect_path);
    disconnect_path.set_placeholder_text(Some("New absolute recovery export directory"));
    let disconnect_export = gtk::Button::with_label("Export reviewed pending work"); detail.append(&disconnect_export);
    let disconnect_accept = gtk::ToggleButton::with_label("I reviewed this identity and resolved or exported its pending work"); detail.append(&disconnect_accept);
    let disconnect = gtk::Button::with_label("Disconnect reviewed account"); detail.append(&disconnect);
    let mut controls = vec![reconnect];
    controls.extend(buttons(&actions, &["Open streamed storage", "Mount drive", "Safely unmount", "Sync now", "Clean evictable cache"]));
    let pause = gtk::ToggleButton::with_label("Pause background work");
    let offline = gtk::ToggleButton::with_label("Work offline"); actions.append(&pause); actions.append(&offline);
    actions.append(&label("Pause stops background activity but permits explicit opens. Work offline prevents all network access. Already-started requests can finish.\nSaves are durable local pending work, not cloud completion. Safely unmount may fail while files or working directories are busy."));
    let viewport = scroll.downgrade();
    let contents = content.downgrade();
    let reviewed = confirmation.downgrade();
    let reviewed_text = confirmation_text.downgrade();
    let pending = blocked.downgrade();
    let navigation_result = navigation.downgrade();
    show_conflicts.connect_clicked(move |_| {
        if let (Some(viewport), Some(contents), Some(reviewed), Some(reviewed_text), Some(pending), Some(result)) = (viewport.upgrade(), contents.upgrade(), reviewed.upgrade(), reviewed_text.upgrade(), pending.upgrade(), navigation_result.upgrade()) {
            let confirming = reviewed.is_visible();
            let target = if confirming { reviewed_text } else { pending };
            if let Some(bounds) = target.compute_bounds(&contents) {
                viewport.vadjustment().set_value(f64::from(bounds.y()));
                result.set_text(if confirming { "Reviewed choice shown. Confirm the displayed versions or cancel without changes." } else { "Conflicts and naming shown. Review the pending work and choose an item below." });
            }
        }
    });
    let sync_status = label(""); sync_status.update_property(&[gtk::accessible::Property::Description("Sync availability")]); actions.append(&sync_status);
    let inventory = OfflinePanel::new(&actions);
    let durable = DurablePanel::new(&actions);
    let offline_status = inventory.status.downgrade();
    let viewport = scroll.downgrade();
    let contents = content.downgrade();
    let navigation_result = control_result.downgrade();
    show_offline.connect_clicked(move |_| {
        if let (Some(offline_status), Some(viewport), Some(contents)) = (offline_status.upgrade(), viewport.upgrade(), contents.upgrade()) {
            if let Some(bounds) = offline_status.compute_bounds(&contents) {
                viewport.vadjustment().set_value(f64::from(bounds.y()));
                if let Some(result) = navigation_result.upgrade() { result.set_text("Offline availability shown. Selected item status and exceptions are below."); }
            }
        }
    });
    detail.append(&actions); content.append(&detail); scroll.set_child(Some(&content)); root.append(&scroll);
    window.set_child(Some(&root));
    let close = gtk::Button::with_label("Close settings");
    let close_window = window.downgrade();
    close.connect_clicked(move |_| { if let Some(window) = close_window.upgrade() { window.close(); } });
    root.append(&close);
    status.update_property(&[gtk::accessible::Property::Description("Account status")]);
    notice.update_property(&[gtk::accessible::Property::Description("Notice")]);
    error.update_property(&[gtk::accessible::Property::Description("Action error")]);
    let (sender, mut requests) = tokio::sync::mpsc::channel(8);
    let (updates, receiver) = mpsc::channel();
    let worker = tokio::spawn(async move {
        let initial = client.ensure_running().await;
        let mut connected = initial.is_ok();
        // Build unbounded-inventory summaries off the GTK thread. Widgets only
        // render bounded text and the currently visible metadata page.
        let send = |result: Result<Snapshot>, action| updates.send(match result { Ok(state) => {
            let summaries = state.accounts.iter().map(account_status).collect(); Update::State(state, summaries, action)
        }, Err(error) => Update::Error(format!("{error:#}"), action) });
        if send(initial, None).is_err() { return; }
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                request = requests.recv() => {
                    let Some((serial, request)) = request else { break; };
                    let result = match request { Request::Control(command) => client.request(command).await, Request::Retry => client.ensure_running().await };
                    connected = result.is_ok() || connected;
                    let failed = result.is_err();
                    if send(result, Some(serial)).is_err() { break; }
                    if failed {
                        let current = client.request(Command::Snapshot).await;
                        connected = current.is_ok();
                        if let Ok(snapshot) = current { if send(Ok(snapshot), None).is_err() { break; } }
                    }
                }
                _ = interval.tick(), if connected => {
                    let result = client.request(Command::Snapshot).await;
                    connected = result.is_ok();
                    if send(result, None).is_err() { break; }
                }
            }
        }
    });
    let ui = Rc::new(Window {
        durable,
        control_result, pending_result: RefCell::new(None), control_serial: Cell::new(0),
        accounts, detail, heading, status, notice, error,
        connect: toolbar[0].clone(), cancel: toolbar[1].clone(), retry: toolbar[2].clone(), review, mount, cache, accept, activate, actions,
        conflicts, names, blocked, conflict_state: RefCell::new(Vec::new()), name_state: RefCell::new(Vec::new()), confirmation, confirmation_text,
        confirm: confirmation_buttons[0].clone(), dismiss: confirmation_buttons[1].clone(), decision: RefCell::new(None),
        snapshot: RefCell::new(Snapshot::default()), summaries: RefCell::new(Vec::new()), selected: RefCell::new(requested_route.as_ref().map(|(account, _)| account.clone())), identities: RefCell::new(Vec::new()), updating: Cell::new(false), busy: Cell::new(false), ready: Cell::new(false), cache_budget: Cell::new(None), cache_dirty: Cell::new(false), cache_submitted: Cell::new(None), cache_edit_status, sync_status, inventory, sender,
        name_edits: RefCell::new(std::collections::HashMap::new()),
        disconnect_review, disconnect_text, disconnect_path, disconnect_export, disconnect_accept, disconnect,
        reconnect: controls[0].clone(), open: controls[1].clone(), mount_drive: controls[2].clone(), unmount: controls[3].clone(), sync: controls[4].clone(), clean: controls[5].clone(), pause, offline, save_cache,
    });
    ui.wire(); ui.refresh(false);
    let surface = gtk::gio::bus_get_sync(gtk::gio::BusType::Session, gtk::gio::Cancellable::NONE).ok();
    let mut surface_owner = None;
    let mut surface_registration = None;
    if let Some(connection) = &surface {
        let info = gtk::gio::DBusNodeInfo::for_xml("<node><interface name='io.github.syncjetty.Settings'><method name='ShowProblem'><arg type='s' direction='in'/><arg type='s' direction='in'/></method></interface></node>")?;
        let pending = pending_target.clone();
        let native_window = window.clone();
        surface_registration = Some(connection.register_object("/io/github/syncjetty/Settings", &info.interfaces()[0])
            .method_call(move |_, _, _, _, _, parameters, invocation| {
                if let Some((account, kind)) = parameters.get::<(String, String)>() {
                    *pending.borrow_mut() = Some((account, kind)); native_window.present(); invocation.return_value(None);
                } else { invocation.return_dbus_error("io.github.syncjetty.InvalidTarget", "Expected account and problem category"); }
            }).build()?);
        surface_owner = Some(gtk::gio::bus_own_name_on_connection(connection, &crate::notifications::surface_name(), gtk::gio::BusNameOwnerFlags::NONE, |_, _| {}, |_, _| {}));
    }
    let updater = glib::timeout_add_local(Duration::from_millis(50), move || {
        while let Ok(update) = receiver.try_recv() {
            match update {
                Update::State(snapshot, summaries, action) => {
                    *ui.snapshot.borrow_mut() = snapshot; *ui.summaries.borrow_mut() = summaries; ui.ready.set(true);
                    delivery.set_text(&format!("{} Pending actionable problems: {}. Notification dismissal never resolves pending work.", ui.snapshot.borrow().notifications.status, ui.snapshot.borrow().notifications.problems.len()));
                    if let Some(serial) = action.filter(|serial| *serial == ui.control_serial.get()) {
                        ui.busy.set(false); ui.error.set_text("");
                        ui.control_result.set_text(&format!("Control {serial}: {}", ui.pending_result.borrow_mut().take().unwrap_or_else(|| "Control applied; remote completion and offline availability are reported separately.".into())));
                    }
                }
                Update::Error(error, action) => {
                    if let Some(serial) = action.filter(|serial| *serial == ui.control_serial.get()) {
                        ui.busy.set(false); ui.pending_result.borrow_mut().take();
                        ui.control_result.set_text(&format!("Control {serial} failed; inspect the action error and retry after correcting its cause."));
                    }
                    ui.decision.borrow_mut().take(); ui.confirmation.set_visible(false);
                    ui.error.set_text(&format!("Action/engine error: {error}. Nothing is retried automatically. Review the current states or refresh the folder after correcting the cause."));
                }
            }
            ui.refresh(false);
        }
        if ui.ready.get() {
            let route = pending_target.borrow_mut().take();
            if let Some((account, kind)) = route {
                let index = ui.snapshot.borrow().accounts.iter().position(|a| a.identity.id == account);
                if let Some(index) = index {
                    *ui.selected.borrow_mut() = Some(account);
                    ui.refresh(true);
                    ui.accounts.select_row(ui.accounts.row_at_index(index as i32).as_ref());
                    let target: gtk::Widget = if kind == "authentication" { ui.reconnect.clone().upcast() }
                        else if kind == "conflict" || kind == "scope" || kind == "name" { ui.blocked.clone().upcast() }
                        else { ui.status.clone().upcast() };
                    if let Some(bounds) = target.compute_bounds(&content) { scroll.vadjustment().set_value(f64::from(bounds.y())); }
                    target.grab_focus();
                    if kind != "account" {
                        ui.control_result.set_text(&format!("Notification opened this account's {kind} state. Review the current engine state below; no resolution was applied."));
                    }
                } else { ui.error.set_text("Notification account is no longer connected; no account was changed."); }
            }
        }
        glib::ControlFlow::Continue
    });
    let status = application.run_with_args(&["syncjetty-settings"]);
    updater.remove(); worker.abort(); window.destroy();
    if let (Some(connection), Some(registration)) = (surface, surface_registration) { let _ = connection.unregister_object(registration); }
    if let Some(owner) = surface_owner { gtk::gio::bus_unown_name(owner); }
    if status != glib::ExitCode::SUCCESS { anyhow::bail!("Graphical settings exited with {status:?}"); }
    Ok(())
}
