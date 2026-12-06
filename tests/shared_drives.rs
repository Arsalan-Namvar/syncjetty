mod support;
#[path = "support/discovery.rs"]
mod fixture;

use async_trait::async_trait;
use fixture::*;
use std::{collections::HashMap, path::Path, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

struct Workspace {
    cloud: Arc<Cloud>,
    members: Mutex<Vec<String>>,
    events: Mutex<HashMap<String, Vec<MetadataChange>>>,
    unavailable: AtomicBool,
    incomplete: AtomicBool,
    membership_page_unavailable: AtomicBool,
    serial: AtomicUsize,
}
impl Workspace {
    fn new() -> Arc<Self> {
        let cloud = Cloud::new();
        for (id, name, parent, folder) in [("team", "Engineering", "", true), ("other", "Engineering", "", true), ("team-folder", "Projects", "team", true), ("team-file", "notes.bin", "team-folder", false), ("other-file", "notes.bin", "other", false)] {
            cloud.0.lock().unwrap().items.insert(id.into(), Item { metadata: RemoteFile { entry: entry(id, name, parent, folder), revision: "etag-1".into(), can_edit: true, can_add_children: folder }, bytes: if folder { vec![] } else { ORIGINAL.to_vec() } });
        }
        Arc::new(Self { cloud, members: Mutex::new(vec!["team".into(), "other".into()]), events: Mutex::new(HashMap::new()), unavailable: AtomicBool::new(false), incomplete: AtomicBool::new(false), membership_page_unavailable: AtomicBool::new(false), serial: AtomicUsize::new(0) })
    }
    fn publish(&self, drive: &str, id: &str, removed: bool, entry: Option<Entry>) {
        self.events.lock().unwrap().entry(drive.into()).or_default().push(MetadataChange { id: id.into(), removed, entry });
    }
    fn edit(&self, id: &str, bytes: &[u8]) {
        self.cloud.edit(id, bytes);
        self.publish("team", id, false, Some(self.cloud.item(id).metadata.entry));
    }
    fn open(self: &Arc<Self>, path: &Path) -> Engine { Engine::open(path, Dependencies { drive: self.clone(), credentials: Arc::new(Vault) }).unwrap() }
}
#[async_trait]
impl Drive for Workspace {
    async fn authorize(&self, c: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { self.cloud.authorize(c).await }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { self.cloud.refresh(c).await }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> { self.cloud.verify_scope(c, folder).await }
    async fn list(&self, c: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list(c, folder, page).await }
    async fn list_shared(&self, c: &Credentials, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list_shared(c, page).await }
    // Deliberately no Shared Drive events in the user log.
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("user".into()) }
    async fn changes(&self, _: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        assert_eq!(cursor, "user");
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("user".into()) })
    }
    async fn shared_drives(&self, _: &Credentials, page: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        if self.unavailable.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        if page.is_some() && self.membership_page_unavailable.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        let members = self.members.lock().unwrap();
        let offset = if page.is_some() { 1 } else { 0 };
        let drives = members.iter().skip(offset).take(1).map(|id| SharedDrive { id: id.clone(), name: self.cloud.item(id).metadata.entry.name, available: true, error: None, last_success: None }).collect();
        Ok(SharedDrivesPage { drives, next_page: (offset == 0 && members.len() > 1).then(|| "second".into()) })
    }
    async fn list_in_drive(&self, c: &Credentials, folder: &str, page: Option<&str>, drive: Option<&str>) -> Result<Page, ProviderError> {
        let expected = {
            let state = self.cloud.0.lock().unwrap();
            let mut id = folder;
            loop {
                if id == "team" || id == "other" { break Some(id.to_owned()); }
                let Some(parent) = state.items.get(id).and_then(|item| item.metadata.entry.parents.first()) else { break None; };
                id = parent;
            }
        };
        assert_eq!(drive, expected.as_deref());
        let mut result = self.cloud.list(c, folder, page).await?;
        result.incomplete |= drive.is_some() && self.incomplete.load(Ordering::SeqCst);
        Ok(result)
    }
    async fn start_drive_changes(&self, c: &Credentials, drive: Option<&str>) -> Result<String, ProviderError> {
        match drive { Some(id) => Ok(format!("{id}:{}", self.events.lock().unwrap().get(id).map_or(0, Vec::len))), None => self.start_changes(c).await }
    }
    async fn drive_changes(&self, c: &Credentials, cursor: &str, drive: Option<&str>) -> Result<ChangesPage, ProviderError> {
        let Some(drive) = drive else { return self.changes(c, cursor).await; };
        let offset: usize = cursor.strip_prefix(&format!("{drive}:")).expect("cursor crossed drive scopes").parse().unwrap();
        let events = self.events.lock().unwrap();
        let all = events.get(drive).map(Vec::as_slice).unwrap_or_default();
        let state = self.cloud.0.lock().unwrap();
        let changes = all[offset..].iter().map(|event| MetadataChange {
            id: event.id.clone(),
            removed: event.removed,
            // Like Google's changes feed, live events expose current metadata,
            // including uploads that superseded the original observation.
            entry: if event.removed { event.entry.clone() } else { state.items.get(&event.id).map(|item| item.metadata.entry.clone()) },
        }).collect();
        Ok(ChangesPage { changes, next_page: None, new_start: Some(format!("{drive}:{}", all.len())) })
    }
    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> { self.cloud.inspect(c, id).await }
    async fn download(&self, c: &Credentials, entry: &Entry, path: &Path) -> Result<(), ProviderError> { self.cloud.download(c, entry, path).await }
    async fn reserve_id(&self, _: &Credentials) -> Result<String, ProviderError> { Ok(format!("created-{}", self.serial.fetch_add(1, Ordering::SeqCst))) }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, path: &Path) -> Result<RemoteFile, ProviderError> {
        if self.cloud.0.lock().unwrap().uploads_unavailable { return Err(ProviderError::Unavailable); }
        if request.expected_revision.is_some() {
            if !self.cloud.item(&request.entry.id).metadata.can_edit { return Err(ProviderError::PermissionDenied("Viewer cannot edit".into())); }
            return self.cloud.upload(c, request, path).await;
        }
        let parent = self.cloud.item(&request.entry.parents[0]);
        if !parent.metadata.can_add_children { return Err(ProviderError::PermissionDenied("Viewer cannot create".into())); }
        let bytes = tokio::fs::read(path).await.unwrap();
        let mut entry = request.entry.clone(); entry.version = Some("created".into()); entry.content_revision = Some("created-bytes".into());
        let remote = RemoteFile { entry, revision: "created-etag".into(), can_edit: true, can_add_children: request.entry.is_folder() };
        self.cloud.0.lock().unwrap().items.insert(remote.entry.id.clone(), Item { metadata: remote.clone(), bytes });
        Ok(remote)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_inventories_and_cursors_retain_membership_losses_and_restart() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let database = temp.path().join("state.sqlite");
    let engine = cloud.open(&database);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, "root", false).await;
    let members = browse(&engine, SHARED_DRIVES_ROOT, false).await;
    assert_eq!(ids(&members, SHARED_DRIVES_ROOT), ["other", "team"]);
    assert!(!ids(&members, "root").contains(&"team".into()));
    browse(&engine, "team", false).await;
    let initial = browse(&engine, "team-folder", false).await;
    assert_eq!(ids(&initial, "team-folder"), ["team-file"]);
    assert!(listing(&initial, "team-folder").change_cursor.as_ref().unwrap().starts_with("team:"));
    cloud.edit("team-file", REMOTE);
    let changed = browse(&engine, "team-folder", false).await;
    assert_eq!(listing(&changed, "team-folder").entries[0].size, Some(REMOTE.len().to_string()));
    let cursor = listing(&changed, "team-folder").change_cursor.clone();
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let checked = wait_for(&engine, |snapshot| !snapshot.accounts[0].checking).await;
    let last_success = checked.accounts[0].last_successful_check;
    assert!(last_success.is_some(), "{:?}", checked.accounts[0].check_error);
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    cloud.members.lock().unwrap().retain(|id| id != "team");
    let lost = browse(&engine, SHARED_DRIVES_ROOT, false).await;
    assert!(!lost.accounts[0].shared_drives.iter().find(|drive| drive.id == "team").unwrap().available);
    assert_eq!(ids(&lost, "team-folder"), ["team-file"]);
    assert!(lost.accounts[0].pending_deletions.is_empty());
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let held = wait_for(&engine, |snapshot| !snapshot.accounts[0].checking).await;
    assert_eq!(held.accounts[0].last_successful_check, last_success);
    assert!(held.accounts[0].check_error.as_ref().is_some_and(|error| error.contains("Shared Drive")));
    assert_eq!(ids(&held, "team-folder"), ["team-file"]);
    cloud.unavailable.store(true, Ordering::SeqCst);
    let failed = browse(&engine, SHARED_DRIVES_ROOT, false).await;
    assert!(failed.accounts[0].shared_drive_error.is_some());
    assert_eq!(failed.accounts[0].shared_drive_check, lost.accounts[0].shared_drive_check);
    assert!(engine.shutdown().await); drop(engine);
    let restarted = cloud.open(&database);
    let retained = restarted.command(Command::Snapshot).await.unwrap();
    assert_eq!(listing(&retained, "team-folder").change_cursor, cursor);
    assert_eq!(ids(&retained, "team-folder"), ["team-file"]);
    cloud.unavailable.store(false, Ordering::SeqCst);
    cloud.members.lock().unwrap().push("team".into());
    let membership_restored = browse(&restarted, SHARED_DRIVES_ROOT, false).await;
    assert!(membership_restored.accounts[0].shared_drives.iter().find(|drive| drive.id == "team").unwrap().error.is_none());
    assert!(!membership_restored.accounts[0].discovery_holds.contains_key("team"));
    let restored = browse(&restarted, "team-folder", false).await;
    assert_eq!(listing(&restored, "team-folder").state, Discovery::Complete);
    assert!(restored.accounts[0].shared_drives.iter().find(|drive| drive.id == "team").unwrap().available);
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn membership_refresh_preserves_inventory_failures_and_incomplete_membership() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let engine = cloud.open(&temp.path().join("state.sqlite"));
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    cloud.cloud.0.lock().unwrap().list_error = Some(ProviderError::PermissionDenied("inventory denied".into()));
    let failed = browse(&engine, "team", false).await;
    let error = failed.accounts[0].shared_drives.iter().find(|drive| drive.id == "team").unwrap().error.clone();
    assert!(error.is_some());
    let refreshed = browse(&engine, SHARED_DRIVES_ROOT, false).await;
    assert_eq!(refreshed.accounts[0].shared_drives.iter().find(|drive| drive.id == "team").unwrap().error, error);
    assert_eq!(refreshed.accounts[0].discovery_holds.get("team"), failed.accounts[0].discovery_holds.get("team"));
    cloud.membership_page_unavailable.store(true, Ordering::SeqCst);
    let partial = browse(&engine, SHARED_DRIVES_ROOT, false).await;
    assert!(partial.accounts[0].shared_drive_error.is_some());
    assert_eq!(ids(&partial, SHARED_DRIVES_ROOT), ["other", "team"]);
    assert!(partial.accounts[0].shared_drives.iter().all(|drive| drive.available));
    assert!(partial.accounts[0].pending_deletions.is_empty());
    cloud.membership_page_unavailable.store(false, Ordering::SeqCst);
    cloud.cloud.0.lock().unwrap().list_error = None;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    let recovered = browse(&engine, "team", false).await;
    assert_eq!(listing(&recovered, "team").state, Discovery::Complete);
    assert!(recovered.accounts[0].shared_drives.iter().find(|drive| drive.id == "team").unwrap().error.is_none());
    assert!(!recovered.accounts[0].discovery_holds.contains_key("team"));
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_inventory_retains_entries_until_complete_discovery_confirms_deletion() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let engine = cloud.open(&temp.path().join("state.sqlite"));
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    cloud.incomplete.store(true, Ordering::SeqCst);
    let partial = browse(&engine, "other", false).await;
    assert_eq!(listing(&partial, "other").state, Discovery::Partial);
    let removed = cloud.cloud.item("other-file").metadata.entry;
    cloud.cloud.0.lock().unwrap().items.remove("other-file");
    cloud.publish("other", "other-file", true, Some(removed));
    let held = browse(&engine, "other", false).await;
    assert_eq!(ids(&held, "other"), ["other-file"]);
    assert!(held.accounts[0].pending_deletions.is_empty());
    assert!(held.accounts[0].discovery_holds.contains_key("other"));
    cloud.incomplete.store(false, Ordering::SeqCst);
    let complete = browse(&engine, "other", false).await;
    assert_eq!(listing(&complete, "other").state, Discovery::Complete);
    assert!(ids(&complete, "other").is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn root_membership_event_prevents_deletion_earlier_in_the_same_change_page() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let engine = cloud.open(&temp.path().join("state.sqlite"));
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    cloud.publish("team", "team-file", true, Some(cloud.cloud.item("team-file").metadata.entry));
    cloud.publish("team", "team", true, None);
    let held = browse(&engine, "team-folder", false).await;
    assert_eq!(ids(&held, "team-folder"), ["team-file"]);
    assert!(held.accounts[0].pending_deletions.is_empty());
    assert!(held.accounts[0].discovery_holds.contains_key("team"));
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moved_folder_switches_change_log_without_losing_descendants() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let engine = cloud.open(&temp.path().join("state.sqlite"));
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "other", false).await;
    let initial = browse(&engine, "team-folder", false).await;
    assert!(listing(&initial, "team-folder").change_cursor.as_ref().unwrap().starts_with("team:"));
    cloud.cloud.move_to("team-folder", "Projects", "other");
    cloud.publish("team", "team-folder", false, Some(cloud.cloud.item("team-folder").metadata.entry));
    browse(&engine, "team", false).await;
    let moved = browse(&engine, "team-folder", false).await;
    assert_eq!(listing(&moved, "team-folder").state, Discovery::Complete);
    assert!(listing(&moved, "team-folder").change_cursor.as_ref().unwrap().starts_with("other:"));
    assert_eq!(ids(&moved, "team-folder"), ["team-file"]);
    cloud.cloud.edit("team-file", REMOTE);
    cloud.publish("other", "team-file", false, Some(cloud.cloud.item("team-file").metadata.entry));
    let changed = browse(&engine, "team-folder", false).await;
    assert_eq!(listing(&changed, "team-folder").entries[0].size, Some(REMOTE.len().to_string()));
    assert!(changed.accounts[0].pending_deletions.is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn synthetic_namespace_preserves_my_drive_collisions_and_unsafe_drive_names() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    for (id, name) in [("collision", "Shared Drives"), ("collision-fallback", "Shared Drives [Syncjetty]"), ("collision-number", "Shared Drives [Syncjetty 2]")] {
        cloud.cloud.add(id, name);
    }
    cloud.cloud.0.lock().unwrap().paginate = true;
    let unsafe_name = format!("Engineering/\n\u{7f}%{}", "界".repeat(150));
    cloud.cloud.0.lock().unwrap().items.get_mut("team").unwrap().metadata.entry.name = unsafe_name.clone();
    let mount = temp.path().join("mount");
    let engine = cloud.open(&temp.path().join("state.sqlite"));
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    let root_page = browse(&engine, "root", false).await;
    if listing(&root_page, "root").next_page.is_some() { browse(&engine, "root", true).await; }
    let drives = browse(&engine, SHARED_DRIVES_ROOT, false).await;
    let represented = listing(&drives, SHARED_DRIVES_ROOT).entries.iter().find(|entry| entry.id == "team").unwrap();
    assert!(represented.name.starts_with("Engineering%2F%0A%7F%25"));
    assert!(represented.name.ends_with(" [team]"));
    assert!(represented.name.len() <= 255);
    assert!(listing(&drives, SHARED_DRIVES_ROOT).hold_reason(represented).is_none());
    assert_eq!(drives.accounts[0].shared_drives.iter().find(|drive| drive.id == "team").unwrap().name, unsafe_name);
    let drive_path = mount.join("Shared Drives [Syncjetty 3]").join(&represented.name);
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    for name in ["Shared Drives", "Shared Drives [Syncjetty]", "Shared Drives [Syncjetty 2]"] {
        assert_eq!(read(mount.join(name)).await, ORIGINAL);
    }
    assert_eq!(read(drive_path.join("Projects/notes.bin")).await, ORIGINAL);
    let contents = tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::read_dir(mount).unwrap().map(|entry| entry.unwrap().file_name()).collect::<Vec<_>>() }).await.unwrap();
    assert!(contents.iter().any(|name| name == "Shared Drives [Syncjetty 3]"));
    let denied = tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::write(mount.join("Shared Drives [Syncjetty 3]/not-a-drive.bin"), LOCAL).unwrap_err().raw_os_error() }).await.unwrap();
    assert_eq!(denied, Some(libc::EOPNOTSUPP));
    let denied_root = tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::create_dir(mount.join("Shared Drives [Syncjetty 3]")).unwrap_err().raw_os_error() }).await.unwrap();
    assert!(matches!(denied_root, Some(libc::EEXIST) | Some(libc::EOPNOTSUPP)));
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_shared_drive_bytes_capabilities_pending_saves_conflicts_and_remote_deletion() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("mount");
    let engine = cloud.open(&database);
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    browse(&engine, "root", false).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    browse(&engine, "other", false).await;
    let path = mount.join("Shared Drives/Engineering [team]/Projects/notes.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    let other = mount.join("Shared Drives/Engineering [other]/notes.bin");
    assert_eq!(read(other.clone()).await, ORIGINAL);
    cloud.cloud.0.lock().unwrap().items.get_mut("team-folder").unwrap().metadata.can_add_children = false;
    let denied_create = tokio::task::spawn_blocking({ let parent = path.parent().unwrap().to_owned(); move || std::fs::write(parent.join("denied.bin"), LOCAL).unwrap_err().raw_os_error() }).await.unwrap();
    assert_eq!(denied_create, Some(libc::EACCES));
    let denied_folder = tokio::task::spawn_blocking({ let parent = path.parent().unwrap().to_owned(); move || std::fs::create_dir(parent.join("denied-folder")).unwrap_err().raw_os_error() }).await.unwrap();
    assert_eq!(denied_folder, Some(libc::EACCES));
    assert!(!engine.command(Command::Snapshot).await.unwrap().accounts[0].uploads.iter().any(|upload| upload.entry.name.starts_with("denied")));
    cloud.cloud.0.lock().unwrap().items.get_mut("team-folder").unwrap().metadata.can_add_children = true;
    cloud.edit("team-file", REMOTE);
    browse(&engine, "team-folder", false).await;
    assert_eq!(read(path.clone()).await, REMOTE);
    cloud.cloud.0.lock().unwrap().items.get_mut("team-file").unwrap().metadata.can_edit = false;
    let denied = tokio::task::spawn_blocking({ let path = path.clone(); move || std::fs::OpenOptions::new().write(true).open(path).unwrap_err().raw_os_error() }).await.unwrap();
    assert_eq!(denied, Some(libc::EACCES));
    cloud.cloud.0.lock().unwrap().items.get_mut("team-file").unwrap().metadata.can_edit = true;
    // A denied open accepted no bytes. A separate local create exercises durable pending state.
    assert!(engine.shutdown().await); drop(engine);
    let engine = cloud.open(&database); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    cloud.cloud.0.lock().unwrap().uploads_unavailable = true;
    let create = mount.join("Shared Drives/Engineering [team]/Projects/local.bin");
    tokio::task::spawn_blocking({ let create = create.clone(); move || std::fs::write(create, LOCAL).unwrap() }).await.unwrap();
    assert_eq!(read(create.clone()).await, LOCAL);
    let pending = engine.command(Command::Snapshot).await.unwrap();
    let local_id = pending.accounts[0].uploads.iter().find(|upload| upload.entry.name == "local.bin").unwrap().entry_id.clone();
    cloud.members.lock().unwrap().retain(|id| id != "team");
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    assert_eq!(read(create.clone()).await, LOCAL);
    assert!(engine.shutdown().await); drop(engine);
    let engine = cloud.open(&database); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert!(retained.accounts[0].uploads.iter().any(|upload| upload.entry_id == local_id && upload.state != UploadState::Uploaded));
    assert_eq!(read(create.clone()).await, LOCAL);
    cloud.members.lock().unwrap().push("team".into());
    cloud.cloud.0.lock().unwrap().uploads_unavailable = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let uploaded = wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == local_id && upload.state == UploadState::Uploaded)).await;
    let remote_id = uploaded.accounts[0].uploads.iter().find(|upload| upload.entry_id == local_id).unwrap().remote_id.clone().unwrap();
    assert_eq!(cloud.cloud.item(&remote_id).bytes, LOCAL);
    cloud.cloud.0.lock().unwrap().uploads_unavailable = true;
    save(create.clone(), REMOTE).await;
    cloud.cloud.0.lock().unwrap().items.get_mut(&remote_id).unwrap().metadata.can_edit = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == local_id && upload.write_denied)).await;
    assert_eq!(read(create.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item(&remote_id).bytes, LOCAL);
    cloud.edit(&remote_id, b"independent remote edit");
    browse(&engine, "team-folder", false).await;
    let conflict = engine.command(Command::Snapshot).await.unwrap();
    assert!(conflict.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == local_id));
    assert_eq!(read(create.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item(&remote_id).bytes, b"independent remote edit");
    cloud.publish("other", "other-file", true, Some(cloud.cloud.item("other-file").metadata.entry));
    cloud.cloud.0.lock().unwrap().items.remove("other-file");
    browse(&engine, "other", false).await;
    assert!(tokio::task::spawn_blocking(move || std::fs::read(other)).await.unwrap().is_err());
    assert_eq!(read(create).await, REMOTE);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_shared_drive_saves_and_creates_survive_restart_and_resume_scoped_uploads() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("mount");
    let engine = cloud.open(&database);
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    browse(&engine, "root", false).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    browse(&engine, "team", false).await;
    let discovered = browse(&engine, "team-folder", false).await;
    let cursor = listing(&discovered, "team-folder").change_cursor.clone();
    let parent = mount.join("Shared Drives/Engineering [team]/Projects");
    let existing = parent.join("notes.bin");
    let created = parent.join("offline.bin");
    assert_eq!(read(existing.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(existing.clone(), LOCAL).await;
    tokio::task::spawn_blocking({ let created = created.clone(); move || std::fs::write(created, REMOTE).unwrap() }).await.unwrap();
    assert_eq!(read(existing.clone()).await, LOCAL);
    assert_eq!(read(created.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item("team-file").bytes, ORIGINAL);
    let pending = engine.command(Command::Snapshot).await.unwrap();
    let created_id = pending.accounts[0].uploads.iter().find(|upload| upload.entry.name == "offline.bin").unwrap().entry_id.clone();
    assert!(pending.accounts[0].uploads.iter().all(|upload| upload.state != UploadState::Uploaded));
    assert!(engine.shutdown().await); drop(engine);
    let restarted = cloud.open(&database);
    restarted.resume_mounts().await.unwrap(); mounted(&restarted).await;
    let retained = restarted.command(Command::Snapshot).await.unwrap();
    assert!(retained.accounts[0].work_offline);
    assert_eq!(listing(&retained, "team-folder").change_cursor, cursor);
    assert_eq!(read(existing.clone()).await, LOCAL);
    assert_eq!(read(created.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item("team-file").bytes, ORIGINAL);
    restarted.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    restarted.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let uploaded = wait_for(&restarted, |snapshot| !snapshot.accounts[0].uploads.is_empty() && snapshot.accounts[0].uploads.iter().all(|upload| upload.state == UploadState::Uploaded)).await;
    let remote_id = uploaded.accounts[0].uploads.iter().find(|upload| upload.entry_id == created_id).unwrap().remote_id.as_ref().unwrap();
    assert_eq!(cloud.cloud.item("team-file").bytes, LOCAL);
    let remote = cloud.cloud.item(remote_id);
    assert_eq!(remote.bytes, REMOTE);
    assert_eq!(remote.metadata.entry.parents, ["team-folder"]);
    assert!(listing(&uploaded, "team-folder").change_cursor.as_ref().unwrap().starts_with("team:"));
    assert_eq!(read(existing).await, LOCAL);
    assert_eq!(read(created).await, REMOTE);
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_drive_conflict_resolution_preserves_both_versions_until_explicit_choice() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("mount");
    let engine = cloud.open(&database);
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    browse(&engine, "root", false).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    let path = mount.join("Shared Drives/Engineering [team]/Projects/notes.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(path.clone(), LOCAL).await;
    cloud.edit("team-file", REMOTE);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    wait_for(&engine, |snapshot| snapshot.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "team-file")).await;
    assert_eq!(read(path.clone()).await, LOCAL);
    assert_eq!(cloud.cloud.item("team-file").bytes, REMOTE);
    let reviewed = engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "team-file".into() }).await.unwrap();
    let review = reviewed.accounts[0].conflicts.iter().find(|conflict| conflict.entry_id == "team-file").unwrap().review.clone().unwrap();
    engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "team-file".into(), review, choice: ConflictChoice::KeepLocal }).await.unwrap();
    assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].conflicts.is_empty());
    assert_eq!(cloud.cloud.item("team-file").bytes, LOCAL);
    assert_eq!(read(path).await, LOCAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_drive_refresh_after_resolution_preserves_current_contents() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let engine = cloud.open(&temp.path().join("state.sqlite"));
    let mount = temp.path().join("mount");
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    browse(&engine, "root", false).await;
    browse(&engine, SHARED_DRIVES_ROOT, false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    let path = mount.join("Shared Drives/Engineering [team]/Projects/notes.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(path.clone(), LOCAL).await;
    cloud.edit("team-file", REMOTE);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    let conflict = browse(&engine, "team-folder", false).await;
    assert!(conflict.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "team-file"));
    let reviewed = engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "team-file".into() }).await.unwrap();
    let review = reviewed.accounts[0].conflicts.iter().find(|conflict| conflict.entry_id == "team-file").unwrap().review.clone().unwrap();
    engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "team-file".into(), review, choice: ConflictChoice::KeepLocal }).await.unwrap();
    // This folder still has a cursor from before the conflicting edit. Replaying
    // it after resolution must observe the current file, not obsolete bytes.
    browse(&engine, "team", false).await;
    assert_eq!(read(path).await, LOCAL);
    assert_eq!(cloud.cloud.item("team-file").bytes, LOCAL);
    assert!(engine.shutdown().await);
}
