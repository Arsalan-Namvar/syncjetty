use async_trait::async_trait;
use std::{collections::{HashMap, VecDeque}, io::Write, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

pub const ORIGINAL: &[u8] = b"original bytes\0\xff";
pub const SAVED: &[u8] = b"durable local edit\0\xfe";
pub const REMOTE: &[u8] = b"concurrent remote edit\0\xfd";

#[derive(Default)]
pub struct Vault;
impl CredentialStore for Vault {
    fn remove(&self, _: &str) -> anyhow::Result<()> { anyhow::bail!("Stateless controls fixture does not support account removal") }
    fn load(&self, account: &str) -> anyhow::Result<Credentials> {
        Ok(Credentials { access_token: account.into(), refresh_token: account.into() })
    }
    fn save(&self, _: &str, _: &Credentials) -> anyhow::Result<()> { Ok(()) }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub requests: usize,
    pub checks: usize,
    pub downloads: usize,
    pub uploads: usize,
    pub authorizations: usize,
}
#[derive(Clone)]
struct Item { remote: RemoteFile, bytes: Vec<u8> }
#[derive(Default)]
struct AccountCloud {
    items: HashMap<String, Item>,
    effects: Effects,
    failure: Option<ProviderError>,
    download_failure: Option<ProviderError>,
}

pub struct CheckGate {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}
pub struct Cloud {
    accounts: Mutex<HashMap<String, AccountCloud>>,
    identities: Mutex<VecDeque<String>>,
    check_gate: Mutex<Option<Arc<CheckGate>>>,
    fail_changes: std::sync::atomic::AtomicBool,
}
impl Cloud {
    pub fn new() -> Arc<Self> {
        let accounts = ["alice", "bob", "carol", "dave"].into_iter().map(|account| {
            let items = [("root", "Root", true), ("file", "file.bin", false), ("pin", "pin.bin", false), ("cold", "cold.bin", false)]
                .into_iter().map(|(id, name, folder)| {
                    let entry = Entry {
                        id: id.into(), name: name.into(), shortcut: None,
                        mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
                        parents: if folder { vec![] } else { vec!["root".into()] },
                        modified_time: None, size: (!folder).then(|| ORIGINAL.len().to_string()),
                        version: Some("1".into()), content_revision: (!folder).then(|| "content-1".into()),
                        access: Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: true, can_add_children: true }),
                    };
                    (id.into(), Item { remote: RemoteFile { entry, revision: "etag-1".into(), can_edit: true, can_add_children: true }, bytes: if folder { vec![] } else { ORIGINAL.to_vec() } })
                }).collect();
            (account.into(), AccountCloud { items, ..Default::default() })
        }).collect();
        Arc::new(Self { accounts: Mutex::new(accounts), identities: Mutex::new(VecDeque::from(["alice".into(), "bob".into()])), check_gate: Mutex::new(None), fail_changes: std::sync::atomic::AtomicBool::new(false) })
    }
    pub fn gate_next_check(&self) -> Arc<CheckGate> {
        let gate = Arc::new(CheckGate { entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new() });
        *self.check_gate.lock().unwrap() = Some(gate.clone());
        gate
    }
    pub fn fail_next_changes(&self) { self.fail_changes.store(true, std::sync::atomic::Ordering::SeqCst); }
    fn effect(&self, credentials: &Credentials, operation: impl FnOnce(&mut Effects)) -> Result<(), ProviderError> {
        let mut accounts = self.accounts.lock().unwrap();
        let account = accounts.get_mut(&credentials.access_token).expect("account-scoped credentials");
        account.effects.requests += 1;
        operation(&mut account.effects);
        if let Some(error) = &account.failure { return Err(error.clone()); }
        Ok(())
    }
    pub fn effects(&self, account: &str) -> Effects { self.accounts.lock().unwrap()[account].effects.clone() }
    pub fn fail(&self, account: &str, error: Option<ProviderError>) { self.accounts.lock().unwrap().get_mut(account).unwrap().failure = error; }
    pub fn fail_download(&self, account: &str, error: Option<ProviderError>) { self.accounts.lock().unwrap().get_mut(account).unwrap().download_failure = error; }
    pub fn bytes(&self, account: &str, id: &str) -> Vec<u8> { self.accounts.lock().unwrap()[account].items[id].bytes.clone() }
    pub fn replace(&self, account: &str, id: &str, bytes: &[u8]) {
        let mut accounts = self.accounts.lock().unwrap();
        let item = accounts.get_mut(account).unwrap().items.get_mut(id).unwrap();
        item.bytes = bytes.to_vec();
        item.remote.revision.push('x');
        item.remote.entry.version = Some(item.remote.revision.clone());
        item.remote.entry.content_revision = Some(item.remote.revision.clone());
        item.remote.entry.size = Some(bytes.len().to_string());
    }
    pub fn next_identity(&self, account: &str) { self.identities.lock().unwrap().push_front(account.into()); }
}

#[async_trait]
impl Drive for Cloud {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let account = self.identities.lock().unwrap().pop_front().expect("authorization identity");
        let credentials = Vault.load(&account).unwrap();
        self.effect(&credentials, |e| e.authorizations += 1)?;
        Ok((Identity { id: account.clone(), email: format!("{account}@example.test"), name: account, root_id: "root".into() }, credentials))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> {
        self.effect(credentials, |_| {})?;
        Ok(credentials.clone())
    }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        self.effect(credentials, |_| {})?;
        if folder == "root" { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn list(&self, credentials: &Credentials, parent: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        self.effect(credentials, |e| e.checks += 1)?;
        Ok(Page { entries: self.accounts.lock().unwrap()[&credentials.access_token].items.values().filter(|item| item.remote.entry.parents.iter().any(|id| id == parent)).map(|item| item.remote.entry.clone()).collect(), next_page: None, incomplete: false })
    }
    async fn list_shared(&self, credentials: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        self.effect(credentials, |e| e.checks += 1)?;
        Ok(Page { entries: vec![], next_page: None, incomplete: false })
    }
    async fn shared_drives(&self, credentials: &Credentials, _: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        self.effect(credentials, |e| e.checks += 1)?;
        Ok(SharedDrivesPage { drives: vec![], next_page: None })
    }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        self.effect(credentials, |e| e.checks += 1)?;
        Ok("cursor".into())
    }
    async fn changes(&self, credentials: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        self.effect(credentials, |e| e.checks += 1)?;
        if self.fail_changes.swap(false, std::sync::atomic::Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        let gate = self.check_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
        let changes = self.accounts.lock().unwrap()[&credentials.access_token].items.values().filter(|item| !item.remote.entry.is_folder()).map(|item| MetadataChange { id: item.remote.entry.id.clone(), removed: false, entry: Some(item.remote.entry.clone()) }).collect();
        Ok(ChangesPage { changes, next_page: None, new_start: Some("cursor".into()) })
    }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.effect(credentials, |_| {})?;
        self.accounts.lock().unwrap()[&credentials.access_token].items.get(id).map(|item| item.remote.clone()).ok_or(ProviderError::NotFound)
    }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.effect(credentials, |e| e.downloads += 1)?;
        if let Some(error) = &self.accounts.lock().unwrap()[&credentials.access_token].download_failure { return Err(error.clone()); }
        let bytes = self.bytes(&credentials.access_token, &entry.id);
        tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable)
    }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.effect(credentials, |e| e.uploads += 1)?;
        let bytes = tokio::fs::read(source).await.map_err(|_| ProviderError::Unavailable)?;
        let mut accounts = self.accounts.lock().unwrap();
        let item = accounts.get_mut(&credentials.access_token).unwrap().items.get_mut(&request.entry.id).ok_or(ProviderError::NotFound)?;
        if request.expected_revision.as_deref() != Some(item.remote.revision.as_str()) { return Err(ProviderError::Conflict); }
        item.bytes = bytes;
        item.remote.entry = request.entry.clone();
        item.remote.revision.push('u');
        item.remote.entry.version = Some(item.remote.revision.clone());
        item.remote.entry.content_revision = Some(item.remote.revision.clone());
        item.remote.entry.size = Some(item.bytes.len().to_string());
        Ok(item.remote.clone())
    }
}

pub fn open(database: &Path, cloud: &Arc<Cloud>) -> Engine {
    Engine::open(database, Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap()
}
pub fn account<'a>(snapshot: &'a Snapshot, id: &str) -> &'a Account {
    snapshot.accounts.iter().find(|account| account.identity.id == id).unwrap()
}
pub async fn wait(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if ready(&snapshot) { return snapshot; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("account control outcome did not arrive")
}
pub async fn settled(engine: &Engine) -> Snapshot {
    wait(engine, |s| !s.authorizing && s.accounts.iter().all(|a| !a.checking && a.listings.iter().all(|l| l.state != Discovery::Loading))).await
}
pub async fn mounted(engine: &Engine, id: &str) {
    wait(engine, |s| {
        let mount = &account(s, id).mount;
        if let MountState::Failed(error) = mount { panic!("real FUSE mount failed: {error}"); }
        *mount == MountState::Mounted
    }).await;
}
pub async fn connect(engine: &Engine, id: &str, mount: &Path) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    wait(engine, |s| !s.authorizing && s.accounts.iter().any(|a| a.identity.id == id)).await;
    engine.command(Command::Activate { account_id: id.into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mounted(engine, id).await;
    engine.command(Command::Browse { account_id: id.into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(engine, |s| account(s, id).listings.iter().any(|l| l.folder_id == "root" && l.state == Discovery::Complete)).await;
    settled(engine).await;
}
pub async fn pause(engine: &Engine, id: &str, paused: bool) {
    engine.command(Command::SetPaused { account_id: id.into(), paused }).await.unwrap();
    settled(engine).await;
}
pub async fn offline(engine: &Engine, id: &str, offline: bool) {
    engine.command(Command::SetOffline { account_id: id.into(), offline }).await.unwrap();
    settled(engine).await;
}
pub async fn check(engine: &Engine, id: &str) -> Snapshot {
    engine.command(Command::SyncNow { account_id: id.into() }).await.unwrap();
    settled(engine).await
}
pub async fn read(path: PathBuf) -> std::io::Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || std::fs::read(path)).await.unwrap()
}
pub async fn save(path: PathBuf, bytes: &[u8]) {
    let bytes = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
    }).await.unwrap();
}
pub async fn background_window() {
    // Observe at least one real two-second daemon polling interval; no simulated FUSE or clock.
    tokio::time::sleep(Duration::from_millis(2300)).await;
}
pub fn fuse_enabled() -> bool {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() {
        eprintln!("SKIPPED real FUSE controls acceptance explicitly; not mount evidence");
        false
    } else { true }
}
