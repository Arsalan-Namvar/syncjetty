mod support;
#[path = "support/discovery.rs"]
mod discovery_support;
use discovery_support::*;
use syncjetty::*;

fn shared_cloud() -> std::sync::Arc<Cloud> {
    let cloud = Cloud::new();
    let mut state = cloud.0.lock().unwrap();
    for (id, name, parent, folder, writable) in [
        ("shared-write", "Editor folder", "inaccessible-owner-parent", true, true),
        ("shared-read", "Reader folder", "inaccessible-owner-parent", true, false),
        ("edit-file", "edit.bin", "shared-write", false, true),
        ("read-file", "read.bin", "shared-read", false, false),
    ] {
        let mut metadata = entry(id, name, parent, folder);
        metadata.access = Some(EntryAccess { shared_with_me: folder, owners: vec!["owner@example.test".into()], can_edit: writable, can_add_children: folder && writable });
        state.items.insert(id.into(), Item { metadata: RemoteFile { entry: metadata, revision: "etag-1".into(), can_edit: writable, can_add_children: folder && writable }, bytes: if folder { vec![] } else { ORIGINAL.to_vec() } });
    }
    drop(state);
    cloud
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_identity_permissions_and_real_parents_survive_restart_without_downloads() {
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive"); std::fs::create_dir(&mount).unwrap();
    let db = temp.path().join("state.db");
    let cloud = shared_cloud();
    let engine = open(&db, &cloud); connect_metadata(&engine, &mount).await;
    let root = browse(&engine, "root", false).await;
    assert!(!listing(&root, "root").entries.iter().any(Entry::is_shared_root));
    let snapshot = browse(&engine, SHARED_FOLDER_ID, false).await;
    assert_eq!(ids(&snapshot, SHARED_FOLDER_ID), ["shared-read", "shared-write"]);
    assert!(snapshot.accounts[0].downloads.is_empty());
    for folder in &listing(&snapshot, SHARED_FOLDER_ID).entries {
        assert_eq!(folder.parents, ["inaccessible-owner-parent"]);
        assert_eq!(folder.access.as_ref().unwrap().owners, ["owner@example.test"]);
    }
    let read = browse(&engine, "shared-read", false).await;
    assert_eq!(ids(&read, "shared-read"), ["read-file"]);
    assert!(!listing(&read, "shared-read").entries[0].access.as_ref().unwrap().can_edit);
    assert!(!read.accounts[0].needs_reconnect);
    assert!(engine.shutdown().await); drop(engine);
    let restarted = open(&db, &cloud);
    let durable = restarted.command(Command::Snapshot).await.unwrap();
    assert_eq!(ids(&durable, SHARED_FOLDER_ID), ["shared-read", "shared-write"]);
    assert_eq!(ids(&durable, "shared-read"), ["read-file"]);
    assert!(durable.accounts[0].downloads.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_mount_reads_read_only_shared_bytes_and_syncs_only_authorized_edits() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive"); std::fs::create_dir(&mount).unwrap();
    let cloud = shared_cloud(); let engine = open(&temp.path().join("state.db"), &cloud);
    connect(&engine).await; activate(&engine, &mount).await;
    let reader = mount.join("Shared with you/Reader folder/read.bin");
    assert_eq!(read(reader.clone()).await, ORIGINAL);
    let read_dir = reader.parent().unwrap().to_path_buf();
    tokio::task::spawn_blocking(move || {
        assert_eq!(std::fs::OpenOptions::new().write(true).open(reader).unwrap_err().raw_os_error(), Some(libc::EACCES));
        assert_eq!(std::fs::write(read_dir.join("forbidden.bin"), b"denied").unwrap_err().raw_os_error(), Some(libc::EACCES));
    }).await.unwrap();
    let editor = mount.join("Shared with you/Editor folder/edit.bin");
    assert_eq!(read(editor.clone()).await, ORIGINAL);
    cloud.0.lock().unwrap().inspections_unavailable = true;
    cloud.0.lock().unwrap().changes_error = Some(ProviderError::Unavailable);
    let offline = browse(&engine, "shared-write", false).await;
    assert!(matches!(listing(&offline, "shared-write").state, Discovery::Failed(_)));
    save(editor.clone(), LOCAL).await;
    assert_eq!(read(editor.clone()).await, LOCAL);
    assert_eq!(cloud.item("edit-file").bytes, ORIGINAL);
    cloud.0.lock().unwrap().changes_error = None;
    cloud.0.lock().unwrap().inspections_unavailable = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait_for(&engine, |s| s.accounts[0].uploads.iter().any(|u| u.entry_id == "edit-file" && matches!(u.state, UploadState::Uploaded))).await;
    assert_eq!(cloud.item("edit-file").bytes, LOCAL);
    assert_eq!(cloud.item("read-file").bytes, ORIGINAL);
    assert_eq!(cloud.item("shared-write").metadata.entry.parents, ["inaccessible-owner-parent"]);
    assert_eq!(read(editor).await, LOCAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoked_shared_folder_retains_acknowledged_local_work_and_cached_reads_across_restart() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive"); std::fs::create_dir(&mount).unwrap();
    let db = temp.path().join("state.db"); let cloud = shared_cloud();
    let engine = open(&db, &cloud); connect(&engine).await; activate(&engine, &mount).await;
    let path = mount.join("Shared with you/Editor folder/edit.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    cloud.0.lock().unwrap().uploads_unavailable = true;
    save(path.clone(), LOCAL).await;
    cloud.remove("shared-write", false);
    let lost = browse(&engine, SHARED_FOLDER_ID, false).await;
    assert!(lost.accounts[0].discovery_holds.contains_key("shared-write"));
    assert!(lost.accounts[0].pending_deletions.is_empty());
    assert!(lost.accounts[0].uploads.iter().any(|upload| upload.entry_id == "edit-file" && !matches!(upload.state, UploadState::Uploaded)));
    assert_eq!(read(path.clone()).await, LOCAL);
    assert_eq!(cloud.item("edit-file").bytes, ORIGINAL);
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&db, &cloud); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    let durable = engine.command(Command::Snapshot).await.unwrap();
    assert!(durable.accounts[0].discovery_holds.contains_key("shared-write"));
    assert!(durable.accounts[0].uploads.iter().any(|upload| upload.entry_id == "edit-file" && !matches!(upload.state, UploadState::Uploaded)));
    assert_eq!(read(path).await, LOCAL);
    assert_eq!(cloud.item("edit-file").bytes, ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_remote_moves_preserve_cached_identity_and_concurrent_edits_hold_both_versions() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive"); std::fs::create_dir(&mount).unwrap();
    let db = temp.path().join("state.db"); let cloud = shared_cloud();
    let engine = open(&db, &cloud); connect(&engine).await; activate(&engine, &mount).await;
    let old = mount.join("Shared with you/Editor folder/edit.bin");
    assert_eq!(read(old.clone()).await, ORIGINAL);
    cloud.move_to("shared-write", "Renamed editor", "different-inaccessible-parent");
    browse(&engine, SHARED_FOLDER_ID, false).await;
    let path = mount.join("Shared with you/Renamed editor/edit.bin");
    cloud.0.lock().unwrap().downloads_unavailable = true;
    assert_eq!(read(path.clone()).await, ORIGINAL);
    cloud.0.lock().unwrap().uploads_unavailable = true;
    save(path.clone(), LOCAL).await;
    cloud.edit("edit-file", REMOTE);
    let changed = browse(&engine, "shared-write", false).await;
    assert!(changed.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "edit-file"));
    assert_eq!(read(path.clone()).await, LOCAL);
    assert_eq!(cloud.item("edit-file").bytes, REMOTE);
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&db, &cloud); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    let durable = engine.command(Command::Snapshot).await.unwrap();
    assert!(durable.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "edit-file"));
    assert_eq!(read(path.clone()).await, LOCAL);
    cloud.0.lock().unwrap().uploads_unavailable = false;
    cloud.0.lock().unwrap().downloads_unavailable = false;
    let reviewed = engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "edit-file".into() }).await.unwrap();
    let review = reviewed.accounts[0].conflicts.iter().find(|conflict| conflict.entry_id == "edit-file").unwrap().review.clone().unwrap();
    engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "edit-file".into(), review, choice: ConflictChoice::KeepLocal }).await.unwrap();
    assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].conflicts.is_empty());
    assert_eq!(read(path).await, LOCAL);
    assert_eq!(cloud.item("edit-file").bytes, LOCAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_offline_saves_and_creates_survive_restart_without_bypassing_online_permissions() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive"); std::fs::create_dir(&mount).unwrap();
    let db = temp.path().join("state.db"); let cloud = shared_cloud();
    let engine = open(&db, &cloud); connect(&engine).await; activate(&engine, &mount).await;
    let editor = mount.join("Shared with you/Editor folder/edit.bin");
    let created = mount.join("Shared with you/Editor folder/offline.bin");
    assert_eq!(read(editor.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(editor.clone(), LOCAL).await;
    let create_path = created.clone();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(create_path).unwrap();
        file.write_all(REMOTE).unwrap(); file.sync_all().unwrap();
    }).await.unwrap();
    let pending = engine.command(Command::Snapshot).await.unwrap();
    assert!(pending.accounts[0].work_offline);
    assert_eq!(pending.accounts[0].uploads.iter().filter(|upload| !matches!(upload.state, UploadState::Uploaded)).count(), 2);
    assert_eq!(cloud.item("edit-file").bytes, ORIGINAL);
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&db, &cloud); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].work_offline);
    assert_eq!(read(editor.clone()).await, LOCAL);
    assert_eq!(read(created).await, REMOTE);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let uploaded = wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.len() == 2
        && snapshot.accounts[0].uploads.iter().all(|upload| matches!(upload.state, UploadState::Uploaded))).await;
    assert_eq!(cloud.item("edit-file").bytes, LOCAL);
    let created = uploaded.accounts[0].uploads.iter().find(|upload| upload.entry.name == "offline.bin").unwrap();
    assert_eq!(cloud.item(created.remote_id.as_deref().unwrap()).bytes, REMOTE);
    cloud.0.lock().unwrap().items.get_mut("shared-write").unwrap().metadata.can_add_children = false;
    let denied = mount.join("Shared with you/Editor folder/denied.bin");
    tokio::task::spawn_blocking(move || {
        assert_eq!(std::fs::write(denied, b"not authorized").unwrap_err().raw_os_error(), Some(libc::EACCES));
    }).await.unwrap();
    assert!(!cloud.0.lock().unwrap().items.values().any(|item| item.metadata.entry.name == "denied.bin"));
    assert!(engine.shutdown().await);
}
