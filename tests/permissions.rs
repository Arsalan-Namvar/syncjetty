mod support;
#[path = "support/discovery.rs"]
mod fixture;

use async_trait::async_trait;
use fixture::*;
use std::{collections::HashMap, path::Path, sync::{Arc, Mutex}};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

// Only the external provider is simulated. Saves use the real mounted filesystem;
// durable intent, holds, and conflicts are observed through Engine commands.
struct PermissionCloud {
    cloud: Arc<Cloud>,
    errors: Mutex<HashMap<String, ProviderError>>,
    upload_errors: Mutex<HashMap<String, ProviderError>>,
}

#[derive(Clone, Copy, Debug)]
enum Scope { MyDrive, SharedFolder, SharedDrive }
impl Scope {
    fn root(self) -> &'static str {
        match self { Self::MyDrive => "root", Self::SharedFolder => "shared", Self::SharedDrive => "team" }
    }
    fn path(self) -> &'static str {
        match self { Self::MyDrive => "existing.bin", Self::SharedFolder => "Shared with you/Shared folder/existing.bin", Self::SharedDrive => "Shared Drives/Team [team]/existing.bin" }
    }
}
const SCOPES: [Scope; 3] = [Scope::MyDrive, Scope::SharedFolder, Scope::SharedDrive];

impl PermissionCloud {
    fn new(scope: Scope) -> Arc<Self> {
        let cloud = Cloud::new();
        {
            let mut state = cloud.0.lock().unwrap();
            if scope.root() != "root" {
                let mut root = entry(scope.root(), if matches!(scope, Scope::SharedFolder) { "Shared folder" } else { "Team" }, "", true);
                root.access = Some(EntryAccess { shared_with_me: matches!(scope, Scope::SharedFolder), owners: vec!["owner@example.test".into()], can_edit: true, can_add_children: true });
                state.items.insert(root.id.clone(), Item { metadata: RemoteFile { entry: root, revision: "etag-root".into(), can_edit: true, can_add_children: true }, bytes: vec![] });
            }
            for id in ["existing", "safe", "folder"] {
                state.items.get_mut(id).unwrap().metadata.entry.parents = vec![scope.root().into()];
            }
        }
        Arc::new(Self { cloud, errors: Mutex::new(HashMap::new()), upload_errors: Mutex::new(HashMap::new()) })
    }
    fn error(&self, id: &str, error: Option<ProviderError>) {
        let mut errors = self.errors.lock().unwrap();
        if let Some(error) = error { errors.insert(id.into(), error); } else { errors.remove(id); }
    }
    fn check(&self, id: &str) -> Result<(), ProviderError> {
        self.errors.lock().unwrap().get(id).cloned().map_or(Ok(()), Err)
    }
    fn permission_version(&self, id: &str, editable: bool, version: &str) {
        let mut state = self.cloud.0.lock().unwrap();
        let item = state.items.get_mut(id).unwrap();
        item.metadata.can_edit = editable;
        item.metadata.can_add_children = editable;
        item.metadata.entry.access = Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: editable, can_add_children: editable });
        item.metadata.entry.version = Some(version.into());
        item.metadata.revision = format!("etag-{version}");
    }
}

#[async_trait]
impl Drive for PermissionCloud {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { self.cloud.authorize(cancel).await }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { self.cloud.refresh(credentials).await }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> { self.check(folder)?; self.cloud.verify_scope(credentials, folder).await }
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> { self.check(folder)?; self.cloud.list(credentials, folder, page).await }
    async fn list_shared(&self, credentials: &Credentials, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list_shared(credentials, page).await }
    async fn shared_drives(&self, _: &Credentials, _: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        let drives = self.cloud.0.lock().unwrap().items.contains_key("team").then(|| SharedDrive { id: "team".into(), name: "Team".into(), available: true, last_success: None, error: None }).into_iter().collect();
        Ok(SharedDrivesPage { drives, next_page: None })
    }
    async fn list_in_drive(&self, credentials: &Credentials, folder: &str, page: Option<&str>, _: Option<&str>) -> Result<Page, ProviderError> { self.list(credentials, folder, page).await }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> { self.cloud.start_changes(credentials).await }
    async fn start_drive_changes(&self, credentials: &Credentials, _: Option<&str>) -> Result<String, ProviderError> { self.start_changes(credentials).await }
    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> { self.cloud.changes(credentials, cursor).await }
    async fn drive_changes(&self, credentials: &Credentials, cursor: &str, _: Option<&str>) -> Result<ChangesPage, ProviderError> { self.changes(credentials, cursor).await }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> { self.check(id)?; self.cloud.inspect(credentials, id).await }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> { self.check(&entry.id)?; self.cloud.download(credentials, entry, destination).await }
    async fn reserve_id(&self, credentials: &Credentials) -> Result<String, ProviderError> { self.cloud.reserve_id(credentials).await }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.check(&request.entry.id)?;
        if let Some(error) = self.upload_errors.lock().unwrap().get(&request.entry.id).cloned() { return Err(error); }
        if self.cloud.0.lock().unwrap().items.get(&request.entry.id).is_some_and(|item| !item.metadata.can_edit) { return Err(denied()); }
        self.cloud.upload(credentials, request, source).await
    }
    async fn mutate_namespace(&self, _: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        self.check(&expected.entry.id)?;
        let mut state = self.cloud.0.lock().unwrap();
        let item = state.items.get_mut(&expected.entry.id).ok_or(ProviderError::NotFound)?;
        if !item.metadata.can_edit { return Err(denied()); }
        if item.metadata.revision != expected.revision { return Err(ProviderError::Conflict); }
        if let Some(desired) = desired {
            item.metadata.entry.name = desired.name.clone();
            item.metadata.entry.parents = desired.parents.clone();
            item.metadata.entry.version = Some("namespace-applied".into());
            item.metadata.revision = "etag-namespace-applied".into();
            Ok(Some(item.metadata.clone()))
        } else {
            // Deliberately permit recursive provider deletion: the Engine must
            // hold folders under ADR-0005, not rely on a helpful fake provider.
            let id = expected.entry.id.clone();
            state.items.retain(|key, item| key != &id && !item.metadata.entry.parents.contains(&id));
            Ok(None)
        }
    }
}
fn denied() -> ProviderError { ProviderError::PermissionDenied("write permission missing; permanent deletion not substituted".into()) }
fn open_engine(path: &Path, cloud: &Arc<PermissionCloud>) -> Engine { Engine::open(path, Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap() }
async fn offline(engine: &Engine, value: bool) { engine.command(Command::SetOffline { account_id: "alice".into(), offline: value }).await.unwrap(); }
async fn sync(engine: &Engine) { engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap(); }
async fn setup(engine: &Engine, mount: &Path, scope: Scope, fuse: bool) {
    connect_metadata(engine, mount).await;
    if fuse { mounted(engine).await; }
    browse(engine, "root", false).await;
    if matches!(scope, Scope::SharedFolder) { browse(engine, SHARED_FOLDER_ID, false).await; }
    if matches!(scope, Scope::SharedDrive) { browse(engine, SHARED_DRIVES_ROOT, false).await; }
    if scope.root() != "root" { browse(engine, scope.root(), false).await; }
    browse(engine, "folder", false).await;
}
async fn rename(engine: &Engine, id: &str, parent: &str, name: &str) -> Snapshot {
    engine.command(Command::RenameLocal { account_id: "alice".into(), entry_id: id.into(), parent_id: parent.into(), name: name.into(), replace: false }).await.unwrap()
}
async fn delete(engine: &Engine, id: &str) -> Snapshot {
    engine.command(Command::DeleteLocal { account_id: "alice".into(), entry_id: id.into() }).await.unwrap()
}
fn held(snapshot: &Snapshot, id: &str) -> bool {
    snapshot.accounts[0].namespace_changes.iter().any(|change| change.entry_id == id && change.error.is_some())
}
fn blocked_upload(snapshot: &Snapshot) -> bool {
    snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.write_denied && matches!(&upload.state, UploadState::Failed(reason) if !reason.is_empty()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn known_read_only_saves_are_rejected_before_acceptance_in_each_storage_scope() {
    if !fuse_enabled() { return; }
    for scope in SCOPES {
        let temp = tempfile::tempdir().unwrap();
        let cloud = PermissionCloud::new(scope);
        cloud.permission_version("existing", false, "read-only");
        let engine = open_engine(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("drive");
        setup(&engine, &mount, scope, true).await;
        let path = mount.join(scope.path());
        assert_eq!(read(path.clone()).await, ORIGINAL, "{scope:?}");
        let result = tokio::task::spawn_blocking(move || std::fs::OpenOptions::new().write(true).truncate(true).open(path).map(|_| ())).await.unwrap();
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EACCES), "{scope:?}");
        assert_eq!(read(mount.join(scope.path())).await, ORIGINAL);
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(!snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing"));
        assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
        // Publish a permission-only provider change; no pending save exists to
        // trigger upload recovery, so SyncNow must refresh cached write denial.
        cloud.cloud.move_to("existing", "existing.bin", scope.root());
        cloud.permission_version("existing", true, "read-only-restored");
        sync(&engine).await;
        wait_for(&engine, |snapshot| listing(snapshot, scope.root()).entries.iter().any(|entry| entry.id == "existing" && entry.access.as_ref().is_some_and(|access| access.can_edit))).await;
        save(mount.join(scope.path()), LOCAL).await;
        sync(&engine).await;
        wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state == UploadState::Uploaded)).await;
        assert_eq!(cloud.cloud.item("existing").bytes, LOCAL);
        assert_eq!(read(mount.join(scope.path())).await, LOCAL);
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_saves_survive_permission_denial_and_reopen_then_recover_metadata_only_changes() {
    if !fuse_enabled() { return; }
    for scope in SCOPES {
        let temp = tempfile::tempdir().unwrap();
        let cloud = PermissionCloud::new(scope);
        let database = temp.path().join("state.sqlite");
        let mount = temp.path().join("drive");
        let engine = open_engine(&database, &cloud);
        setup(&engine, &mount, scope, true).await;
        assert_eq!(read(mount.join(scope.path())).await, ORIGINAL);
        offline(&engine, true).await;
        save(mount.join(scope.path()), LOCAL).await;
        cloud.upload_errors.lock().unwrap().insert("existing".into(), denied());
        offline(&engine, false).await;
        sync(&engine).await;
        let snapshot = wait_for(&engine, blocked_upload).await;
        assert!(!snapshot.accounts[0].needs_reconnect);
        assert!(snapshot.accounts[0].conflicts.is_empty());
        assert_eq!(read(mount.join(scope.path())).await, LOCAL);
        assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
        offline(&engine, true).await;
        assert!(engine.shutdown().await); drop(engine);

        let engine = open_engine(&database, &cloud);
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(blocked_upload(&snapshot), "{scope:?}: {snapshot:#?}");
        engine.resume_mounts().await.unwrap(); mounted(&engine).await;
        assert_eq!(read(mount.join(scope.path())).await, LOCAL);
        cloud.permission_version("existing", true, "permission-restored");
        cloud.upload_errors.lock().unwrap().remove("existing");
        offline(&engine, false).await;
        sync(&engine).await;
        let snapshot = wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state == UploadState::Uploaded)).await;
        assert!(snapshot.accounts[0].conflicts.is_empty(), "{scope:?}: {snapshot:#?}");
        assert_eq!(cloud.cloud.item("existing").bytes, LOCAL);
        assert_eq!(read(mount.join(scope.path())).await, LOCAL);
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn denied_namespace_intents_survive_reopen_and_permission_only_changes_without_blocking_eligible_work() {
    for scope in SCOPES {
        for deleting in [false, true] {
            let temp = tempfile::tempdir().unwrap(); let cloud = PermissionCloud::new(scope);
            let database = temp.path().join("state.sqlite"); let engine = open_engine(&database, &cloud);
            setup(&engine, &temp.path().join("drive"), scope, false).await;
            offline(&engine, true).await;
            if deleting { delete(&engine, "existing").await; } else { rename(&engine, "existing", "folder", "saved-name.bin").await; }
            cloud.error("existing", Some(denied()));
            rename(&engine, "safe", scope.root(), "eligible.bin").await;
            offline(&engine, false).await; sync(&engine).await;
            let snapshot = wait_for(&engine, |snapshot| held(snapshot, "existing") && !snapshot.accounts[0].namespace_changes.iter().any(|change| change.entry_id == "safe")).await;
            assert!(!snapshot.accounts[0].needs_reconnect);
            assert_eq!(cloud.cloud.item("safe").metadata.entry.name, "eligible.bin");
            assert_eq!(cloud.cloud.item("safe").bytes, ORIGINAL);
            assert_eq!(cloud.cloud.item("existing").metadata.entry.name, "existing.bin");
            offline(&engine, true).await; assert!(engine.shutdown().await); drop(engine);
            let engine = open_engine(&database, &cloud);
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            let intent = snapshot.accounts[0].namespace_changes.iter().find(|change| change.entry_id == "existing").unwrap();
            assert!(intent.error.is_some());
            if deleting { assert!(intent.desired.is_none()); } else {
                let desired = intent.desired.as_ref().unwrap(); assert_eq!(desired.name, "saved-name.bin"); assert_eq!(desired.parents, ["folder"]);
            }
            cloud.permission_version("existing", true, "permission-restored"); cloud.error("existing", None);
            offline(&engine, false).await; sync(&engine).await;
            let snapshot = wait_for(&engine, |snapshot| snapshot.accounts[0].namespace_changes.is_empty()).await;
            assert!(snapshot.accounts[0].conflicts.is_empty(), "{scope:?}: {snapshot:#?}");
            if deleting { assert!(!cloud.cloud.0.lock().unwrap().items.contains_key("existing")); } else {
                let remote = cloud.cloud.item("existing"); assert_eq!(remote.metadata.entry.name, "saved-name.bin"); assert_eq!(remote.metadata.entry.parents, ["folder"]); assert_eq!(remote.bytes, ORIGINAL);
            }
            assert!(engine.shutdown().await);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permission_recovery_never_replays_stale_delete_rename_or_move_over_remote_changes() {
    for scope in SCOPES {
        // Every remote change kind must protect a pending deletion; rename/move
        // must also retain incompatible remote namespace changes for review.
        for (operation, remote_change) in [("delete", "contents"), ("delete", "rename"), ("delete", "move"), ("rename", "contents"), ("rename", "rename"), ("move", "contents"), ("move", "move")] {
            let temp = tempfile::tempdir().unwrap(); let cloud = PermissionCloud::new(scope);
            let engine = open_engine(&temp.path().join("state.sqlite"), &cloud);
            setup(&engine, &temp.path().join("drive"), scope, false).await;
            offline(&engine, true).await;
            match operation {
                "delete" => { delete(&engine, "existing").await; }
                "rename" => { rename(&engine, "existing", scope.root(), "local-name.bin").await; }
                _ => { rename(&engine, "existing", "folder", "existing.bin").await; }
            }
            cloud.error("existing", Some(denied())); offline(&engine, false).await; sync(&engine).await;
            wait_for(&engine, |snapshot| held(snapshot, "existing")).await;
            offline(&engine, true).await;
            match remote_change {
                "contents" => cloud.cloud.edit("existing", REMOTE),
                "rename" => cloud.cloud.move_to("existing", "remote-name.bin", scope.root()),
                _ => {
                    let mut state = cloud.cloud.0.lock().unwrap();
                    state.items.insert("other-folder".into(), Item { metadata: RemoteFile { entry: entry("other-folder", "Other", scope.root(), true), revision: "etag-other".into(), can_edit: true, can_add_children: true }, bytes: vec![] });
                    drop(state);
                    cloud.cloud.move_to("existing", "existing.bin", "other-folder");
                }
            }
            let remote = cloud.cloud.item("existing");
            cloud.error("existing", None); offline(&engine, false).await; sync(&engine).await;
            let snapshot = wait_for(&engine, |snapshot| snapshot.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing")).await;
            let intent = snapshot.accounts[0].namespace_changes.iter().find(|change| change.entry_id == "existing").unwrap();
            assert!(intent.observed.is_some(), "{scope:?}/{operation}/{remote_change}");
            if operation == "delete" { assert!(intent.desired.is_none()); } else { assert!(intent.desired.is_some()); }
            assert_eq!(cloud.cloud.item("existing").bytes, remote.bytes);
            assert_eq!(cloud.cloud.item("existing").metadata.entry, remote.metadata.entry);
            assert!(engine.shutdown().await);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_visibility_is_not_deletion_authority_or_account_authentication_failure() {
    for error in [ProviderError::NotFound, denied()] {
        let temp = tempfile::tempdir().unwrap(); let cloud = PermissionCloud::new(Scope::MyDrive);
        let engine = open_engine(&temp.path().join("state.sqlite"), &cloud);
        setup(&engine, &temp.path().join("drive"), Scope::MyDrive, false).await;
        offline(&engine, true).await; delete(&engine, "existing").await;
        cloud.error("existing", Some(error));
        rename(&engine, "safe", "root", "eligible.bin").await;
        offline(&engine, false).await; sync(&engine).await;
        let snapshot = wait_for(&engine, |snapshot| held(snapshot, "existing") && !snapshot.accounts[0].namespace_changes.iter().any(|change| change.entry_id == "safe")).await;
        assert!(!snapshot.accounts[0].needs_reconnect);
        assert!(snapshot.accounts[0].namespace_changes.iter().find(|change| change.entry_id == "existing").unwrap().desired.is_none());
        assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
        assert_eq!(cloud.cloud.item("safe").metadata.entry.name, "eligible.bin");
        assert!(engine.shutdown().await);
    }
    let temp = tempfile::tempdir().unwrap(); let cloud = PermissionCloud::new(Scope::MyDrive);
    let engine = open_engine(&temp.path().join("state.sqlite"), &cloud);
    setup(&engine, &temp.path().join("drive"), Scope::MyDrive, false).await;
    offline(&engine, true).await; delete(&engine, "existing").await;
    cloud.error("existing", Some(ProviderError::Unauthorized)); offline(&engine, false).await; sync(&engine).await;
    let snapshot = wait_for(&engine, |snapshot| snapshot.accounts[0].needs_reconnect).await;
    assert!(snapshot.accounts[0].namespace_changes.iter().any(|change| change.entry_id == "existing" && change.desired.is_none()));
    assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_folder_permission_does_not_authorize_recursive_remote_deletion() {
    let temp = tempfile::tempdir().unwrap(); let cloud = PermissionCloud::new(Scope::MyDrive);
    let engine = open_engine(&temp.path().join("state.sqlite"), &cloud);
    setup(&engine, &temp.path().join("drive"), Scope::MyDrive, false).await;
    offline(&engine, true).await; delete(&engine, "folder").await;
    cloud.error("folder", Some(denied())); offline(&engine, false).await; sync(&engine).await;
    wait_for(&engine, |snapshot| held(snapshot, "folder")).await;
    offline(&engine, true).await;
    cloud.cloud.add("new-child", "child.bin");
    cloud.cloud.move_to("new-child", "child.bin", "folder");
    cloud.permission_version("folder", true, "permission-restored"); cloud.error("folder", None);
    offline(&engine, false).await; sync(&engine).await;
    wait_for(&engine, |snapshot| held(snapshot, "folder")).await;
    assert_eq!(cloud.cloud.item("folder").metadata.entry.id, "folder");
    assert_eq!(cloud.cloud.item("new-child").bytes, ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_save_and_remote_edit_remain_conflicting_after_write_permission_returns() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = PermissionCloud::new(Scope::MyDrive);
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open_engine(&database, &cloud);
    setup(&engine, &mount, Scope::MyDrive, true).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    offline(&engine, true).await;
    save(mount.join("existing.bin"), LOCAL).await;
    cloud.upload_errors.lock().unwrap().insert("existing".into(), denied());
    offline(&engine, false).await; sync(&engine).await;
    wait_for(&engine, blocked_upload).await;
    offline(&engine, true).await;
    cloud.cloud.edit("existing", REMOTE);
    cloud.upload_errors.lock().unwrap().remove("existing");
    rename(&engine, "safe", "root", "eligible.bin").await;
    offline(&engine, false).await; sync(&engine).await;
    let snapshot = wait_for(&engine, |snapshot| snapshot.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing") && snapshot.accounts[0].namespace_changes.is_empty()).await;
    assert!(snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state != UploadState::Uploaded));
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.cloud.item("existing").bytes, REMOTE);
    assert_eq!(cloud.cloud.item("safe").metadata.entry.name, "eligible.bin");
    offline(&engine, true).await; assert!(engine.shutdown().await); drop(engine);
    let engine = open_engine(&database, &cloud);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing"));
    engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.cloud.item("existing").bytes, REMOTE);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_upload_visibility_loss_survives_restart_without_inventing_a_conflict() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = PermissionCloud::new(Scope::SharedFolder);
    let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive");
    let engine = open_engine(&database, &cloud);
    setup(&engine, &mount, Scope::SharedFolder, true).await;
    let path = mount.join(Scope::SharedFolder.path()); assert_eq!(read(path.clone()).await, ORIGINAL);
    offline(&engine, true).await; save(path.clone(), LOCAL).await;
    cloud.error("existing", Some(ProviderError::NotFound));
    offline(&engine, false).await; sync(&engine).await;
    let missing = |snapshot: &Snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && matches!(&upload.state, UploadState::Failed(reason) if reason.contains("visible")));
    let snapshot = wait_for(&engine, missing).await;
    assert!(!snapshot.accounts[0].needs_reconnect); assert!(snapshot.accounts[0].conflicts.is_empty());
    assert_eq!(read(path.clone()).await, LOCAL); assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
    offline(&engine, true).await; assert!(engine.shutdown().await); drop(engine);
    let engine = open_engine(&database, &cloud);
    assert!(missing(&engine.command(Command::Snapshot).await.unwrap()));
    engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    assert_eq!(read(path.clone()).await, LOCAL);
    cloud.error("existing", None); offline(&engine, false).await; sync(&engine).await;
    let snapshot = wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state == UploadState::Uploaded)).await;
    assert!(snapshot.accounts[0].conflicts.is_empty()); assert_eq!(cloud.cloud.item("existing").bytes, LOCAL);
    assert_eq!(read(path).await, LOCAL); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn destination_add_permission_loss_retains_exact_move_until_restoration() {
    for scope in SCOPES {
        let temp = tempfile::tempdir().unwrap(); let cloud = PermissionCloud::new(scope);
        let engine = open_engine(&temp.path().join("state.sqlite"), &cloud);
        setup(&engine, &temp.path().join("drive"), scope, false).await;
        offline(&engine, true).await; rename(&engine, "existing", "folder", "moved.bin").await;
        cloud.permission_version("folder", false, "destination-read-only");
        offline(&engine, false).await; sync(&engine).await;
        let snapshot = wait_for(&engine, |snapshot| held(snapshot, "existing")).await;
        let intent = snapshot.accounts[0].namespace_changes.iter().find(|change| change.entry_id == "existing").unwrap();
        assert!(intent.error.as_ref().unwrap().contains("Destination folder"));
        assert_eq!(intent.desired.as_ref().unwrap().parents, ["folder"]);
        assert_eq!(cloud.cloud.item("existing").metadata.entry.parents, [scope.root()]);
        assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
        cloud.permission_version("folder", true, "destination-restored"); sync(&engine).await;
        wait_for(&engine, |snapshot| snapshot.accounts[0].namespace_changes.is_empty()).await;
        let remote = cloud.cloud.item("existing"); assert_eq!(remote.metadata.entry.parents, ["folder"]); assert_eq!(remote.metadata.entry.name, "moved.bin"); assert_eq!(remote.bytes, ORIGINAL);
        assert!(engine.shutdown().await);
    }
}
