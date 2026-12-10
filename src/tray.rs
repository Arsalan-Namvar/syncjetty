//! StatusNotifierItem/dbusmenu adapter; synchronization and safe shutdown belong
//! exclusively to the daemon. GIO needs a session bus, not a GTK/X11 window.
use crate::{Account, Command, ContentState, MountState, PinState, Snapshot, UploadState, ipc::Client};
use anyhow::{Context, Result, bail};
use gtk::{gio, glib, prelude::*};
use std::{cell::{Cell, RefCell}, collections::{BTreeMap, HashMap}, os::unix::process::CommandExt, process::{Command as Process, Stdio}, rc::Rc, sync::mpsc, time::Duration};

const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const SNI: &str = "org.kde.StatusNotifierItem";
const DBUSMENU: &str = "com.canonical.dbusmenu";
const XML: &str = r#"<node>
<interface name="org.kde.StatusNotifierItem">
 <property name="Category" type="s" access="read"/><property name="Id" type="s" access="read"/>
 <property name="Title" type="s" access="read"/><property name="Status" type="s" access="read"/>
 <property name="WindowId" type="u" access="read"/><property name="IconName" type="s" access="read"/>
 <property name="IconPixmap" type="a(iiay)" access="read"/><property name="OverlayIconName" type="s" access="read"/>
 <property name="OverlayIconPixmap" type="a(iiay)" access="read"/><property name="AttentionIconName" type="s" access="read"/>
 <property name="AttentionIconPixmap" type="a(iiay)" access="read"/><property name="AttentionMovieName" type="s" access="read"/>
 <property name="ToolTip" type="(sa(iiay)ss)" access="read"/><property name="ItemIsMenu" type="b" access="read"/>
 <property name="Menu" type="o" access="read"/>
 <method name="ProvideXdgActivationToken"><arg type="s" direction="in"/></method>
 <method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
 <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
 <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
 <method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
 <signal name="NewTitle"/><signal name="NewIcon"/><signal name="NewAttentionIcon"/>
 <signal name="NewToolTip"/><signal name="NewStatus"><arg type="s"/></signal>
</interface>
<interface name="com.canonical.dbusmenu">
 <property name="Version" type="u" access="read"/><property name="TextDirection" type="s" access="read"/>
 <property name="Status" type="s" access="read"/><property name="IconThemePath" type="as" access="read"/>
 <method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
 <method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/></method>
 <method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
 <method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
 <method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
 <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
 <method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/></method>
 <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
 <signal name="ItemsPropertiesUpdated"><arg type="a(ia{sv})"/><arg type="a(ias)"/></signal>
</interface></node>"#;

type Properties = BTreeMap<String, glib::Variant>;
#[derive(Clone)]
enum Action { Control(Command), Settings(Option<String>, &'static str), Tui, Retry }
struct Node { id: i32, properties: Properties, children: Vec<Node> }
#[derive(Default)]
struct Activation { token: Option<String>, timestamp: u32 }

// The host obtains this one-shot token from its own user interaction. Never
// manufacture one in this windowless process or reuse it for another sender.
#[derive(Default)]
struct HostActivation { pending: Option<(String, String)> }
impl HostActivation {
    fn take(&mut self, sender: Option<&str>, timestamp: u32) -> Activation {
        let token = self.pending.take().and_then(|(owner, token)| (Some(owner.as_str()) == sender).then_some(token));
        Activation { token, timestamp }
    }
}
impl Node {
    fn new(id: i32, label: &str, enabled: bool) -> Self {
        Self { id, properties: BTreeMap::from([("label".into(), label.to_variant()), ("enabled".into(), enabled.to_variant()), ("visible".into(), true.to_variant())]), children: vec![] }
    }
    fn layout(&self, depth: i32, names: &[String]) -> glib::Variant {
        let properties = self.filtered(names);
        let children: Vec<glib::Variant> = if depth == 0 { vec![] } else { self.children.iter().map(|n| n.layout(if depth < 0 { -1 } else { depth - 1 }, names)).collect() };
        // Vec<Variant> encodes av: every recursive layout is wrapped once.
        glib::Variant::tuple_from_iter([self.id.to_variant(), properties.to_variant(), children.to_variant()])
    }
    fn filtered(&self, names: &[String]) -> Properties {
        self.properties.iter().filter(|(k, _)| names.is_empty() || names.contains(k)).map(|(k,v)| (k.clone(),v.clone())).collect()
    }
    fn find(&self, id: i32) -> Option<&Node> { if self.id == id { Some(self) } else { self.children.iter().find_map(|n| n.find(id)) } }
    fn all(&self, out: &mut Vec<i32>) { out.push(self.id); for child in &self.children { child.all(out); } }
}
struct State {
    snapshot: Snapshot,
    connected: bool,
    connection_error: Option<String>,
    action_error: Option<String>,
    infrastructure: Option<String>,
    account_ids: HashMap<String, i32>,
    next_id: i32,
    revision: u32,
    emitted_revision: Cell<u32>,
    root: Node,
    actions: HashMap<i32, Action>,
    busy: bool,
}
impl State {
    fn new() -> Self { Self { snapshot: Snapshot::default(), connected: false, connection_error: Some("Connecting to daemon…".into()), action_error: None, infrastructure: Some("Waiting for a StatusNotifier host".into()), account_ids: HashMap::new(), next_id: 100, revision: 0, emitted_revision: Cell::new(u32::MAX), root: Node::new(0, "Syncjetty", true), actions: HashMap::new(), busy: false } }
    fn attention(&self) -> bool { self.connection_error.is_some() || self.action_error.is_some() || self.infrastructure.is_some() || self.snapshot.accounts.iter().any(|a| a.needs_reconnect || a.check_error.is_some() || a.shared_drive_error.is_some() || !a.conflicts.is_empty() || !a.discovery_holds.is_empty() || a.pins.iter().any(|p| matches!(p.state, PinState::Error(_))) || a.downloads.iter().any(|d| matches!(d.state, ContentState::Failed(_))) || a.namespace_changes.iter().any(|n| n.error.is_some()) || a.uploads.iter().any(|u| matches!(u.state, UploadState::Failed(_)))) }
    fn summary(&self) -> String {
        if let Some(error) = &self.connection_error { return format!("Daemon unavailable — {error}"); }
        if let Some(error) = &self.action_error { return format!("Action failed — {error}"); }
        if let Some(error) = &self.infrastructure { return error.clone(); }
        format!("{} account(s) — background engine connected", self.snapshot.accounts.len())
    }
    fn rebuild(&mut self) {
        self.actions.clear();
        let mut root = Node::new(0, "Syncjetty", true);
        root.children.push(Node::new(1, &self.summary(), false));
        if let Some(error) = &self.action_error { root.children.push(Node::new(2, &format!("Action failed: {error}"), false)); }
        if let Some(error) = &self.infrastructure { root.children.push(Node::new(3, error, false)); }
        if self.busy { root.children.push(Node::new(4, "Waiting for daemon action…", false)); }
        if let Some(notice) = &self.snapshot.notice { root.children.push(Node::new(6, notice, false)); }
        if !self.connected && !self.snapshot.accounts.is_empty() { root.children.push(Node::new(5, "Last known account state (not current)", false)); }
        for account in &self.snapshot.accounts {
            let base = *self.account_ids.entry(account.identity.id.clone()).or_insert_with(|| { let id = self.next_id; self.next_id += 10; id });
            let mut item = Node::new(base, &format!("{} — {}", account.identity.email, account_state(account)), true);
            item.properties.insert("children-display".into(), "submenu".to_variant());
            item.children.push(Node::new(base + 1, &format!("Account {} · {}", account.identity.id, account.mount_path.display()), false));
            let pause_id = base + if account.paused { 6 } else { 2 };
            let mut pause = Node::new(pause_id, if account.paused { "Resume background work" } else { "Pause background work" }, self.connected && !self.busy && account.activated);
            pause.properties.insert("toggle-type".into(), "checkmark".to_variant());
            pause.properties.insert("toggle-state".into(), i32::from(account.paused).to_variant());
            item.children.push(pause);
            self.actions.insert(pause_id, Action::Control(Command::SetPaused { account_id: account.identity.id.clone(), paused: !account.paused }));
            item.children.push(Node::new(base + 3, "Open streamed storage", self.connected && !self.busy && account.mount == MountState::Mounted));
            self.actions.insert(base + 3, Action::Control(Command::OpenStorage { account_id: account.identity.id.clone() }));
            if account.needs_reconnect { item.children.push(Node::new(base + 4, "Reconnect Google — review account", self.connected)); self.actions.insert(base + 4, Action::Settings(Some(account.identity.id.clone()), "authentication")); }
            item.children.push(Node::new(base + 5, "Pause permits explicit opens; Resume does not disable Work offline", false));
            item.children.push(Node::new(base + 7, "Pending work — review", self.connected));
            self.actions.insert(base + 7, Action::Settings(Some(account.identity.id.clone()), "pending"));
            item.children.push(Node::new(base + 8, "Account settings", self.connected));
            self.actions.insert(base + 8, Action::Settings(Some(account.identity.id.clone()), "settings"));
            let mut offline = Node::new(base + 9, if account.work_offline { "Go online" } else { "Work offline" }, self.connected && !self.busy && account.activated);
            offline.properties.insert("toggle-type".into(), "checkmark".to_variant());
            offline.properties.insert("toggle-state".into(), i32::from(account.work_offline).to_variant());
            item.children.push(offline);
            self.actions.insert(base + 9, Action::Control(Command::SetOffline { account_id: account.identity.id.clone(), offline: !account.work_offline }));
            root.children.push(item);
        }
        for (id, label, action, enabled) in [
            (10, "Open Syncjetty workspace", Action::Settings(None, "account"), true),
            (11, "Open keyboard interface", Action::Tui, true),
            (12, "Retry engine connection", Action::Retry, !self.busy),
            (13, "Quit Syncjetty safely", Action::Control(Command::Quit), self.connected && !self.busy),
        ] { root.children.push(Node::new(id, label, enabled)); self.actions.insert(id, action); }
        if self.root.layout(-1, &[]) != root.layout(-1, &[]) {
            self.root = root;
            self.revision = self.revision.wrapping_add(1);
        }
    }
}
fn account_state(a: &Account) -> String {
    let mut parts = vec![if a.needs_reconnect { "Authentication required" } else if a.work_offline { "Work offline" } else if a.paused { "Paused" } else if a.checking { "Checking" } else { "Background active" }.to_string(), format!("{:?}", a.mount)];
    if a.paused && a.work_offline { parts.push("Paused".into()); }
    let pending = a.uploads.iter().filter(|u| u.state != UploadState::Uploaded).count() + a.namespace_changes.len();
    parts.push(format!("{pending} pending · {} conflicts", a.conflicts.len()));
    if let Some(error) = &a.check_error { parts.push(error.clone()); }
    if let Some(error) = &a.shared_drive_error { parts.push(error.clone()); }
    for upload in &a.uploads { if let UploadState::Failed(error) = &upload.state { parts.push(error.clone()); } }
    for change in &a.namespace_changes { if let Some(error) = &change.error { parts.push(error.clone()); } }
    for pin in &a.pins { if let PinState::Error(reason) = &pin.state { parts.push(format!("Offline pin {} incomplete: {reason} — review/retry in settings", pin.entry_id)); } }
    for download in &a.downloads { if let ContentState::Failed(reason) = &download.state { parts.push(format!("Download {} failed: {reason} — open again to retry", download.entry_id)); } }
    for (scope, reason) in &a.discovery_holds { parts.push(format!("Discovery held for {scope}: {reason} — review in settings")); }
    parts.join(" · ")
}

fn launch(mode: &'static str, account_id: Option<String>, problem: &'static str, activation: Activation, failures: mpsc::Sender<Update>) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut process = if mode == "workspace" {
        let mut p = Process::new(&exe); p.arg(mode).arg("--problem").arg(problem);
        if let Some(account_id) = account_id { p.arg("--account").arg(account_id); }
        p
    } else {
        // Prefer the desktop's terminal dispatcher. No shell interpolation and no
        // terminal that merely echoes a command instead of running the real TUI.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let available = |name: &str| std::env::split_paths(&path).any(|p| p.join(name).is_file());
        let (terminal, flag) = [("xdg-terminal-exec", "--"), ("kitty", "--"), ("konsole", "-e"), ("gnome-terminal", "--"), ("xterm", "-e")].into_iter().find(|(name,_)| available(name)).context("No supported terminal found; install xdg-terminal-exec or kitty/konsole/gnome-terminal/xterm")?;
        let mut p = Process::new(terminal);
        if terminal == "kitty" { p.args(["--title", "Syncjetty keyboard interface"]); }
        p.arg(flag).arg(&exe).arg("tui"); p
    };
    // Forward only the host's one-shot activation token to the real launcher.
    process.env_remove("XDG_ACTIVATION_TOKEN").env_remove("DESKTOP_STARTUP_ID");
    if let Some(token) = activation.token { process.env("XDG_ACTIVATION_TOKEN", token); }
    if mode == "workspace" { process.env("SYNCJETTY_ACTIVATION_TIMESTAMP", activation.timestamp.to_string()); }
    let mut child = process.stdin(Stdio::null()).process_group(0).spawn().with_context(|| format!("Launch actual {mode} interface"))?;
    if mode == "workspace" {
        // The launcher exits only after the actual renderer acknowledges its
        // selected review. Keep failure visible; spawning is not navigation.
        let status = child.wait()?;
        if !status.success() { bail!("Workspace review could not open: {status}; check the installed graphical bundle, display and account connection, then retry"); }
        return Ok(());
    }
    std::thread::sleep(Duration::from_millis(200));
    if let Some(status) = child.try_wait()? { if !status.success() { bail!("{mode} launcher exited: {status}; inspect display/terminal infrastructure"); } return Ok(()); }
    std::thread::spawn(move || {
        if let Ok(status) = child.wait() {
            if !status.success() {
                let _ = failures.send(Update::Launch(Err(anyhow::anyhow!("{mode} launcher exited: {status}; review desktop display/terminal infrastructure"))));
            }
        }
    });
    Ok(())
}
fn emit(connection: &gio::DBusConnection, state: &State) {
    if state.emitted_revision.replace(state.revision) == state.revision { return; }
    let _ = connection.emit_signal(None, MENU, DBUSMENU, "LayoutUpdated", Some(&(state.revision, 0i32).to_variant()));
    let _ = connection.emit_signal(None, ITEM, SNI, "NewToolTip", None);
    let _ = connection.emit_signal(None, ITEM, SNI, "NewIcon", None);
    let _ = connection.emit_signal(None, ITEM, SNI, "NewStatus", Some(&(if state.attention() { "NeedsAttention" } else { "Active" },).to_variant()));
}
fn dispatch(state: &Rc<RefCell<State>>, sender: &tokio::sync::mpsc::Sender<(Action, Activation)>, id: i32, activation: Activation) -> Result<()> {
    let mut state = state.borrow_mut();
    let node = state.root.find(id).context("Menu item is no longer available")?;
    if node.properties.get("enabled").and_then(|v| v.get::<bool>()) != Some(true) { bail!("Action unavailable; refresh the menu and review daemon state"); }
    let Some(action) = state.actions.get(&id).cloned() else { return Ok(()); };
    sender.try_send((action, activation)).context("Tray action queue is busy")?;
    state.busy = true;
    Ok(())
}

enum Update { Poll(Result<Snapshot>), Action(Result<Snapshot>, bool), Launch(Result<()>) }

/// Attach without owning the engine or a window. Losing the host is visible on
/// stderr and in the retained menu; watcher restarts are registered automatically.
pub fn run(client: Client) -> Result<()> {
    let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).context("Tray unavailable: no user D-Bus session")?;
    let reply = connection.call_sync(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", Some(&("org.syncjetty.Tray", 4u32).to_variant()), None, gio::DBusCallFlags::NONE, 3000, gio::Cancellable::NONE)?;
    if reply.get::<(u32,)>() != Some((1,)) { bail!("A Syncjetty tray is already running on this session bus"); }
    let info = gio::DBusNodeInfo::for_xml(XML)?;
    let state = Rc::new(RefCell::new(State::new())); state.borrow_mut().rebuild();
    let activation = Rc::new(RefCell::new(HostActivation::default()));
    let main_loop = glib::MainLoop::new(None, false);
    let (sender, mut requests) = tokio::sync::mpsc::channel::<(Action, Activation)>(8);
    let (updates, receiver) = mpsc::channel();
    let worker = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(750));
        if updates.send(Update::Poll(client.ensure_running().await)).is_err() { return; }
        loop {
            let update = tokio::select! {
                _ = interval.tick() => Update::Poll(client.request(Command::Snapshot).await),
                action = requests.recv() => match action {
                    None => break,
                    Some((Action::Control(command), _)) => { let quit = matches!(command, Command::Quit); Update::Action(client.request(command).await, quit) },
                    Some((Action::Retry, _)) => Update::Action(client.ensure_running().await, false),
                    Some((Action::Settings(account_id, problem), activation)) => Update::Launch(launch("workspace", account_id, problem, activation, updates.clone())),
                    Some((Action::Tui, activation)) => Update::Launch(launch("tui", None, "account", activation, updates.clone())),
                }
            };
            if updates.send(update).is_err() { break; }
        }
    });
    let item_state = state.clone(); let item_sender = sender.clone();
    let item_activation = activation.clone();
    let item = connection.register_object(ITEM, &info.lookup_interface(SNI).unwrap()).property(move |_,_,_,_,name| {
        let state = item_state.borrow();
        let pixmaps: Vec<(i32,i32,Vec<u8>)> = vec![];
        match name {
            "Category" => "ApplicationStatus".to_variant(), "Id" => "syncjetty".to_variant(), "Title" => "Syncjetty".to_variant(),
            "Status" => (if state.attention() { "NeedsAttention" } else { "Active" }).to_variant(),
            "WindowId" => 0u32.to_variant(), "ItemIsMenu" => true.to_variant(),
            "Menu" => glib::variant::ObjectPath::try_from(MENU).unwrap().to_variant(),
            "IconName" => (if state.attention() { "dialog-warning" } else { "folder-cloud" }).to_variant(),
            "AttentionIconName" => "dialog-warning".to_variant(), "OverlayIconName" | "AttentionMovieName" => "".to_variant(),
            "ToolTip" => ("folder-cloud", pixmaps, "Syncjetty", state.summary()).to_variant(),
            _ => pixmaps.to_variant(),
        }
    }).method_call(move |_,sender,_,_,name,parameters,invocation| {
        if name == "ProvideXdgActivationToken" {
            if let (Some(sender), Some((token,))) = (sender, parameters.get::<(String,)>()) {
                item_activation.borrow_mut().pending = (!token.is_empty()).then(|| (sender.to_owned(), token));
            }
            invocation.return_value(None);
        } else if name == "Activate" || name == "SecondaryActivate" {
            let activation = item_activation.borrow_mut().take(sender, 0);
            match item_sender.try_send((Action::Settings(None, "account"), activation)) { Ok(()) => invocation.return_value(None), Err(error) => invocation.return_dbus_error("org.syncjetty.ActionFailed", &error.to_string()) }
        } else { invocation.return_value(None); }
    }).build()?;
    let menu_state = state.clone(); let menu_sender = sender.clone();
    let menu = connection.register_object(MENU, &info.lookup_interface(DBUSMENU).unwrap()).property(|_,_,_,_,name| match name {
        "Version" => 3u32.to_variant(), "TextDirection" => "ltr".to_variant(), "Status" => "normal".to_variant(), _ => Vec::<String>::new().to_variant(),
    }).method_call(move |connection,host,_,_,name,parameters,invocation| {
        let result: Result<glib::Variant> = (|| {
            match name {
                "GetLayout" => {
                    let (id, depth, names) = parameters.get::<(i32,i32,Vec<String>)>().context("Invalid layout arguments")?;
                    let state = menu_state.borrow(); let node = state.root.find(id).context("Unknown menu item")?;
                    Ok(glib::Variant::tuple_from_iter([state.revision.to_variant(), node.layout(depth, &names)]))
                }
                "GetGroupProperties" => {
                    let (mut ids, names) = parameters.get::<(Vec<i32>,Vec<String>)>().context("Invalid property arguments")?;
                    let state = menu_state.borrow(); if ids.is_empty() { state.root.all(&mut ids); }
                    let values: Vec<_> = ids.iter().filter_map(|id| state.root.find(*id).map(|n| (*id,n.filtered(&names)))).collect(); Ok((values,).to_variant())
                }
                "GetProperty" => {
                    let (id,name) = parameters.get::<(i32,String)>().context("Invalid property arguments")?;
                    let state = menu_state.borrow(); let value = state.root.find(id).and_then(|n| n.properties.get(&name)).context("Unknown menu property")?; Ok((value.clone(),).to_variant())
                }
                "Event" => {
                    let (id,event,_,timestamp) = parameters.get::<(i32,String,glib::Variant,u32)>().context("Invalid event arguments")?;
                    if event == "clicked" { dispatch(&menu_state, &menu_sender, id, activation.borrow_mut().take(host, timestamp))?; } Ok(().to_variant())
                }
                "EventGroup" => {
                    let (events,) = parameters.get::<(Vec<(i32,String,glib::Variant,u32)>,)>().context("Invalid events")?;
                    let failed: Vec<_> = events.into_iter().filter_map(|(id,event,_,timestamp)| (event == "clicked" && dispatch(&menu_state,&menu_sender,id,activation.borrow_mut().take(host, timestamp)).is_err()).then_some(id)).collect(); Ok((failed,).to_variant())
                }
                "AboutToShow" => Ok((false,).to_variant()),
                "AboutToShowGroup" => Ok((Vec::<i32>::new(),Vec::<i32>::new()).to_variant()),
                _ => bail!("Unknown dbusmenu method"),
            }
        })();
        if let Err(error) = &result { menu_state.borrow_mut().action_error = Some(format!("{error:#}")); }
        menu_state.borrow_mut().rebuild(); emit(&connection, &menu_state.borrow());
        match result { Ok(value) => invocation.return_value(Some(&value)), Err(error) => invocation.return_dbus_error("org.syncjetty.ActionFailed", &format!("{error:#}")) }
    }).build()?;
    let watcher_state = state.clone(); let watcher_connection = connection.clone();
    let watch = gio::bus_watch_name_on_connection(&connection, WATCHER, gio::BusNameWatcherFlags::NONE, move |_,_,_| {
        let state = watcher_state.clone(); let connection = watcher_connection.clone();
        let name = connection.unique_name().unwrap().to_string();
        connection.clone().call(Some(WATCHER), "/StatusNotifierWatcher", WATCHER, "RegisterStatusNotifierItem", Some(&(name,).to_variant()), None, gio::DBusCallFlags::NONE, 3000, gio::Cancellable::NONE, move |result| {
            let mut state = state.borrow_mut();
            state.infrastructure = result.err().map(|error| format!("Tray registration failed: {error}"));
            if let Some(error) = &state.infrastructure { eprintln!("syncjetty: {error}"); }
            state.rebuild(); emit(&connection,&state);
        });
    }, {
        let state = state.clone(); let connection = connection.clone();
        move |_,_| { let mut state = state.borrow_mut(); state.infrastructure = Some("Tray unavailable: no StatusNotifier watcher/host. Enable your desktop's tray host; the daemon remains running.".into()); eprintln!("syncjetty: {}", state.infrastructure.as_ref().unwrap()); state.rebuild(); emit(&connection,&state); }
    });
    let host_state = state.clone(); let host_connection = connection.clone();
    let host_timer = glib::timeout_add_local(Duration::from_secs(3), move || {
        let state = host_state.clone(); let connection = host_connection.clone();
        connection.clone().call(Some(WATCHER), "/StatusNotifierWatcher", "org.freedesktop.DBus.Properties", "Get", Some(&(WATCHER, "IsStatusNotifierHostRegistered").to_variant()), None, gio::DBusCallFlags::NONE, 2000, gio::Cancellable::NONE, move |result| {
            let available = result.ok().and_then(|v| v.get::<(glib::Variant,)>()).and_then(|(v,)| v.get::<bool>()) == Some(true);
            let mut state = state.borrow_mut();
            if !available {
                let message = "Tray unavailable: no registered StatusNotifier host; enable a compatible desktop panel";
                if state.infrastructure.as_deref() != Some(message) { eprintln!("syncjetty: {message}"); }
                state.infrastructure = Some(message.into());
            }
            else if state.infrastructure.as_deref().is_some_and(|s| s.starts_with("Tray unavailable:")) { state.infrastructure = None; }
            state.rebuild(); emit(&connection,&state);
        });
        glib::ControlFlow::Continue
    });
    let timer_state = state.clone(); let timer_connection = connection.clone(); let close_loop = main_loop.clone();
    let timer = glib::timeout_add_local(Duration::from_millis(100), move || {
        while let Ok(update) = receiver.try_recv() {
            let mut state = timer_state.borrow_mut();
            match update {
                Update::Poll(Ok(snapshot)) => { state.snapshot = snapshot; state.connected = true; state.connection_error = None; },
                Update::Poll(Err(error)) => { state.connected = false; state.connection_error = Some(format!("{error:#}")); },
                Update::Action(result, quit) => {
                    state.busy = false;
                    match result { Ok(snapshot) => { state.snapshot = snapshot; state.connected = true; state.connection_error = None; state.action_error = None; if quit { close_loop.quit(); } }, Err(error) => state.action_error = Some(format!("{error:#}")) }
                },
                Update::Launch(result) => { state.busy = false; state.action_error = result.err().map(|e| format!("{e:#}")); },
            }
            state.rebuild(); emit(&timer_connection,&state);
        }
        glib::ControlFlow::Continue
    });
    main_loop.run();
    timer.remove(); host_timer.remove(); gio::bus_unwatch_name(watch); worker.abort();
    connection.unregister_object(menu)?; connection.unregister_object(item)?;
    let _ = connection.call_sync(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "ReleaseName", Some(&("org.syncjetty.Tray",).to_variant()), None, gio::DBusCallFlags::NONE, 3000, gio::Cancellable::NONE);
    Ok(())
}
