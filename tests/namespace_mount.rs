mod support;
use async_trait::async_trait;
use std::{collections::HashMap, path::Path, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

struct Vault;
impl CredentialStore for Vault {
    fn remove(&self, _: &str) -> anyhow::Result<()> { anyhow::bail!("Stateless namespace fixture does not support account removal") }
    fn load(&self, _: &str) -> anyhow::Result<Credentials> { Ok(Credentials { access_token: "test".into(), refresh_token: "test".into() }) }
    fn save(&self, _: &str, _: &Credentials) -> anyhow::Result<()> { Ok(()) }
}
struct Cloud { items: Mutex<HashMap<String, (RemoteFile, Vec<u8>)>>, offline: AtomicBool, deny: AtomicBool, changed: AtomicBool, fail_download: AtomicBool }
impl Cloud {
    fn new() -> Self {
        let items = [("root", "Root", "", true), ("file", "file.bin", "root", false), ("folder", "folder", "root", true), ("destination", "destination", "root", true)].into_iter().map(|(id, name, parent, folder)| {
            let entry = Entry { shortcut: None, id: id.into(), name: name.into(), mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(), parents: if parent.is_empty() { vec![] } else { vec![parent.into()] }, modified_time: None, size: (!folder).then(|| "7".into()), version: Some("1".into()), content_revision: (!folder).then(|| "original-content".into()), access: None };
            (id.into(), (RemoteFile { entry, revision: "\"etag-1\"".into(), can_edit: true, can_add_children: true }, if folder { vec![] } else { b"payload".to_vec() }))
        }).collect();
        Self { items: Mutex::new(items), offline: AtomicBool::new(false), deny: AtomicBool::new(false), changed: AtomicBool::new(false), fail_download: AtomicBool::new(false) }
    }
    fn online(&self) -> Result<(), ProviderError> { if self.offline.load(Ordering::SeqCst) { Err(ProviderError::Unavailable) } else { Ok(()) } }
}
#[async_trait]
impl Drive for Cloud {
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if self.inspect(credentials, folder).await?.entry.is_folder() { Ok(()) } else { Err(ProviderError::InvalidResponse) }
    }
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { Ok((Identity { id: "test".into(), email: "test@example.test".into(), name: "Test".into(), root_id: "root".into() }, Vault.load("test").unwrap())) }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { self.online()?; Ok(credentials.clone()) }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { self.online()?; Ok("cursor".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        self.online()?;
        let changes = if self.changed.swap(false, Ordering::SeqCst) { vec![MetadataChange { id: "file".into(), removed: false, entry: Some(self.items.lock().unwrap()["file"].0.entry.clone()) }] } else { vec![] };
        Ok(ChangesPage { changes, next_page: None, new_start: Some("cursor".into()) })
    }
    async fn list(&self, _: &Credentials, parent: &str, _: Option<&str>) -> Result<Page, ProviderError> { self.online()?; Ok(Page { entries: self.items.lock().unwrap().values().filter(|(file, _)| file.entry.parents.iter().any(|id| id == parent)).map(|(file, _)| file.entry.clone()).collect(), next_page: None, incomplete: false }) }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> { self.online()?; self.items.lock().unwrap().get(id).map(|(file, _)| file.clone()).ok_or(ProviderError::NotFound) }
    async fn download(&self, _: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> { self.online()?; if self.fail_download.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); } let bytes = self.items.lock().unwrap().get(&entry.id).ok_or(ProviderError::NotFound)?.1.clone(); tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable) }
    async fn mutate_namespace(&self, _: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        self.online()?;
        if self.deny.load(Ordering::SeqCst) { return Err(ProviderError::PermissionDenied("Permanent deletion forbidden by owner".into())); }
        let mut items = self.items.lock().unwrap();
        let (current, _) = items.get_mut(&expected.entry.id).ok_or(ProviderError::NotFound)?;
        if current.revision != expected.revision { return Err(ProviderError::Conflict); }
        if let Some(desired) = desired {
            current.entry.name = desired.name.clone(); current.entry.parents = desired.parents.clone(); current.revision.push('x');
            Ok(Some(current.clone()))
        } else { items.remove(&expected.entry.id); Ok(None) }
    }
}
fn open(path: &Path, cloud: &Arc<Cloud>) -> Engine { Engine::open(path, Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap() }
async fn wait(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(8), async { loop { let snapshot = engine.command(Command::Snapshot).await.unwrap(); if ready(&snapshot) { return snapshot; } tokio::time::sleep(Duration::from_millis(20)).await; } }).await.expect("namespace state did not settle")
}
async fn mounted(engine: &Engine) { wait(engine, |s| { if let MountState::Failed(error) = &s.accounts[0].mount { panic!("FUSE mount failed: {error}"); } s.accounts[0].mount == MountState::Mounted }).await; }
async fn setup(engine: &Engine, mount: &Path) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(engine).await;
    engine.command(Command::Activate { account_id: "test".into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap(); mounted(engine).await;
    engine.command(Command::Browse { account_id: "test".into(), folder_id: "root".into(), more: false }).await.unwrap(); support::settled(engine).await;
}
async fn sync(engine: &Engine) { engine.command(Command::SyncNow { account_id: "test".into() }).await.unwrap(); wait(engine, |s| s.accounts[0].namespace_changes.is_empty()).await; }
fn enabled() -> bool { if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE namespace acceptance explicitly; not mount evidence"); false } else { true } }

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_rename_move_delete_and_external_mv_preserve_identity_and_bytes() {
    if !enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new()); let engine = open(&temp.path().join("state.sqlite"), &cloud); let mount = temp.path().join("drive"); setup(&engine, &mount).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        use std::{io::Read, os::unix::fs::MetadataExt};
        let mut handle = std::fs::File::open(mount.join("file.bin")).unwrap(); let inode = handle.metadata().unwrap().ino();
        std::fs::rename(mount.join("file.bin"), mount.join("renamed.bin")).unwrap();
        std::fs::rename(mount.join("renamed.bin"), mount.join("destination/moved.bin")).unwrap();
        assert_eq!(std::fs::metadata(mount.join("destination/moved.bin")).unwrap().ino(), inode);
        std::fs::rename(mount.join("folder"), mount.join("destination/renamed-folder")).unwrap();
        let mut bytes = vec![]; handle.read_to_end(&mut bytes).unwrap(); assert_eq!(bytes, b"payload");
    }}).await.unwrap(); sync(&engine).await;
    { let items = cloud.items.lock().unwrap(); assert_eq!(items["file"].0.entry.name, "moved.bin"); assert_eq!(items["file"].0.entry.parents, ["destination"]); assert_eq!(items["file"].1, b"payload"); assert_eq!(items["folder"].0.entry.parents, ["destination"]); }
    let external = temp.path().join("external.bin");
    tokio::task::spawn_blocking({ let mount = mount.clone(); let external = external.clone(); move || {
        assert_eq!(std::fs::rename(mount.join("destination/moved.bin"), &external).unwrap_err().raw_os_error(), Some(libc::EXDEV));
        assert!(std::process::Command::new("mv").arg(mount.join("destination/moved.bin")).arg(&external).status().unwrap().success());
        assert_eq!(std::fs::read(&external).unwrap(), b"payload"); assert!(!mount.join("destination/moved.bin").exists());
        std::fs::remove_dir(mount.join("destination/renamed-folder")).unwrap();
    }}).await.unwrap(); engine.command(Command::SyncNow { account_id: "test".into() }).await.unwrap();
    let held = wait(&engine, |s| s.accounts[0].namespace_changes.iter().any(|change| change.entry_id == "folder" && change.error.is_some())).await;
    assert!(held.accounts[0].namespace_changes.iter().all(|change| change.entry_id == "folder"));
    assert!(!cloud.items.lock().unwrap().contains_key("file")); assert!(cloud.items.lock().unwrap().contains_key("folder")); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_namespace_survives_restart_and_changed_or_denied_deletes_remain_visible() {
    if !enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new()); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive"); let engine = open(&database, &cloud); setup(&engine, &mount).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert_eq!(std::fs::read(mount.join("file.bin")).unwrap(), b"payload") }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || { std::fs::rename(mount.join("folder"), mount.join("renamed-folder")).unwrap(); std::fs::remove_file(mount.join("file.bin")).unwrap(); } }).await.unwrap();
    assert_eq!(engine.command(Command::Snapshot).await.unwrap().accounts[0].namespace_changes.len(), 2); assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud); assert_eq!(engine.command(Command::Snapshot).await.unwrap().accounts[0].namespace_changes.len(), 2); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || { assert!(mount.join("renamed-folder").is_dir()); assert!(!mount.join("file.bin").exists()); } }).await.unwrap();
    { let mut items = cloud.items.lock().unwrap(); let (remote, bytes) = items.get_mut("file").unwrap(); remote.revision = "\"external-edit\"".into(); remote.entry.content_revision = Some("edited-content".into()); remote.entry.size = Some("11".into()); *bytes = b"remote edit".to_vec(); }
    cloud.offline.store(false, Ordering::SeqCst); engine.command(Command::SyncNow { account_id: "test".into() }).await.unwrap();
    let held = wait(&engine, |s| s.accounts[0].namespace_changes.iter().any(|c| c.entry_id == "file" && c.error.is_some())).await;
    assert!(held.accounts[0].namespace_changes.iter().any(|c| c.entry_id == "file" && c.desired.is_none())); assert_eq!(cloud.items.lock().unwrap()["file"].1, b"remote edit");
    cloud.deny.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::remove_dir(mount.join("destination")).unwrap() }).await.unwrap();
    engine.command(Command::SyncNow { account_id: "test".into() }).await.unwrap();
    wait(&engine, |s| s.accounts[0].namespace_changes.iter().any(|c| c.entry_id == "destination" && c.error.as_ref().is_some_and(|e| e.contains("Folder deletion held")))) .await;
    assert!(cloud.items.lock().unwrap().contains_key("destination")); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn external_copy_then_discovered_edit_is_not_deleted_by_unlink() {
    if !enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud); let mount = temp.path().join("drive"); setup(&engine, &mount).await;
    let external = temp.path().join("outside.bin");
    tokio::task::spawn_blocking({ let mount = mount.clone(); let external = external.clone(); move || { std::fs::copy(mount.join("file.bin"), external).unwrap(); } }).await.unwrap();
    {
        let mut items = cloud.items.lock().unwrap(); let file = items.get_mut("file").unwrap();
        file.0.entry.version = Some("metadata-only".into());
    }
    cloud.changed.store(true, Ordering::SeqCst);
    engine.command(Command::Browse { account_id: "test".into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(&engine, |s| s.accounts[0].downloads.iter().any(|d| d.entry_id == "file" && d.version.as_deref() == Some("metadata-only"))).await;
    {
        let mut items = cloud.items.lock().unwrap(); let file = items.get_mut("file").unwrap();
        file.0.entry.version = Some("2".into()); file.0.entry.content_revision = Some("new-content".into());
        file.0.revision = "\"new-version\"".into(); file.1 = b"edited!".to_vec();
    }
    cloud.changed.store(true, Ordering::SeqCst);
    engine.command(Command::Browse { account_id: "test".into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(&engine, |s| s.accounts[0].listings.iter().flat_map(|l| &l.entries).any(|e| e.id == "file" && e.version.as_deref() == Some("2"))).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert_eq!(std::fs::read(mount.join("file.bin")).unwrap(), b"edited!") }).await.unwrap();
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || { let _file = std::fs::OpenOptions::new().read(true).write(true).open(mount.join("file.bin")).unwrap(); } }).await.unwrap();
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::remove_file(mount.join("file.bin")).unwrap() }).await.unwrap();
    engine.command(Command::SyncNow { account_id: "test".into() }).await.unwrap();
    wait(&engine, |s| s.accounts[0].conflicts.iter().any(|c| c.entry_id == "file")).await;
    assert_eq!(std::fs::read(external).unwrap(), b"payload");
    assert_eq!(cloud.items.lock().unwrap()["file"].1, b"edited!");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_download_does_not_authorize_a_stale_deletion_baseline() {
    if !enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud); let mount = temp.path().join("drive"); setup(&engine, &mount).await;
    cloud.fail_download.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert!(std::fs::read(mount.join("file.bin")).is_err()) }).await.unwrap();
    {
        let mut items = cloud.items.lock().unwrap(); let file = items.get_mut("file").unwrap();
        file.0.entry.version = Some("2".into()); file.0.entry.content_revision = Some("new-content".into());
        file.0.revision = "\"new-version\"".into(); file.1 = b"edited!".to_vec();
    }
    cloud.changed.store(true, Ordering::SeqCst);
    engine.command(Command::Browse { account_id: "test".into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(&engine, |s| s.accounts[0].listings.iter().flat_map(|l| &l.entries).any(|e| e.id == "file" && e.version.as_deref() == Some("2"))).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::remove_file(mount.join("file.bin")).unwrap() }).await.unwrap();
    sync(&engine).await;
    assert!(!cloud.items.lock().unwrap().contains_key("file")); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn later_completed_download_cannot_authorize_deleting_an_earlier_copy() {
    if !enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud); let mount = temp.path().join("drive"); setup(&engine, &mount).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert_eq!(std::fs::read(mount.join("file.bin")).unwrap(), b"payload") }).await.unwrap();
    {
        let mut items = cloud.items.lock().unwrap(); let file = items.get_mut("file").unwrap();
        file.0.entry.version = Some("2".into()); file.0.entry.content_revision = Some("second-content".into());
        file.0.revision = "\"second-version\"".into(); file.1 = b"second!".to_vec();
    }
    cloud.changed.store(true, Ordering::SeqCst);
    engine.command(Command::Browse { account_id: "test".into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(&engine, |s| s.accounts[0].listings.iter().flat_map(|l| &l.entries).any(|e| e.id == "file" && e.version.as_deref() == Some("2"))).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert_eq!(std::fs::read(mount.join("file.bin")).unwrap(), b"second!") }).await.unwrap();
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::remove_file(mount.join("file.bin")).unwrap() }).await.unwrap();
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(snapshot.accounts[0].namespace_changes[0].original.version.as_deref(), Some("1"));
    cloud.offline.store(false, Ordering::SeqCst);
    engine.command(Command::SyncNow { account_id: "test".into() }).await.unwrap();
    wait(&engine, |s| s.accounts[0].conflicts.iter().any(|c| c.entry_id == "file")).await;
    assert_eq!(cloud.items.lock().unwrap()["file"].1, b"second!"); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_later_download_preserves_external_copy_deletion_baseline() {
    if !enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud); let mount = temp.path().join("drive"); setup(&engine, &mount).await;
    let external = temp.path().join("outside.bin");
    tokio::task::spawn_blocking({ let mount = mount.clone(); let external = external.clone(); move || std::fs::copy(mount.join("file.bin"), external).unwrap() }).await.unwrap();
    {
        let mut items = cloud.items.lock().unwrap(); let file = items.get_mut("file").unwrap();
        file.0.entry.version = Some("2".into()); file.0.entry.content_revision = Some("new-content".into());
        file.0.revision = "\"new-version\"".into(); file.1 = b"edited!".to_vec();
    }
    cloud.changed.store(true, Ordering::SeqCst);
    engine.command(Command::Browse { account_id: "test".into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(&engine, |s| s.accounts[0].listings.iter().flat_map(|l| &l.entries).any(|e| e.id == "file" && e.version.as_deref() == Some("2"))).await;
    cloud.fail_download.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert!(std::fs::read(mount.join("file.bin")).is_err()) }).await.unwrap();
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::remove_file(mount.join("file.bin")).unwrap() }).await.unwrap();
    engine.command(Command::SyncNow { account_id: "test".into() }).await.unwrap();
    wait(&engine, |s| s.accounts[0].conflicts.iter().any(|c| c.entry_id == "file")).await;
    assert_eq!(std::fs::read(external).unwrap(), b"payload");
    assert_eq!(cloud.items.lock().unwrap()["file"].1, b"edited!");
    assert!(engine.shutdown().await);
}
