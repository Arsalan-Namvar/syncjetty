mod support;

use async_trait::async_trait;
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::Duration};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

const FOLDER: &str = "application/vnd.google-apps.folder";
const SHORTCUT: &str = "application/vnd.google-apps.shortcut";
const PAYLOAD: &[u8] = b"target bytes\0not shortcut metadata\xff\n";

#[derive(Default)]
struct Vault(Mutex<HashMap<String, Credentials>>);
impl CredentialStore for Vault {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.0.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> { Ok(self.0.lock().unwrap()[id].clone()) }
    fn save(&self, id: &str, credentials: &Credentials) -> anyhow::Result<()> { self.0.lock().unwrap().insert(id.into(), credentials.clone()); Ok(()) }
}

fn entry(id: &str, name: &str, parent: &str, mime: &str) -> Entry {
    Entry { id: id.into(), name: name.into(), mime_type: mime.into(), parents: if parent.is_empty() { vec![] } else { vec![parent.into()] }, modified_time: None, size: (mime == "application/octet-stream").then(|| PAYLOAD.len().to_string()), version: Some("1".into()), content_revision: (mime == "application/octet-stream").then(|| "original-content".into()), access: None, shortcut: None }
}
fn shortcut(id: &str, name: &str, target: &str, mime: &str) -> Entry {
    let mut item = entry(id, name, "root-a", SHORTCUT);
    item.shortcut = Some(ShortcutDetails { target_id: target.into(), target_mime_type: mime.into(), target_resource_key: Some("resource-key".into()) });
    item
}

struct Cloud {
    items: Mutex<HashMap<String, (RemoteFile, Vec<u8>)>>,
    authorizations: AtomicUsize,
    offline: AtomicBool,
    deny_mutation: AtomicBool,
    uploads: AtomicUsize,
    resolutions: Mutex<Vec<(String, String)>>,
    downloads: Mutex<Vec<(String, String)>>,
    mutations: Mutex<Vec<String>>,
    changes: Mutex<Vec<MetadataChange>>,
    download_gate: Mutex<Option<(String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}
impl Cloud {
    fn new() -> Self {
        let entries = vec![
            entry("root-a", "Root A", "", FOLDER), entry("root-b", "Root B", "", FOLDER),
            entry("destination", "destination", "root-a", FOLDER),
            entry("outside", "Targets", "root-a", FOLDER),
            entry("target", "outside-root.bin", "outside", "application/octet-stream"),
            entry("other-only", "private.bin", "root-b", "application/octet-stream"),
            entry("shared-folder", "Shared target", "outside", FOLDER),
            entry("child", "child-exact.bin", "shared-folder", "application/octet-stream"),
            entry("team-root", "Team", "root-a", FOLDER),
            entry("team-file", "team.bin", "team-root", "application/octet-stream"),
            entry("team-ancestor", "Team ancestor", "team-root", FOLDER),
            entry("team-folder", "Team folder", "team-ancestor", FOLDER),
            entry("team-child", "team-child.bin", "team-folder", "application/octet-stream"),
            entry("native", "Native target", "outside", "application/vnd.google-apps.document"),
            shortcut("file-link", "file-link", "target", "application/octet-stream"),
            shortcut("folder-link", "folder-link", "shared-folder", FOLDER),
            shortcut("team-link", "team-link", "team-file", "application/octet-stream"),
            shortcut("team-folder-link", "team-folder-link", "team-folder", FOLDER),
            shortcut("denied-link", "denied-link", "other-only", "application/octet-stream"),
            shortcut("chain-link", "chain-link", "file-link", SHORTCUT),
            shortcut("cycle-a", "cycle-a", "cycle-b", SHORTCUT),
            shortcut("cycle-b", "cycle-b", "cycle-a", SHORTCUT),
            shortcut("native-link", "native-link", "native", "application/vnd.google-apps.document"),
        ];
        let mut items: HashMap<_, _> = entries.into_iter().map(|entry| {
            let bytes = if entry.mime_type == "application/octet-stream" { PAYLOAD.to_vec() } else { vec![] };
            (entry.id.clone(), (RemoteFile { entry, revision: "etag-1".into(), can_edit: true, can_add_children: true }, bytes))
        }).collect();
        let mut back = shortcut("folder-back", "back-to-parent", "shared-folder", FOLDER);
        back.parents = vec!["shared-folder".into()];
        items.insert(back.id.clone(), (RemoteFile { entry: back, revision: "etag-1".into(), can_edit: true, can_add_children: true }, vec![]));
        Self { items: Mutex::new(items), authorizations: AtomicUsize::new(0), offline: AtomicBool::new(false), deny_mutation: AtomicBool::new(false), uploads: AtomicUsize::new(0), resolutions: Mutex::new(vec![]), downloads: Mutex::new(vec![]), mutations: Mutex::new(vec![]), changes: Mutex::new(vec![]), download_gate: Mutex::new(None) }
    }
    fn online(&self) -> Result<(), ProviderError> { if self.offline.load(Ordering::SeqCst) { Err(ProviderError::Unavailable) } else { Ok(()) } }
    fn accessible(credentials: &Credentials, id: &str) -> bool { if credentials.access_token == "account-a" { id != "other-only" && id != "root-b" && id != "inaccessible-ancestor" } else { id == "other-only" || id == "root-b" } }
}
#[async_trait]
impl Drive for Cloud {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let suffix = if self.authorizations.fetch_add(1, Ordering::SeqCst) == 0 { "a" } else { "b" };
        let id = format!("account-{suffix}");
        Ok((Identity { id: id.clone(), email: format!("{suffix}@example.test"), name: format!("Account {suffix}"), root_id: format!("root-{suffix}") }, Credentials { access_token: id, refresh_token: "refresh".into() }))
    }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { self.online()?; Ok(c.clone()) }
    async fn verify_scope(&self, c: &Credentials, id: &str) -> Result<(), ProviderError> { if self.inspect(c, id).await?.entry.is_folder() { Ok(()) } else { Err(ProviderError::NotFound) } }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { self.online()?; Ok("cursor".into()) }
    async fn changes(&self, c: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        self.online()?;
        let items = self.items.lock().unwrap();
        let mut changes: Vec<_> = ["new-team-child", "native-child"].into_iter().filter(|id| Self::accessible(c, id)).filter_map(|id| items.get(id).map(|(remote, _)| MetadataChange { id: id.into(), entry: Some(remote.entry.clone()), removed: false })).collect();
        changes.extend(self.changes.lock().unwrap().iter().cloned());
        Ok(ChangesPage { changes, next_page: None, new_start: Some("cursor".into()) })
    }
    async fn list(&self, c: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        self.online()?;
        let mut entries: Vec<_> = self.items.lock().unwrap().values().filter(|(file, _)| Self::accessible(c, &file.entry.id) && file.entry.parents.iter().any(|id| id == folder)).map(|(file, _)| file.entry.clone()).collect();
        if std::env::var_os("SYNCJETTY_SHORTCUT_CHILD").is_some() && folder == "root-a" { entries.retain(|entry| entry.id == "folder-link" || entry.id == "native-link"); }
        entries.sort_by(|a,b| a.name.cmp(&b.name));
        Ok(Page { entries, next_page: None, incomplete: false })
    }
    
    
    
    
    
    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.online()?;
        if !Self::accessible(c, id) { return Err(ProviderError::PermissionDenied("Target is not shared with this account".into())); }
        self.items.lock().unwrap().get(id).map(|(file, _)| file.clone()).ok_or(ProviderError::NotFound)
    }
    async fn shortcut_target(&self, c: &Credentials, source: &Entry) -> Result<Entry, ProviderError> {
        self.resolutions.lock().unwrap().push((c.access_token.clone(), source.id.clone()));
        let details = source.shortcut.as_ref().ok_or(ProviderError::InvalidResponse)?;
        self.inspect(c, &details.target_id).await.map(|file| file.entry)
    }
    async fn download(&self, c: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.downloads.lock().unwrap().push((c.access_token.clone(), entry.id.clone()));
        self.inspect(c, &entry.id).await?;
        assert_eq!(entry.mime_type, "application/octet-stream", "shortcuts and native documents must never be downloaded as ordinary bytes");
        let bytes = self.items.lock().unwrap()[&entry.id].1.clone();
        let gate = self.download_gate.lock().unwrap().clone();
        if let Some((id, entered, release)) = gate {
            if entry.id == id { entered.notify_one(); release.notified().await; }
        }
        tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable)
    }
    async fn native_document(&self, c: &Credentials, id: &str) -> Result<Entry, ProviderError> { self.inspect(c, id).await.map(|file| file.entry) }
    async fn reserve_id(&self, _: &Credentials) -> Result<String, ProviderError> { self.uploads.fetch_add(1, Ordering::SeqCst); Err(ProviderError::Configuration("Unexpected local symlink upload".into())) }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.uploads.fetch_add(1, Ordering::SeqCst);
        self.online()?;
        if request.entry.id != "target" || request.entry.mime_type != "application/octet-stream" { return Err(ProviderError::Configuration("Unexpected local symlink upload".into())); }
        self.inspect(c, &request.entry.id).await?;
        let bytes = tokio::fs::read(source).await.map_err(|_| ProviderError::Unavailable)?;
        let mut items = self.items.lock().unwrap();
        let (remote, stored) = items.get_mut(&request.entry.id).ok_or(ProviderError::NotFound)?;
        if request.expected_revision.as_deref() != Some(remote.revision.as_str()) { return Err(ProviderError::Conflict); }
        remote.entry = request.entry.clone();
        remote.revision.push('u');
        remote.entry.version = Some(remote.revision.clone());
        remote.entry.content_revision = Some(remote.revision.clone());
        remote.entry.size = Some(bytes.len().to_string());
        *stored = bytes;
        Ok(remote.clone())
    }
    async fn mutate_namespace(&self, c: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        self.online()?;
        self.inspect(c, &expected.entry.id).await?;
        if self.deny_mutation.load(Ordering::SeqCst) { return Err(ProviderError::PermissionDenied("Shortcut mutation denied by owner".into())); }
        let mut items = self.items.lock().unwrap();
        let current = &items.get(&expected.entry.id).ok_or(ProviderError::NotFound)?.0;
        if current.revision != expected.revision { return Err(ProviderError::Conflict); }
        self.mutations.lock().unwrap().push(expected.entry.id.clone());
        if let Some(desired) = desired {
            let current = &mut items.get_mut(&expected.entry.id).unwrap().0;
            current.entry.name = desired.name.clone(); current.entry.parents = desired.parents.clone(); current.revision.push('x');
            Ok(Some(current.clone()))
        } else { items.remove(&expected.entry.id); Ok(None) }
    }
}

fn open(path: &Path, cloud: &Arc<Cloud>, vault: &Arc<Vault>) -> Engine { Engine::open(path, Dependencies { drive: cloud.clone(), credentials: vault.clone() }).unwrap() }
async fn wait(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(8), async { loop { let snapshot = engine.command(Command::Snapshot).await.unwrap(); if ready(&snapshot) { return snapshot; } tokio::time::sleep(Duration::from_millis(20)).await; } }).await.expect("shortcut acceptance state did not settle")
}
fn account(snapshot: &Snapshot) -> &Account { snapshot.accounts.iter().find(|a| a.identity.id == "account-a").unwrap() }
async fn connected(engine: &Engine) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(engine).await;
}
async fn mounted(engine: &Engine, mount: &Path) {
    engine.command(Command::Activate { account_id: "account-a".into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    wait(engine, |s| { if let MountState::Failed(e) = &account(s).mount { panic!("FUSE mount failed: {e}"); } account(s).mount == MountState::Mounted }).await;
    engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "root-a".into(), more: false }).await.unwrap(); support::settled(engine).await;
}
async fn resolve(engine: &Engine, id: &str) -> anyhow::Result<Snapshot> { engine.command(Command::ResolveShortcut { account_id: "account-a".into(), entry_id: id.into() }).await }
async fn pin(engine: &Engine, id: &str) -> anyhow::Result<Snapshot> {
    tokio::time::timeout(Duration::from_secs(2), engine.command(Command::PinShortcut { account_id: "account-a".into(), entry_id: id.into(), pinned: true })).await.expect("shortcut pin controls must return without waiting for target downloads")
}
fn pin_status<'a>(snapshot: &'a Snapshot, id: &str) -> Option<&'a FilePin> { account(snapshot).pins.iter().find(|pin| pin.entry_id == id) }
async fn available(engine: &Engine, id: &str) -> Snapshot {
    wait(engine, |snapshot| pin_status(snapshot, id).is_some_and(|pin| matches!(pin.state, PinState::Available { .. }))).await
}
fn fuse_enabled() -> bool { if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE shortcut acceptance explicitly; not mount evidence"); false } else { true } }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_local_shortcut_resolution_chains_loss_and_cycles() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new()); let vault = Arc::new(Vault::default()); let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault);
    connected(&engine).await;
    mounted(&engine, &temp.path().join("drive-a")).await;
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
    engine.command(Command::Activate { account_id: "account-b".into(), mount_path: temp.path().join("drive-b"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    wait(&engine, |s| {
        let account = s.accounts.iter().find(|a| a.identity.id == "account-b").unwrap();
        if let MountState::Failed(error) = &account.mount { panic!("Second account FUSE mount failed: {error}"); }
        account.mount == MountState::Mounted
    }).await;
    engine.command(Command::Browse { account_id: "account-b".into(), folder_id: "root-b".into(), more: false }).await.unwrap(); support::settled(&engine).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts.iter().find(|a| a.identity.id == "account-b").unwrap().listings.iter().any(|l| l.entries.iter().any(|e| e.id == "other-only")));
    for (source, target) in [("file-link", "target"), ("chain-link", "target"), ("folder-link", "shared-folder"), ("team-link", "team-file"), ("team-folder-link", "team-folder")] {
        let snapshot = resolve(&engine, source).await.unwrap();
        assert!(account(&snapshot).shortcut_targets.iter().any(|entry| entry.id == target), "{source} must resolve to {target}");
        let results = snapshot.search_filenames(&account(&snapshot).shortcut_targets.iter().find(|entry| entry.id == target).unwrap().name);
        let result = results.entries.iter().find(|entry| entry.account_id == "account-a" && entry.entry_id == target).unwrap();
        assert!(result.can_open && result.can_reveal && result.can_pin, "{}: {}", result.name, result.status);
        assert!(result.location.contains("Shortcut target:"));
    }
    assert!(resolve(&engine, "denied-link").await.is_err());
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot).shortcut_errors.contains_key("denied-link"));
    assert!(!account(&snapshot).shortcut_targets.iter().any(|e| e.id == "other-only"));
    assert!(cloud.resolutions.lock().unwrap().iter().all(|(credential, _)| credential == "account-a"));
    assert!(tokio::time::timeout(Duration::from_secs(2), resolve(&engine, "cycle-a")).await.expect("shortcut chain cycle recursed forever").is_err());
    assert!(account(&engine.command(Command::Snapshot).await.unwrap()).shortcut_errors.contains_key("cycle-a"));
    for id in ["denied-link", "cycle-a"] { pin(&engine, id).await.unwrap(); }
    let failed = wait(&engine, |snapshot| ["denied-link", "cycle-a"].iter().all(|id| pin_status(snapshot, id).is_some_and(|pin| matches!(&pin.state, PinState::Error(reason) if !reason.is_empty())))).await;
    for id in ["denied-link", "cycle-a"] {
        assert!(account(&failed).pinned_shortcuts.iter().any(|source| source == id));
        assert!(account(&failed).shortcut_errors.contains_key(id));
        assert!(pin_status(&failed, id).unwrap().progress.as_ref().unwrap().exceptions.iter().any(|exception| !exception.reason.is_empty()));
    }
    assert!(!account(&failed).shortcut_targets.iter().any(|entry| entry.id == "other-only"), "an accessible target in account B must not satisfy account A's pin");
    assert!(failed.accounts.iter().find(|account| account.identity.id == "account-b").unwrap().pins.is_empty());
    assert!(cloud.resolutions.lock().unwrap().iter().all(|(credential, _)| credential == "account-a"));
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert!(cloud.mutations.lock().unwrap().is_empty());
    cloud.items.lock().unwrap().remove("target");
    assert!(resolve(&engine, "file-link").await.is_err());
    assert!(account(&engine.command(Command::Snapshot).await.unwrap()).shortcut_errors.contains_key("file-link"));
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_shortcuts_follow_exact_target_bytes_and_reject_local_symlinks() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new()); let vault = Arc::new(Vault::default()); let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault); let mount = temp.path().join("drive");
    connected(&engine).await; mounted(&engine, &mount).await;
    for source in ["file-link", "chain-link", "folder-link", "team-link", "team-folder-link"] { resolve(&engine, source).await.unwrap(); }
    tokio::task::spawn_blocking({ let mount = mount.clone(); let outside = temp.path().join("outside-link"); move || {
        for (link, child) in [("file-link", ""), ("chain-link", ""), ("folder-link", "child-exact.bin"), ("team-link", ""), ("team-folder-link", "team-child.bin")] {
            let path = mount.join(link);
            assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
            let target = std::fs::read_link(&path).unwrap();
            assert!(target.components().any(|part| part.as_os_str() == ".syncjetty-targets"));
            assert_eq!(std::fs::read(if child.is_empty() { path } else { path.join(child) }).unwrap(), PAYLOAD);
        }
        assert_eq!(std::fs::read(mount.join("denied-link")).unwrap_err().raw_os_error(), Some(libc::EACCES));
        assert_eq!(std::fs::read(mount.join("cycle-a")).unwrap_err().raw_os_error(), Some(libc::ELOOP));
        assert!(std::os::unix::fs::symlink("file-link", mount.join("local-link")).is_err());
        std::os::unix::fs::symlink("file-link", &outside).unwrap();
        let output = std::process::Command::new("cp").arg("-a").arg(&outside).arg(mount.join("copied-link")).output().unwrap();
        assert!(!output.status.success(), "cp -a must not silently convert a local symlink into a cloud file");
        assert!(std::fs::symlink_metadata(mount.join("local-link")).is_err());
        assert!(std::fs::symlink_metadata(mount.join("copied-link")).is_err());
    }}).await.unwrap();
    let searched = engine.command(Command::Snapshot).await.unwrap().search_filenames("child-exact");
    let child = searched.entries.iter().find(|entry| entry.entry_id == "child").unwrap();
    assert!(child.can_open && child.can_reveal && child.can_pin, "{}", child.status);
    assert!(child.location.contains("Shortcut target:") && child.location.contains("folder-link"));
    let failed = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&failed).shortcut_errors.contains_key("denied-link"));
    assert!(account(&failed).shortcut_errors.contains_key("cycle-a"));
    engine.command(Command::SyncNow { account_id: "account-a".into() }).await.unwrap(); support::settled(&engine).await;
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    let snapshot = engine.command(Command::Snapshot).await.unwrap(); assert!(account(&snapshot).uploads.is_empty());
    cloud.items.lock().unwrap().remove("target"); assert!(resolve(&engine, "file-link").await.is_err());
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || { assert!(std::fs::symlink_metadata(mount.join("file-link")).unwrap().file_type().is_symlink()); assert!(std::fs::read(mount.join("file-link")).is_err()); } }).await.unwrap();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shortcut_pin_is_durable_and_folder_cycles_and_native_targets_are_reported() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new()); let vault = Arc::new(Vault::default()); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive"); let engine = open(&database, &cloud, &vault);
    connected(&engine).await; mounted(&engine, &mount).await;
    pin(&engine, "file-link").await.unwrap(); pin(&engine, "team-folder-link").await.unwrap();
    for id in ["folder-link", "native-link", "denied-link", "cycle-a"] { pin(&engine, id).await.unwrap(); }
    available(&engine, "file-link").await;
    available(&engine, "team-folder-link").await;
    wait(&engine, |snapshot| {
        ["folder-link", "native-link", "denied-link", "cycle-a"].iter().all(|id| pin_status(snapshot, id).is_some_and(|pin| matches!(pin.state, PinState::Error(_))))
            && pin_status(snapshot, "folder-link").unwrap().progress.as_ref().unwrap().entries.iter().any(|entry| entry.entry_id == "child" && matches!(entry.state, PinState::Available { .. }))
    }).await;
    let new_child = entry("new-team-child", "new-child.bin", "team-folder", "application/octet-stream");
    cloud.items.lock().unwrap().insert(new_child.id.clone(), (RemoteFile { entry: new_child, revision: "etag-1".into(), can_edit: true, can_add_children: true }, PAYLOAD.to_vec()));
    engine.command(Command::SyncNow { account_id: "account-a".into() }).await.unwrap();
    wait(&engine, |snapshot| pin_status(snapshot, "team-folder-link").is_some_and(|pin| matches!(pin.state, PinState::Available { bytes } if bytes == (PAYLOAD.len() * 2) as u64))).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    for id in ["folder-link", "native-link", "denied-link", "cycle-a"] {
        let progress = pin_status(&snapshot, id).unwrap().progress.as_ref().unwrap();
        assert!(progress.exceptions.iter().any(|exception| !exception.reason.is_empty()), "missing pin exception for {id}");
    }
    for id in ["denied-link", "cycle-a"] { assert!(account(&snapshot).shortcut_errors.contains_key(id), "missing resolution error for {id}"); }
    let progress = pin_status(&snapshot, "folder-link").unwrap().progress.as_ref().unwrap();
    assert!(progress.entries.iter().any(|entry| entry.entry_id == "child" && matches!(entry.state, PinState::Available { .. })), "a folder cycle must not stop supported siblings from becoming available");
    assert!(account(&snapshot).pinned_shortcuts.iter().any(|id| id == "file-link"));
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        assert_eq!(std::fs::read(mount.join("file-link")).unwrap(), PAYLOAD);
        assert_eq!(std::fs::read(mount.join("folder-link/child-exact.bin")).unwrap(), PAYLOAD);
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(mount.join("file-link")).unwrap();
        file.write_all(b"offline target edit\0durable\xff\n").unwrap(); file.sync_all().unwrap();
        assert_eq!(std::fs::read(mount.join("file-link")).unwrap(), b"offline target edit\0durable\xff\n");
    }}).await.unwrap();
    let pending = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&pending).uploads.iter().any(|upload| upload.entry_id == "target" && upload.state != UploadState::Uploaded));
    assert!(!account(&pending).uploads.iter().any(|upload| upload.entry_id == "file-link"));
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud, &vault); let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot).pinned_shortcuts.iter().any(|id| id == "file-link"));
    for id in ["folder-link", "native-link", "denied-link", "cycle-a"] {
        assert!(matches!(&pin_status(&snapshot, id).unwrap().state, PinState::Error(_)));
        assert!(pin_status(&snapshot, id).unwrap().progress.as_ref().unwrap().exceptions.iter().any(|exception| !exception.reason.is_empty()));
    }
    engine.resume_mounts().await.unwrap(); wait(&engine, |s| account(s).mount == MountState::Mounted).await;
    assert!(account(&snapshot).uploads.iter().any(|upload| upload.entry_id == "target" && upload.state != UploadState::Uploaded));
    tokio::task::spawn_blocking(move || {
        assert_eq!(std::fs::read(mount.join("file-link")).unwrap(), b"offline target edit\0durable\xff\n");
        assert_eq!(std::fs::read(mount.join("team-folder-link/team-child.bin")).unwrap(), PAYLOAD);
        assert_eq!(std::fs::read(mount.join("team-folder-link/new-child.bin")).unwrap(), PAYLOAD);
    }).await.unwrap();
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert_eq!(cloud.items.lock().unwrap()["target"].1, PAYLOAD);
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploaded_shortcut_only_target_reopens_latest_bytes_offline() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new()); let vault = Arc::new(Vault::default()); let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault); let mount = temp.path().join("drive");
    connected(&engine).await; mounted(&engine, &mount).await;
    pin(&engine, "file-link").await.unwrap();
    available(&engine, "file-link").await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(mount.join("file-link")).unwrap();
        file.write_all(b"uploaded target edit\0latest\xff\n").unwrap(); file.sync_all().unwrap();
    }}).await.unwrap();
    engine.command(Command::SyncNow { account_id: "account-a".into() }).await.unwrap();
    let uploaded = wait(&engine, |snapshot| account(snapshot).uploads.iter().any(|upload| upload.entry_id == "target" && upload.state == UploadState::Uploaded)).await;
    assert!(account(&uploaded).uploads.iter().all(|upload| upload.entry_id != "file-link" && upload.entry_id != "chain-link"), "saving shortcut contents must upload the target identity, not a shortcut object");
    assert_eq!(cloud.items.lock().unwrap()["target"].0.entry.parents, ["outside"]);
    assert_eq!(cloud.items.lock().unwrap()["file-link"].0.entry.shortcut.as_ref().unwrap().target_id, "target");
    assert_eq!(cloud.items.lock().unwrap()["target"].1, b"uploaded target edit\0latest\xff\n");
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking(move || assert_eq!(std::fs::read(mount.join("file-link")).unwrap(), b"uploaded target edit\0latest\xff\n")).await.unwrap();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shortcut_namespace_identity_pending_restart_permission_and_conflict_holds() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new()); let vault = Arc::new(Vault::default()); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive"); let engine = open(&database, &cloud, &vault);
    connected(&engine).await; mounted(&engine, &mount).await;
    for id in ["file-link", "chain-link", "team-link"] { resolve(&engine, id).await.unwrap(); }
    engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "destination".into(), more: false }).await.unwrap(); support::settled(&engine).await;
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || { std::fs::rename(mount.join("file-link"), mount.join("renamed-link")).unwrap(); std::fs::rename(mount.join("renamed-link"), mount.join("destination/renamed-link")).unwrap(); std::fs::remove_file(mount.join("chain-link")).unwrap(); } }).await.unwrap();
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    for id in ["file-link", "chain-link"] { assert!(account(&snapshot).namespace_changes.iter().any(|change| change.entry_id == id)); }
    assert!(account(&snapshot).namespace_changes.iter().all(|change| change.entry_id != "target"));
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud, &vault); let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot).namespace_changes.iter().any(|change| change.entry_id == "chain-link" && change.desired.is_none()));
    assert!(account(&snapshot).namespace_changes.iter().any(|change| change.entry_id == "file-link" && change.desired.as_ref().is_some_and(|entry| entry.name == "renamed-link" && entry.parents == ["destination"])));
    engine.resume_mounts().await.unwrap(); wait(&engine, |s| account(s).mount == MountState::Mounted).await;
    cloud.offline.store(false, Ordering::SeqCst); engine.command(Command::SetOffline { account_id: "account-a".into(), offline: false }).await.unwrap(); engine.command(Command::SyncNow { account_id: "account-a".into() }).await.unwrap();
    wait(&engine, |s| account(s).namespace_changes.is_empty()).await;
    { let items = cloud.items.lock().unwrap(); assert_eq!(items["file-link"].0.entry.name, "renamed-link"); assert!(!items.contains_key("chain-link")); assert_eq!(items["target"].1, PAYLOAD); assert_eq!(items["target"].0.entry.name, "outside-root.bin"); }
    assert!(cloud.mutations.lock().unwrap().iter().all(|id| id == "file-link" || id == "chain-link"));
    cloud.deny_mutation.store(true, Ordering::SeqCst);
    assert_eq!(cloud.items.lock().unwrap()["file-link"].0.entry.parents, ["destination"]);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || { assert!(std::fs::symlink_metadata(mount.join("destination/renamed-link")).unwrap().file_type().is_symlink()); assert_eq!(std::fs::read(mount.join("destination/renamed-link")).unwrap(), PAYLOAD); } }).await.unwrap();
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::remove_file(mount.join("destination/renamed-link")).unwrap() }).await.unwrap();
    engine.command(Command::SyncNow { account_id: "account-a".into() }).await.unwrap();
    wait(&engine, |s| account(s).namespace_changes.iter().any(|change| change.entry_id == "file-link" && change.error.is_some())).await;
    assert!(cloud.items.lock().unwrap().contains_key("file-link")); assert_eq!(cloud.items.lock().unwrap()["target"].1, PAYLOAD);
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::remove_file(mount.join("team-link")).unwrap() }).await.unwrap();
    {
        let mut items = cloud.items.lock().unwrap();
        let remote = &mut items.get_mut("team-link").unwrap().0;
        remote.revision = "concurrent-shortcut-edit".into();
        remote.entry.shortcut.as_mut().unwrap().target_id = "target".into();
    }
    cloud.deny_mutation.store(false, Ordering::SeqCst); cloud.offline.store(false, Ordering::SeqCst);
    engine.command(Command::SyncNow { account_id: "account-a".into() }).await.unwrap();
    let conflict = wait(&engine, |s| account(s).namespace_changes.iter().any(|change| change.entry_id == "team-link" && change.error.is_some())).await;
    assert!(account(&conflict).conflicts.iter().any(|pending| pending.entry_id == "team-link"));
    assert!(cloud.items.lock().unwrap().contains_key("team-link")); assert_eq!(cloud.items.lock().unwrap()["team-file"].1, PAYLOAD);
    assert_eq!(cloud.items.lock().unwrap()["team-link"].0.entry.shortcut.as_ref().unwrap().target_id, "target");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shortcut_tui_enter_follows_folder_and_p_pins_target() {
    if !fuse_enabled() { return; }
    if std::env::var_os("SYNCJETTY_SHORTCUT_CHILD").is_none() {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new("python3").arg("tests/support/shortcuts.py").arg(std::env::current_exe().unwrap()).arg(root.path()).output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)); return;
    }
    let root = PathBuf::from(std::env::var_os("SYNCJETTY_SHORTCUT_ROOT").unwrap());
    let daemon = ipc::Daemon::acquire().unwrap(); let cloud = Arc::new(Cloud::new());
    // Keep this target acyclic so PTY acceptance isolates successful folder navigation and pinning.
    cloud.items.lock().unwrap().remove("folder-back");
    let engine = open(daemon.state_path(), &cloud, &Arc::new(Vault::default())); connected(&engine).await; mounted(&engine, &root.join("mount")).await;
    resolve(&engine, "native-link").await.unwrap();
    let server = tokio::spawn(daemon.serve(engine.clone()));
    let monitor = tokio::spawn({ let engine = engine.clone(); let root = root.clone(); let cloud = cloud.clone(); async move {
        wait(&engine, |s| account(s).pinned_shortcuts.iter().any(|id| id == "folder-link") && account(s).downloads.iter().any(|download| download.entry_id == "child" && matches!(download.state, ContentState::Cached { .. }))).await;
        tokio::fs::write(root.join("pinned"), b"ready").await.unwrap();
        tokio::time::timeout(Duration::from_secs(8), async { while !root.join("open-native").exists() { tokio::time::sleep(Duration::from_millis(20)).await; } }).await.unwrap();
        let native_child = entry("native-child", "native-child", "shared-folder", "application/vnd.google-apps.document");
        cloud.items.lock().unwrap().insert(native_child.id.clone(), (RemoteFile { entry: native_child, revision: "etag-1".into(), can_edit: true, can_add_children: true }, vec![]));
        engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "shared-folder".into(), more: false }).await.unwrap();
        wait(&engine, |snapshot| account(snapshot).listings.iter().any(|listing| listing.folder_id == "shared-folder" && listing.entries.iter().any(|entry| entry.id == "native-child"))).await;
        for path in [root.join("mount/native-link"), root.join("mount/.syncjetty-targets/native-link")] {
            engine.command(Command::OpenNativePath { path }).await.unwrap();
        }
        for path in [root.join("mount/folder-link/native-child.gdoc"), root.join("mount/.syncjetty-targets/folder-link/native-child.gdoc")] {
            engine.command(Command::OpenNativePath { path }).await.unwrap();
        }
        let external = root.join("external-native");
        std::os::unix::fs::symlink(root.join("mount/native-link"), &external).unwrap();
        assert!(engine.command(Command::OpenNativePath { path: external }).await.is_err());
        tokio::fs::write(root.join("native-opened"), b"ready").await.unwrap();
    }});
    tui::run(ipc::Client::new().unwrap()).await.unwrap(); monitor.await.unwrap();
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot).shortcut_targets.iter().any(|entry| entry.id == "shared-folder"));
    assert!(account(&snapshot).listings.iter().any(|listing| listing.folder_id == "shared-folder" && listing.entries.iter().any(|entry| entry.id == "child")));
    assert!(engine.shutdown().await); server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shortcut_pin_returns_while_target_transfer_is_blocked_then_reopens_exact_offline_bytes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::new());
    let vault = Arc::new(Vault::default());
    let engine = open(&database, &cloud, &vault);
    connected(&engine).await;
    mounted(&engine, &mount).await;
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    let snapshot = pin(&engine, "file-link").await.unwrap();
    assert!(matches!(&pin_status(&snapshot, "file-link").unwrap().state, PinState::Queued));
    assert!(account(&snapshot).pinned_shortcuts.iter().any(|id| id == "file-link"));
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot).work_offline);
    assert!(matches!(&pin_status(&snapshot, "file-link").unwrap().state, PinState::Queued));
    engine.resume_mounts().await.unwrap();
    wait(&engine, |snapshot| account(snapshot).mount == MountState::Mounted).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *cloud.download_gate.lock().unwrap() = Some(("target".into(), entered.clone(), release.clone()));
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: false }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    let snapshot = pin(&engine, "file-link").await.unwrap();
    assert!(!matches!(&pin_status(&snapshot, "file-link").unwrap().state, PinState::Available { .. }), "an unfinished target transfer is not available offline");
    release.notify_one();
    available(&engine, "file-link").await;
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert_eq!(std::fs::read(mount.join("file-link")).unwrap(), PAYLOAD) }).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(matches!(&pin_status(&snapshot, "file-link").unwrap().state, PinState::Available { bytes } if *bytes == PAYLOAD.len() as u64));
    engine.resume_mounts().await.unwrap();
    wait(&engine, |snapshot| account(snapshot).mount == MountState::Mounted).await;
    tokio::task::spawn_blocking(move || assert_eq!(std::fs::read(mount.join("file-link")).unwrap(), PAYLOAD)).await.unwrap();
    assert_eq!(cloud.items.lock().unwrap()["target"].1, PAYLOAD);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recursive_read_only_my_drive_folder_pins_preserve_permissions_and_remote_bytes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::new());
    {
        let mut items = cloud.items.lock().unwrap();
        items.remove("folder-back");
        for id in ["shared-folder", "child", "team-root", "team-ancestor", "team-folder", "team-child"] {
            let file = &mut items.get_mut(id).unwrap().0;
            file.can_edit = false;
            file.can_add_children = false;
            file.entry.access = Some(EntryAccess { shared_with_me: id == "shared-folder", owners: vec!["owner@example.test".into()], can_edit: false, can_add_children: false });
        }
    }
    let vault = Arc::new(Vault::default());
    let engine = open(&database, &cloud, &vault);
    connected(&engine).await;
    mounted(&engine, &mount).await;
    resolve(&engine, "folder-link").await.unwrap();
    resolve(&engine, "team-folder-link").await.unwrap();
    for id in ["shared-folder", "team-folder"] {
        tokio::time::timeout(Duration::from_secs(2), engine.command(Command::PinFile { account_id: "account-a".into(), entry_id: id.into(), pinned: true })).await.unwrap().unwrap();
        let snapshot = available(&engine, id).await;
        let progress = pin_status(&snapshot, id).unwrap().progress.as_ref().unwrap();
        assert!(progress.discovery_complete && progress.exceptions.is_empty());
    }
    pin(&engine, "folder-link").await.unwrap();
    pin(&engine, "team-folder-link").await.unwrap();
    available(&engine, "folder-link").await;
    available(&engine, "team-folder-link").await;
    // Discover the ordinary ancestors before checking the last-known paths offline.
    for folder in ["root-a", "outside", "team-root", "team-ancestor"] {
        engine.command(Command::Browse { account_id: "account-a".into(), folder_id: folder.into(), more: false }).await.unwrap();
        wait(&engine, |snapshot| {
            let listing = account(snapshot).listings.iter().find(|listing| listing.folder_id == folder);
            if let Some(Listing { state: Discovery::Failed(reason), .. }) = listing { panic!("shared ancestor discovery failed for {folder}: {reason}"); }
            listing.is_some_and(|listing| listing.state == Discovery::Complete)
        }).await;
    }
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    engine.command(Command::SetCacheBudget { account_id: "account-a".into(), cache_bytes: 1 }).await.unwrap();
    engine.command(Command::CleanCache { account_id: "account-a".into() }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    let paths = [
        "Targets/Shared target/child-exact.bin",
        "Team/Team ancestor/Team folder/team-child.bin",
        "folder-link/child-exact.bin",
        "team-folder-link/team-child.bin",
    ];
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        for path in paths {
            assert_eq!(std::fs::read(mount.join(path)).unwrap_or_else(|error| panic!("offline pinned path {path}: {error}")), PAYLOAD);
            let error = std::fs::OpenOptions::new().write(true).open(mount.join(path)).unwrap_err();
            assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "pinning must not grant write access to {path}: {error}");
        }
        for path in ["folder-link/new.bin", "team-folder-link/new.bin"] {
            let error = std::fs::write(mount.join(path), b"not authorized").unwrap_err();
            assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)));
        }
    }}).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    for id in ["shared-folder", "team-folder", "folder-link", "team-folder-link"] { assert!(matches!(&pin_status(&snapshot, id).unwrap().state, PinState::Available { .. })); }
    engine.resume_mounts().await.unwrap();
    wait(&engine, |snapshot| account(snapshot).mount == MountState::Mounted).await;
    tokio::task::spawn_blocking(move || { for path in paths { assert_eq!(std::fs::read(mount.join(path)).unwrap(), PAYLOAD); } }).await.unwrap();
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot).uploads.is_empty());
    assert!(account(&snapshot).namespace_changes.is_empty());
    assert_eq!(cloud.items.lock().unwrap()["child"].1, PAYLOAD);
    assert_eq!(cloud.items.lock().unwrap()["team-child"].1, PAYLOAD);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert!(engine.shutdown().await);
}

fn scope_fixture() -> Arc<Cloud> {
    let cloud = Arc::new(Cloud::new());
    let mut items = cloud.items.lock().unwrap();
    items.remove("folder-back");
    let mut external = entry("external-root", "External shared folder", "", FOLDER);
    external.access = Some(EntryAccess { shared_with_me: true, owners: vec!["Other owner".into()], can_edit: true, can_add_children: true });
    let mut hop = shortcut("external-hop", "external-hop", "file-link", SHORTCUT);
    hop.parents = vec!["external-root".into()];
    let mut nested = shortcut("nested-external", "nested-external", "external-file", "application/octet-stream");
    nested.parents = vec!["shared-folder".into()];
    for entry in [
        external,
        entry("external-file", "external-secret.bin", "external-root", "application/octet-stream"),
        entry("external-child", "external-child.bin", "external-root", "application/octet-stream"),
        entry("workspace-root", "Workspace root", "", FOLDER),
        entry("workspace-file", "workspace-secret.bin", "workspace-root", "application/octet-stream"),
        entry("unknown-target", "unknown-secret.bin", "missing-ancestor", "application/octet-stream"),
        entry("inaccessible-ancestor", "Inaccessible ancestor", "root-a", FOLDER),
        entry("inaccessible-target", "inaccessible-secret.bin", "inaccessible-ancestor", "application/octet-stream"),
        shortcut("external-file-link", "external-file-link", "external-file", "application/octet-stream"),
        shortcut("external-folder-link", "external-folder-link", "external-root", FOLDER),
        shortcut("workspace-file-link", "workspace-file-link", "workspace-file", "application/octet-stream"),
        shortcut("exit-reenter-link", "exit-reenter-link", "external-hop", SHORTCUT),
        shortcut("unknown-link", "unknown-link", "unknown-target", "application/octet-stream"),
        shortcut("inaccessible-link", "inaccessible-link", "inaccessible-target", "application/octet-stream"),
        hop, nested,
    ] {
        let bytes = if entry.mime_type == "application/octet-stream" { PAYLOAD.to_vec() } else { vec![] };
        items.insert(entry.id.clone(), (RemoteFile { entry, revision: "etag-1".into(), can_edit: true, can_add_children: true }, bytes));
    }
    drop(items);
    cloud
}

async fn metadata_inventory(engine: &Engine, mount: &Path) -> Snapshot {
    connected(engine).await;
    engine.command(Command::Activate { account_id: "account-a".into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "root-a".into(), more: false }).await.unwrap();
    support::settled(engine).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_shortcuts_and_exit_reenter_chains_are_omitted_from_inventory_and_actions() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = scope_fixture();
    let before = cloud.items.lock().unwrap().clone();
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &Arc::new(Vault::default()));
    let snapshot = metadata_inventory(&engine, &temp.path().join("drive")).await;
    for id in ["external-file-link", "external-folder-link", "workspace-file-link", "exit-reenter-link"] {
        assert!(!account(&snapshot).listings.iter().flat_map(|listing| &listing.entries).any(|entry| entry.id == id), "{id} must be omitted, not displayed as an unsupported shortcut");
        assert!(snapshot.search_filenames(id).entries.is_empty());
        assert!(resolve(&engine, id).await.is_err());
        assert!(pin(&engine, id).await.is_err());
    }
    for id in ["external-file-link", "external-folder-link", "workspace-file-link", "exit-reenter-link", "external-root", "external-file", "external-child", "workspace-root", "workspace-file", "external-hop"] {
        for command in [Command::Open { account_id: "account-a".into(), entry_id: id.into() }, Command::Reveal { account_id: "account-a".into(), entry_id: id.into() }, Command::PinFile { account_id: "account-a".into(), entry_id: id.into(), pinned: true }] {
            if engine.command(command).await.is_ok() {
                wait(&engine, |snapshot| snapshot.notice.as_ref().is_some_and(|notice| notice.contains("failed") && notice.contains(id))).await;
            }
        }
    }
    assert!(snapshot.search_filenames("secret").entries.is_empty());
    pin(&engine, "folder-link").await.unwrap();
    let pinned = available(&engine, "folder-link").await;
    assert!(pin_status(&pinned, "folder-link").unwrap().progress.as_ref().unwrap().entries.iter().any(|entry| entry.entry_id == "child" && matches!(entry.state, PinState::Available { .. })));
    assert!(pinned.search_filenames("nested-external").entries.is_empty());
    assert!(pinned.search_filenames("external-child").entries.is_empty());
    assert!(!account(&pinned).listings.iter().any(|listing| ["external-root", "workspace-root"].contains(&listing.folder_id.as_str())));
    assert!(cloud.downloads.lock().unwrap().iter().all(|(credential, id)| credential == "account-a" && id == "child"));
    assert_eq!(*cloud.items.lock().unwrap(), before, "scope enforcement must not alter remote objects, targets, or permissions");
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unresolved_shortcut_ancestry_reports_incomplete_without_access_or_remote_deletion() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let cloud = scope_fixture();
    let before = cloud.items.lock().unwrap().clone();
    let vault = Arc::new(Vault::default());
    let engine = open(&database, &cloud, &vault);
    metadata_inventory(&engine, &temp.path().join("drive")).await;
    for id in ["unknown-link", "inaccessible-link"] {
        assert!(resolve(&engine, id).await.is_err());
        pin(&engine, id).await.unwrap();
    }
    let snapshot = wait(&engine, |snapshot| ["unknown-link", "inaccessible-link"].iter().all(|id| pin_status(snapshot, id).is_some_and(|pin| matches!(&pin.state, PinState::Error(_))))).await;
    for id in ["unknown-link", "inaccessible-link"] {
        let reason = &account(&snapshot).shortcut_errors[id];
        assert!(reason.to_lowercase().contains("incomplete"), "unknown ancestry is not confirmed external placement or deletion: {reason}");
        let found = snapshot.search_filenames(id);
        let result = found.entries.iter().find(|entry| entry.entry_id == id).unwrap();
        assert!(!result.can_open && !result.can_reveal && !result.can_pin, "unverified shortcut actions must be withheld: {}", result.status);
        for command in [Command::Open { account_id: "account-a".into(), entry_id: id.into() }, Command::Reveal { account_id: "account-a".into(), entry_id: id.into() }] {
            if engine.command(command).await.is_ok() {
                wait(&engine, |snapshot| snapshot.notice.as_ref().is_some_and(|notice| notice.contains("failed") && notice.contains(id))).await;
            }
        }
    }
    for id in ["unknown-target", "inaccessible-target"] {
        assert!(!account(&snapshot).shortcut_targets.iter().any(|entry| entry.id == id));
        assert!(snapshot.search_filenames(id.split('-').next().unwrap()).entries.iter().all(|entry| entry.entry_id != id));
    }
    assert!(cloud.downloads.lock().unwrap().is_empty());
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert_eq!(*cloud.items.lock().unwrap(), before);
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud, &vault);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    for id in ["unknown-link", "inaccessible-link"] {
        assert!(matches!(&pin_status(&snapshot, id).unwrap().state, PinState::Error(_)));
        assert!(account(&snapshot).shortcut_errors[id].to_lowercase().contains("incomplete"));
    }
    assert_eq!(*cloud.items.lock().unwrap(), before);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shortcut_cycles_and_second_account_targets_do_not_borrow_connected_credentials() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = scope_fixture();
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &Arc::new(Vault::default()));
    metadata_inventory(&engine, &temp.path().join("drive-a")).await;
    connected(&engine).await;
    engine.command(Command::Activate { account_id: "account-b".into(), mount_path: temp.path().join("drive-b"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    engine.command(Command::Browse { account_id: "account-b".into(), folder_id: "root-b".into(), more: false }).await.unwrap();
    let snapshot = support::settled(&engine).await;
    let other = snapshot.search_filenames("private.bin");
    assert!(other.entries.iter().any(|entry| entry.account_id == "account-b" && entry.entry_id == "other-only" && entry.location == "My Drive"));
    for id in ["cycle-a", "denied-link"] {
        assert!(tokio::time::timeout(Duration::from_secs(2), resolve(&engine, id)).await.expect("shortcut resolution must terminate").is_err());
        pin(&engine, id).await.unwrap();
    }
    let snapshot = wait(&engine, |snapshot| ["cycle-a", "denied-link"].iter().all(|id| pin_status(snapshot, id).is_some_and(|pin| matches!(&pin.state, PinState::Error(_))))).await;
    assert!(account(&snapshot).shortcut_errors["cycle-a"].to_lowercase().contains("cycle"));
    assert!(!account(&snapshot).shortcut_targets.iter().any(|entry| entry.id == "other-only"));
    assert!(snapshot.accounts.iter().find(|account| account.identity.id == "account-b").unwrap().pins.is_empty());
    assert!(cloud.resolutions.lock().unwrap().iter().all(|(credential, _)| credential == "account-a"));
    assert!(cloud.downloads.lock().unwrap().is_empty());
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_external_shortcuts_cannot_expose_files_or_recursive_descendants() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = scope_fixture();
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &Arc::new(Vault::default()));
    let mount = temp.path().join("drive");
    connected(&engine).await;
    mounted(&engine, &mount).await;
    resolve(&engine, "chain-link").await.unwrap();
    resolve(&engine, "folder-link").await.unwrap();
    tokio::task::spawn_blocking(move || {
        let names = std::fs::read_dir(&mount).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
        for name in ["external-file-link", "external-folder-link", "workspace-file-link", "exit-reenter-link"] {
            assert!(!names.iter().any(|entry| entry == name), "excluded shortcut {name} appeared in mounted root");
            assert_eq!(std::fs::symlink_metadata(mount.join(name)).unwrap_err().raw_os_error(), Some(libc::ENOENT));
            assert!(std::fs::read(mount.join(name)).is_err());
            assert!(std::fs::read(mount.join(".syncjetty-targets").join(name)).is_err());
        }
        assert!(std::fs::read(mount.join("external-folder-link/external-child.bin")).is_err());
        assert!(std::fs::read(mount.join("folder-link/nested-external")).is_err());
        assert_eq!(std::fs::read(mount.join("chain-link")).unwrap(), PAYLOAD);
        assert_eq!(std::fs::read(mount.join("folder-link/child-exact.bin")).unwrap(), PAYLOAD);
    }).await.unwrap();
    assert!(cloud.downloads.lock().unwrap().iter().all(|(_, id)| id == "target" || id == "child"));
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn target_only_move_revokes_shortcut_descendants_but_preserves_accepted_save() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = scope_fixture();
    let vault = Arc::new(Vault::default());
    let engine = open(&database, &cloud, &vault);
    let clean = entry("clean-child", "clean-external-descendant.bin", "shared-folder", "application/octet-stream");
    cloud.items.lock().unwrap().insert(clean.id.clone(), (RemoteFile { entry: clean, revision: "etag-1".into(), can_edit: true, can_add_children: true }, PAYLOAD.to_vec()));
    connected(&engine).await; mounted(&engine, &mount).await;
    resolve(&engine, "folder-link").await.unwrap();
    resolve(&engine, "chain-link").await.unwrap();
    engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "shared-folder".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    tokio::task::spawn_blocking({ let path = mount.join("folder-link/child-exact.bin"); move || assert_eq!(std::fs::read(path).unwrap(), PAYLOAD) }).await.unwrap();
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    tokio::task::spawn_blocking({ let path = mount.join("folder-link/child-exact.bin"); move || {
        use std::io::Write;
        assert_eq!(std::fs::read(&path).unwrap(), PAYLOAD);
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
        file.write_all(b"accepted child save\0\xff").unwrap(); file.sync_all().unwrap();
    }}).await.unwrap();
    {
        let mut items = cloud.items.lock().unwrap();
        let target = &mut items.get_mut("shared-folder").unwrap().0.entry;
        target.parents = vec!["external-root".into()];
        cloud.changes.lock().unwrap().push(MetadataChange { id: target.id.clone(), entry: Some(target.clone()), removed: false });
        let target = &mut items.get_mut("target").unwrap().0.entry;
        target.parents = vec!["external-root".into()];
        cloud.changes.lock().unwrap().push(MetadataChange { id: target.id.clone(), entry: Some(target.clone()), removed: false });
    }
    let remote = cloud.items.lock().unwrap().clone();
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: false }).await.unwrap();
    engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "root-a".into(), more: false }).await.unwrap();
    let snapshot = support::settled(&engine).await;
    assert!(snapshot.search_filenames("child-exact").entries.iter().all(|entry| !entry.can_open && !entry.can_reveal && !entry.can_pin), "target-only changes must revoke descendant search actions");
    assert!(snapshot.search_filenames("clean-external-descendant").entries.is_empty(), "clean external descendants must leave usable inventory");
    assert!(snapshot.search_filenames("folder-link").entries.iter().all(|entry| entry.entry_id != "folder-link"), "inbound shortcut must be omitted");
    for id in ["file-link", "chain-link"] {
        assert!(snapshot.search_filenames(id).entries.iter().all(|entry| entry.entry_id != id), "unlisted target-only change must revoke all inbound chain shortcuts");
    }
    assert!(account(&snapshot).uploads.iter().any(|upload| upload.entry_id == "child" && upload.state != UploadState::Uploaded));
    assert!(account(&snapshot).conflicts.iter().any(|conflict| conflict.entry_id == "child"));
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        assert!(std::fs::read(mount.join("folder-link/child-exact.bin")).is_err());
        assert!(std::fs::read(mount.join("chain-link")).is_err());
        assert!(std::fs::read(mount.join(".syncjetty-targets/folder-link/child-exact.bin")).is_err());
    }}).await.unwrap();
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud, &vault);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot).uploads.iter().any(|upload| upload.entry_id == "child" && upload.state != UploadState::Uploaded));
    assert!(account(&snapshot).conflicts.iter().any(|conflict| conflict.entry_id == "child"));
    let review = engine.command(Command::ReviewDisconnect { account_id: "account-a".into() }).await.unwrap();
    let token = review.disconnect_reviews.iter().find(|review| review.identity.id == "account-a").unwrap().revision.clone();
    engine.command(Command::ExportDisconnect { account_id: "account-a".into(), review: token, destination: temp.path().join("export") }).await.unwrap();
    let manifest: DisconnectManifest = serde_json::from_slice(&std::fs::read(temp.path().join("export/manifest.json")).unwrap()).unwrap();
    let local = manifest.contents.iter().find(|copy| copy.entry.id == "child" && copy.role == "local pending contents").unwrap();
    assert_eq!(std::fs::read(temp.path().join("export").join(&local.file)).unwrap(), b"accepted child save\0\xff");
    assert_eq!(*cloud.items.lock().unwrap(), remote);
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn excluded_shortcut_change_preserves_unrelated_pinned_target_offline_after_restart() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive");
    let cloud = scope_fixture(); let vault = Arc::new(Vault::default());
    let engine = open(&database, &cloud, &vault);
    connected(&engine).await; mounted(&engine, &mount).await;
    pin(&engine, "file-link").await.unwrap(); available(&engine, "file-link").await;
    {
        let mut items = cloud.items.lock().unwrap();
        let source = &mut items.get_mut("team-link").unwrap().0.entry;
        source.shortcut.as_mut().unwrap().target_id = "external-file".into();
        cloud.changes.lock().unwrap().push(MetadataChange { id: source.id.clone(), entry: Some(source.clone()), removed: false });
    }
    engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "root-a".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let path = mount.join("file-link"); move || assert_eq!(std::fs::read(path).unwrap(), PAYLOAD) }).await.unwrap();
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud, &vault);
    engine.resume_mounts().await.unwrap(); wait(&engine, |snapshot| account(snapshot).mount == MountState::Mounted).await;
    tokio::task::spawn_blocking(move || assert_eq!(std::fs::read(mount.join("file-link")).unwrap(), PAYLOAD)).await.unwrap();
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(matches!(pin_status(&snapshot, "file-link").unwrap().state, PinState::Available { .. }));
    assert!(snapshot.search_filenames("team-link").entries.iter().all(|entry| entry.entry_id != "team-link"));
    assert!(cloud.mutations.lock().unwrap().is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discovery_refresh_restores_shortcut_actions_after_ancestry_recovers() {
    if std::env::var_os("SYNCJETTY_RECOVERY_CHILD").is_none() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap(); let opener = root.path().join("xdg-open");
        std::fs::write(&opener, "#!/bin/sh\ncat \"$1\" > \"$SYNCJETTY_RECOVERY_ROOT/opened\"\n").unwrap();
        std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "discovery_refresh_restores_shortcut_actions_after_ancestry_recovers", "--nocapture"])
            .env("SYNCJETTY_RECOVERY_CHILD", "1").env("SYNCJETTY_RECOVERY_ROOT", root.path())
            .env("PATH", format!("{}:{}", root.path().display(), std::env::var("PATH").unwrap())).output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert_eq!(std::fs::read(root.path().join("opened")).unwrap(), PAYLOAD);
        return;
    }
    let temp = tempfile::tempdir().unwrap(); let cloud = scope_fixture();
    let vault = Arc::new(Vault::default()); let database = temp.path().join("state.sqlite");
    let engine = open(&database, &cloud, &vault);
    let snapshot = metadata_inventory(&engine, &temp.path().join("drive")).await;
    wait(&engine, |snapshot| account(snapshot).mount == MountState::Mounted).await;
    let found = snapshot.search_filenames("unknown-link");
    assert!(!found.entries.iter().find(|entry| entry.entry_id == "unknown-link").unwrap().can_open);
    let parent = entry("missing-ancestor", "Recovered parent", "root-a", FOLDER);
    cloud.items.lock().unwrap().insert(parent.id.clone(), (RemoteFile { entry: parent, revision: "etag-1".into(), can_edit: true, can_add_children: true }, vec![]));
    engine.command(Command::Browse { account_id: "account-a".into(), folder_id: "root-a".into(), more: false }).await.unwrap();
    let snapshot = support::settled(&engine).await;
    let found = snapshot.search_filenames("unknown-link");
    let result = found.entries.iter().find(|entry| entry.entry_id == "unknown-link").unwrap();
    assert!(result.can_open && result.can_reveal && result.can_pin, "successful automatic discovery verification must restore actions: {}", result.status);
    assert!(!account(&snapshot).shortcut_errors.contains_key("unknown-link"));
    engine.command(Command::Open { account_id: "account-a".into(), entry_id: "unknown-link".into() }).await.unwrap();
    wait(&engine, |snapshot| snapshot.notice.as_ref().is_some_and(|notice| notice.starts_with("Open requested") && notice.contains("unknown-link"))).await;
    pin(&engine, "unknown-link").await.unwrap(); available(&engine, "unknown-link").await;
    engine.command(Command::SetOffline { account_id: "account-a".into(), offline: true }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let path = temp.path().join("drive/unknown-link"); move || assert_eq!(std::fs::read(path).unwrap(), PAYLOAD) }).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud, &vault);
    engine.resume_mounts().await.unwrap(); wait(&engine, |snapshot| account(snapshot).mount == MountState::Mounted).await;
    tokio::task::spawn_blocking({ let path = temp.path().join("drive/unknown-link"); move || assert_eq!(std::fs::read(path).unwrap(), PAYLOAD) }).await.unwrap();
    assert!(engine.shutdown().await);
}
