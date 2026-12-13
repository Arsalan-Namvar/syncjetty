use async_trait::async_trait;
use std::{collections::HashMap, io::Write, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

pub const ORIGINAL: &[u8] = b"original remote bytes\0\xff\n";
pub const REMOTE: &[u8] = b"new remote bytes\0\xfe\n";
pub const LOCAL: &[u8] = b"durably saved local bytes\0\xfd\n";

pub struct Vault;
impl CredentialStore for Vault {
    fn remove(&self, _: &str) -> anyhow::Result<()> { anyhow::bail!("Stateless discovery fixture does not support account removal") }
    fn load(&self, _: &str) -> anyhow::Result<Credentials> { Ok(credentials()) }
    fn save(&self, _: &str, _: &Credentials) -> anyhow::Result<()> { Ok(()) }
}
fn credentials() -> Credentials { Credentials { access_token: "alice".into(), refresh_token: "alice-refresh".into() } }

#[derive(Clone)]
pub struct Item { pub metadata: RemoteFile, pub bytes: Vec<u8> }
pub fn entry(id: &str, name: &str, parent: &str, folder: bool) -> Entry {
    Entry { shortcut: None, id: id.into(), name: name.into(),
    mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
    parents: if parent.is_empty() { vec![] } else { vec![parent.into()] },
    modified_time: None, size: (!folder).then(|| ORIGINAL.len().to_string()),
    version: Some("1".into()), content_revision: (!folder).then(|| "checksum-original".into()), access: None, }
}
#[derive(Clone)]
struct Event { id: String, removed: bool, confirmed: Option<Entry> }
pub struct State {
    pub items: HashMap<String, Item>,
    pub injected_entries: Vec<Entry>,
    pub downloaded_ids: Vec<String>,
    pub mutations: Vec<String>,
    events: Vec<Event>,
    pub scope_error: Option<ProviderError>,
    pub list_error: Option<ProviderError>,
    pub changes_error: Option<ProviderError>,
    pub fail_cursor: Option<String>,
    pub downloads_unavailable: bool,
    pub uploads_unavailable: bool,
    pub inspections_unavailable: bool,
    pub paginate: bool,
    pub incomplete: bool,
    pub race_on_first_page: bool,
    listing: Option<Vec<Entry>>,
    next_id: u64,
}
pub struct Cloud(pub Mutex<State>);
impl Cloud {
    pub fn new() -> Arc<Self> {
        let mut items = HashMap::new();
        for (id, name, parent, folder) in [("root", "Root", "", true), ("folder", "Folder", "root", true), ("existing", "existing.bin", "root", false), ("safe", "safe.bin", "root", false)] {
            items.insert(id.into(), Item { metadata: RemoteFile { entry: entry(id, name, parent, folder), revision: "etag-1".into(), can_edit: true, can_add_children: true }, bytes: if folder { vec![] } else { ORIGINAL.to_vec() } });
        }
        Arc::new(Self(Mutex::new(State { items, injected_entries: vec![], downloaded_ids: vec![], mutations: vec![], events: vec![], scope_error: None, list_error: None, changes_error: None, fail_cursor: None, downloads_unavailable: false, uploads_unavailable: false, inspections_unavailable: false, paginate: false, incomplete: false, race_on_first_page: false, listing: None, next_id: 0 })))
    }
    pub fn item(&self, id: &str) -> Item { self.0.lock().unwrap().items[id].clone() }
    pub fn add(&self, id: &str, name: &str) {
        let mut s = self.0.lock().unwrap();
        s.items.insert(id.into(), Item { metadata: RemoteFile { entry: entry(id, name, "root", false), revision: "etag-1".into(), can_edit: true, can_add_children: true }, bytes: ORIGINAL.to_vec() });
        s.events.push(Event { id: id.into(), removed: false, confirmed: None });
    }
    pub fn edit(&self, id: &str, bytes: &[u8]) {
        let mut s = self.0.lock().unwrap();
        let serial = s.events.len() + 1;
        let item = s.items.get_mut(id).unwrap();
        item.bytes = bytes.to_vec();
        item.metadata.entry.size = Some(bytes.len().to_string());
        item.metadata.entry.version = Some(format!("content-{serial}"));
        item.metadata.entry.content_revision = Some(format!("checksum-content-{serial}"));
        item.metadata.revision = format!("etag-content-{serial}");
        s.events.push(Event { id: id.into(), removed: false, confirmed: None });
    }
    pub fn move_to(&self, id: &str, name: &str, parent: &str) {
        let mut s = self.0.lock().unwrap();
        let serial = s.events.len() + 1;
        let item = s.items.get_mut(id).unwrap();
        item.metadata.entry.name = name.into();
        item.metadata.entry.parents = vec![parent.into()];
        item.metadata.entry.version = Some(format!("metadata-{serial}"));
        item.metadata.revision = format!("etag-metadata-{serial}");
        s.events.push(Event { id: id.into(), removed: false, confirmed: None });
    }
    pub fn remove(&self, id: &str, confirmed: bool) {
        let mut s = self.0.lock().unwrap();
        let item = s.items.remove(id).unwrap();
        s.events.push(Event { id: id.into(), removed: true, confirmed: confirmed.then_some(item.metadata.entry) });
    }
}
#[async_trait]
impl Drive for Cloud {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        Ok((Identity { id: "alice".into(), name: "Alice".into(), email: "alice@example.test".into(), root_id: "root".into() }, credentials()))
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> { Ok(value.clone()) }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        assert_eq!(credentials.access_token, "alice");
        let s = self.0.lock().unwrap();
        if let Some(error) = &s.scope_error { return Err(error.clone()); }
        if s.items.get(folder).is_some_and(|i| i.metadata.entry.id == folder && i.metadata.entry.is_folder()) { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok(self.0.lock().unwrap().events.len().to_string()) }
    
    async fn list(&self, _: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        let mut s = self.0.lock().unwrap();
        if let Some(error) = &s.list_error { return Err(error.clone()); }
        let mut entries: Vec<_> = s.items.values().filter(|i| i.metadata.entry.parents.iter().any(|p| p == folder)).map(|i| i.metadata.entry.clone()).collect();
        entries.extend(s.injected_entries.iter().cloned());
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        if s.paginate && folder == "root" {
            if page.is_none() { s.listing = Some(entries); }
            entries = s.listing.clone().unwrap();
            let offset = if page.is_none() { 0 } else { 1 };
            let next_page = (offset == 0).then(|| "last-page".into());
            let entries = if offset == 0 { entries.into_iter().take(1).collect() } else { entries.into_iter().skip(1).collect() };
            if page.is_none() && s.race_on_first_page {
                s.race_on_first_page = false;
                s.items.insert("arrival".into(), Item { metadata: RemoteFile { entry: entry("arrival", "arrival.bin", "root", false), revision: "etag-arrival".into(), can_edit: true, can_add_children: true }, bytes: ORIGINAL.to_vec() });
                s.events.push(Event { id: "arrival".into(), removed: false, confirmed: None });
            }
            return Ok(Page { entries, next_page, incomplete: s.incomplete });
        }
        Ok(Page { entries, next_page: None, incomplete: s.incomplete })
    }
    async fn changes(&self, _: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        let s = self.0.lock().unwrap();
        if let Some(error) = &s.changes_error { return Err(error.clone()); }
        if s.fail_cursor.as_deref() == Some(cursor) { return Err(ProviderError::Unavailable); }
        let offset: usize = cursor.parse().map_err(|_| ProviderError::InvalidResponse)?;
        if offset > s.events.len() { return Err(ProviderError::InvalidResponse); }
        let changes = s.events.get(offset).map(|event| MetadataChange {
            id: event.id.clone(), removed: event.removed,
            // Changes expose current state, not an old snapshot of the event.
            entry: if event.removed { event.confirmed.clone() } else { s.items.get(&event.id).map(|i| i.metadata.entry.clone()) },
        }).into_iter().collect();
        let next = offset + usize::from(offset < s.events.len());
        Ok(ChangesPage { changes, next_page: (next < s.events.len()).then(|| next.to_string()), new_start: (next >= s.events.len()).then(|| s.events.len().to_string()) })
    }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        let state = self.0.lock().unwrap();
        if state.inspections_unavailable { return Err(ProviderError::Unavailable); }
        let mut remote = state.items.get(id).map(|item| item.metadata.clone()).ok_or(ProviderError::NotFound)?;
        // Google v2 inspection has validators/capabilities but no v3 presentation metadata.
        remote.entry.access = None;
        Ok(remote)
    }
    async fn shortcut_target(&self, credentials: &Credentials, shortcut: &Entry) -> Result<Entry, ProviderError> {
        let target = &shortcut.shortcut.as_ref().ok_or(ProviderError::InvalidResponse)?.target_id;
        Ok(self.inspect(credentials, target).await?.entry)
    }
    async fn download(&self, _: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        let bytes = {
            let mut s = self.0.lock().unwrap();
            s.downloaded_ids.push(entry.id.clone());
            if s.downloads_unavailable { return Err(ProviderError::Unavailable); }
            s.items.get(&entry.id).ok_or(ProviderError::NotFound)?.bytes.clone()
        };
        tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable)
    }
    async fn reserve_id(&self, _: &Credentials) -> Result<String, ProviderError> {
        let mut state = self.0.lock().unwrap();
        state.next_id += 1;
        Ok(format!("reserved-{}", state.next_id))
    }
    async fn upload(&self, _: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        {
            let mut state = self.0.lock().unwrap();
            state.mutations.push(format!("upload:{}", request.entry.id));
            if state.uploads_unavailable { return Err(ProviderError::Unavailable); }
        }
        let bytes = tokio::fs::read(source).await.map_err(|_| ProviderError::Unavailable)?;
        let mut s = self.0.lock().unwrap();
        if request.expected_revision.is_none() {
            if s.items.contains_key(&request.entry.id) { return Err(ProviderError::Conflict); }
            let metadata = RemoteFile { entry: request.entry.clone(), revision: "etag-created".into(), can_edit: true, can_add_children: request.entry.is_folder() };
            s.items.insert(request.entry.id.clone(), Item { metadata, bytes: vec![] });
        }
        let serial = s.events.len() + 1;
        let item = s.items.get_mut(&request.entry.id).ok_or(ProviderError::NotFound)?;
        if request.expected_revision.as_deref().is_some_and(|expected| expected != item.metadata.revision) { return Err(ProviderError::Conflict); }
        item.bytes = bytes;
        item.metadata.entry = request.entry.clone();
        item.metadata.entry.content_revision = (!item.metadata.entry.is_folder()).then(|| format!("checksum-upload-{serial}"));
        item.metadata.entry.version = Some(format!("uploaded-{serial}"));
        item.metadata.revision = format!("etag-upload-{serial}");
        let result = item.metadata.clone();
        s.events.push(Event { id: request.entry.id.clone(), removed: false, confirmed: None });
        Ok(result)
    }
    async fn mutate_namespace(&self, _: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        let mut state = self.0.lock().unwrap();
        state.mutations.push(format!("namespace:{}", expected.entry.id));
        let item = state.items.get(&expected.entry.id).ok_or(ProviderError::NotFound)?;
        if item.metadata.revision != expected.revision { return Err(ProviderError::Conflict); }
        if desired.is_some() || expected.entry.is_folder() { return Err(ProviderError::Conflict); }
        state.items.remove(&expected.entry.id);
        state.events.push(Event { id: expected.entry.id.clone(), removed: true, confirmed: Some(expected.entry.clone()) });
        Ok(None)
    }
}

pub fn open(database: &Path, cloud: &Arc<Cloud>) -> Engine { Engine::open(database, Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap() }
pub async fn connect(engine: &Engine) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    super::support::settled(engine).await;
}
pub async fn connect_metadata(engine: &Engine, mount: &Path) {
    connect(engine).await;
    // Activation is required even for the public metadata interface. A mount
    // failure without FUSE does not prevent metadata discovery.
    engine.command(Command::Activate { account_id: "alice".into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
}
pub async fn browse(engine: &Engine, folder: &str, more: bool) -> Snapshot {
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: folder.into(), more }).await.unwrap();
    super::support::settled(engine).await
}
pub fn listing<'a>(snapshot: &'a Snapshot, folder: &str) -> &'a Listing { snapshot.accounts[0].listings.iter().find(|l| l.folder_id == folder).unwrap() }
pub fn ids(snapshot: &Snapshot, folder: &str) -> Vec<String> {
    let mut ids: Vec<_> = listing(snapshot, folder).entries.iter().map(|e| e.id.clone()).collect();
    ids.sort(); ids
}
pub fn fuse_enabled() -> bool { std::env::var("SYNCJETTY_TEST_FUSE").as_deref() == Ok("1") }
pub async fn wait_for(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = engine.command(Command::Snapshot).await.unwrap();
            if ready(&s) { return s; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("public state did not reach expected outcome")
}
pub async fn mounted(engine: &Engine) {
    wait_for(engine, |s| {
        if let MountState::Failed(reason) = &s.accounts[0].mount { panic!("real FUSE mount failed: {reason}"); }
        s.accounts[0].mount == MountState::Mounted
    }).await;
}
pub async fn activate(engine: &Engine, mount: &Path) {
    engine.command(Command::Activate { account_id: "alice".into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mounted(engine).await;
    browse(engine, "root", false).await;
}
pub async fn read(path: PathBuf) -> Vec<u8> { tokio::task::spawn_blocking(move || std::fs::read(path).unwrap()).await.unwrap() }
pub async fn save(path: PathBuf, bytes: &[u8]) {
    let bytes = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap();
        file.write_all(&bytes).unwrap(); file.sync_all().unwrap();
    }).await.unwrap();
}
