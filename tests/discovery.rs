mod support;
#[path = "support/discovery.rs"]
mod discovery_support;
use discovery_support::*;
use syncjetty::*;

#[tokio::test]
async fn external_shortcut_is_omitted_before_search_or_browsing() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    cloud.add("external", "External target");
    cloud.add("link", "External shortcut");
    {
        let mut state = cloud.0.lock().unwrap();
        state.items.get_mut("external").unwrap().metadata.entry.parents.clear();
        let source = &mut state.items.get_mut("link").unwrap().metadata.entry;
        source.mime_type = "application/vnd.google-apps.shortcut".into();
        source.shortcut = Some(ShortcutDetails { target_id: "external".into(), target_mime_type: "application/octet-stream".into(), target_resource_key: None });
    }
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let snapshot = browse(&engine, "root", false).await;
    assert!(!ids(&snapshot, "root").iter().any(|id| id == "link"));
    assert!(snapshot.search_filenames("External shortcut").entries.is_empty());
    assert_eq!(cloud.item("external").bytes, ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn external_shared_change_cannot_create_a_searchable_or_browsable_root() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, "root", false).await;
    cloud.add("external", "External shared folder");
    {
        let mut state = cloud.0.lock().unwrap();
        let item = state.items.get_mut("external").unwrap();
        item.metadata.entry.mime_type = "application/vnd.google-apps.folder".into();
        item.metadata.entry.parents.clear();
        item.metadata.entry.access = Some(EntryAccess { shared_with_me: true, owners: vec!["Someone else".into()], can_edit: true, can_add_children: true });
    }
    let snapshot = browse(&engine, "root", false).await;
    assert!(snapshot.search_filenames("External shared folder").entries.is_empty());
    assert!(engine.command(Command::Browse { account_id: "alice".into(), folder_id: "external".into(), more: false }).await.is_err());
    assert_eq!(cloud.item("external").metadata.entry.name, "External shared folder");
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn baseline_precedes_paginated_listing_and_replay_survives_page_failure_and_restart() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let cloud = Cloud::new();
    {
        let mut state = cloud.0.lock().unwrap();
        state.paginate = true;
        state.race_on_first_page = true;
    }
    let engine = open(&database, &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let first = browse(&engine, "root", false).await;
    assert_eq!(listing(&first, "root").state, Discovery::Partial);
    assert!(engine.shutdown().await);
    drop(engine);

    // The arrival happened after the first listing page was captured. Neither
    // that page nor the frozen second page includes it.
    cloud.add("later", "later.bin");
    cloud.move_to("arrival", "current-name.bin", "root");
    cloud.0.lock().unwrap().fail_cursor = Some("1".into());
    let engine = open(&database, &cloud);
    let interrupted = browse(&engine, "root", true).await;
    assert!(matches!(&listing(&interrupted, "root").state, Discovery::Failed(reason) if !reason.is_empty()));
    assert!(listing(&interrupted, "root").replay_pending);
    assert!(engine.shutdown().await);
    drop(engine);

    cloud.0.lock().unwrap().fail_cursor = None;
    // Replay must resume without enumerating the folder again.
    cloud.0.lock().unwrap().list_error = Some(ProviderError::Unavailable);
    let engine = open(&database, &cloud);
    let complete = browse(&engine, "root", true).await;
    assert_eq!(listing(&complete, "root").state, Discovery::Complete);
    assert_eq!(ids(&complete, "root"), ["arrival", "existing", "folder", "later", "safe"]);
    let arrival = listing(&complete, "root").entries.iter().find(|e| e.id == "arrival").unwrap();
    assert_eq!(arrival.name, "current-name.bin");
    assert_eq!(listing(&complete, "root").change_cursor.as_deref(), Some("3"));
    assert!(!listing(&complete, "root").replay_pending);
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn ordinary_refresh_uses_changes_and_current_state_instead_of_reenumerating_or_replaying_history() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let initial = browse(&engine, "root", false).await;
    assert_eq!(listing(&initial, "root").state, Discovery::Complete);
    cloud.0.lock().unwrap().list_error = Some(ProviderError::Unavailable);
    cloud.add("added", "old-name.bin");
    cloud.move_to("added", "current-name.bin", "root");
    cloud.edit("existing", REMOTE);
    let updated = browse(&engine, "root", false).await;
    assert_eq!(listing(&updated, "root").state, Discovery::Complete);
    assert_eq!(ids(&updated, "root"), ["added", "existing", "folder", "safe"]);
    let added = listing(&updated, "root").entries.iter().find(|e| e.id == "added").unwrap();
    assert_eq!(added.name, "current-name.bin");
    let existing = listing(&updated, "root").entries.iter().find(|e| e.id == "existing").unwrap();
    assert_eq!(existing.content_revision.as_deref(), Some("checksum-content-3"));
    let again = browse(&engine, "root", false).await;
    assert_eq!(ids(&again, "root"), ids(&updated, "root"));
    assert_eq!(listing(&again, "root").state, Discovery::Complete);
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn uncertain_access_and_change_failures_preserve_known_entries_and_last_success_with_a_reason() {
    for error in [ProviderError::NotFound, ProviderError::PermissionDenied("scope access revoked".into()), ProviderError::Unavailable] {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("state");
        let cloud = Cloud::new();
        let engine = open(&database, &cloud);
        connect_metadata(&engine, &temp.path().join("mount")).await;
        let initial = browse(&engine, "root", false).await;
        let last_success = listing(&initial, "root").last_success;
        assert!(last_success.is_some());
        cloud.remove("existing", true);
        cloud.0.lock().unwrap().scope_error = Some(error);
        let paused = browse(&engine, "root", false).await;
        assert_eq!(ids(&paused, "root"), ids(&initial, "root"));
        assert_eq!(listing(&paused, "root").last_success, last_success);
        assert!(matches!(&listing(&paused, "root").state, Discovery::Failed(reason) if !reason.is_empty()));
        assert!(engine.shutdown().await);
        drop(engine);
        let engine = open(&database, &cloud);
        let retained = engine.command(Command::Snapshot).await.unwrap();
        assert_eq!(ids(&retained, "root"), ids(&initial, "root"));
        assert_eq!(listing(&retained, "root").last_success, last_success);
        assert!(engine.shutdown().await);
    }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let initial = browse(&engine, "root", false).await;
    cloud.0.lock().unwrap().changes_error = Some(ProviderError::Unavailable);
    let paused = browse(&engine, "root", false).await;
    assert_eq!(ids(&paused, "root"), ids(&initial, "root"));
    assert_eq!(listing(&paused, "root").last_success, listing(&initial, "root").last_success);
    assert!(matches!(&listing(&paused, "root").state, Discovery::Failed(reason) if !reason.is_empty()));
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn missing_root_identity_preserves_namespace_and_success_baseline() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let initial = browse(&engine, "root", false).await;
    cloud.0.lock().unwrap().items.remove("root");
    cloud.remove("existing", true);
    let unavailable = browse(&engine, "root", false).await;
    assert_eq!(ids(&unavailable, "root"), ids(&initial, "root"));
    assert_eq!(listing(&unavailable, "root").last_success, listing(&initial, "root").last_success);
    assert!(matches!(&listing(&unavailable, "root").state, Discovery::Failed(reason) if !reason.is_empty()));
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn positively_confirmed_deletion_removes_only_the_deleted_clean_identity_durably() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let cloud = Cloud::new();
    let engine = open(&database, &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, "root", false).await;
    cloud.remove("existing", true);
    let deleted = browse(&engine, "root", false).await;
    assert_eq!(ids(&deleted, "root"), ["folder", "safe"]);
    assert_eq!(listing(&deleted, "root").state, Discovery::Complete);
    assert!(deleted.accounts[0].conflicts.is_empty());
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(ids(&retained, "root"), ["folder", "safe"]);
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn ambiguous_removed_event_preserves_known_entry_and_does_not_claim_a_successful_refresh() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let initial = browse(&engine, "root", false).await;
    cloud.remove("existing", false);
    let paused = browse(&engine, "root", false).await;
    assert_eq!(ids(&paused, "root"), ids(&initial, "root"));
    assert_eq!(listing(&paused, "root").last_success, listing(&initial, "root").last_success);
    assert!(matches!(&listing(&paused, "root").state, Discovery::Failed(reason) if !reason.is_empty()));
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn incomplete_paginated_listing_preserves_known_entries_without_advancing_last_success() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let cloud = Cloud::new();
    cloud.0.lock().unwrap().paginate = true;
    let engine = open(&database, &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, "root", false).await;
    let initial = browse(&engine, "root", true).await;
    assert_eq!(listing(&initial, "root").state, Discovery::Complete);
    // A newly discovered child scope can be incomplete; its known partial
    // entries survive restart and cannot acquire a successful baseline.
    cloud.move_to("safe", "safe.bin", "folder");
    cloud.0.lock().unwrap().incomplete = true;
    let partial = browse(&engine, "folder", false).await;
    assert_eq!(ids(&partial, "folder"), ["safe"]);
    assert_eq!(listing(&partial, "folder").state, Discovery::Partial);
    assert!(listing(&partial, "folder").incomplete);
    assert_eq!(listing(&partial, "folder").last_success, None);
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(ids(&retained, "folder"), ["safe"]);
    assert_eq!(listing(&retained, "folder").last_success, None);
    assert!(listing(&retained, "folder").incomplete);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_content_edits_refresh_bytes_and_metadata_only_rename_and_move_retain_cached_bytes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine).await;
    activate(&engine, &mount).await;
    browse(&engine, "folder", false).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.add("added", "added.bin");
    cloud.edit("existing", REMOTE);
    browse(&engine, "root", false).await;
    assert_eq!(read(mount.join("added.bin")).await, ORIGINAL);
    assert_eq!(read(mount.join("existing.bin")).await, REMOTE);
    let mut opened_before_rename = tokio::fs::File::open(mount.join("existing.bin")).await.unwrap();
    let mut writer_before_rename = tokio::fs::OpenOptions::new().read(true).write(true).open(mount.join("existing.bin")).await.unwrap();
    let checksum = cloud.item("existing").metadata.entry.content_revision;
    cloud.0.lock().unwrap().downloads_unavailable = true;
    cloud.0.lock().unwrap().list_error = Some(ProviderError::Unavailable);
    cloud.move_to("existing", "renamed.bin", "root");
    let renamed = browse(&engine, "root", false).await;
    assert_eq!(listing(&renamed, "root").entries.iter().find(|e| e.id == "existing").unwrap().content_revision, checksum);
    assert_eq!(read(mount.join("renamed.bin")).await, REMOTE);
    assert_eq!(tokio::fs::metadata(mount.join("existing.bin")).await.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    cloud.move_to("existing", "moved.bin", "folder");
    browse(&engine, "root", false).await;
    let moved = browse(&engine, "folder", false).await;
    assert_eq!(listing(&moved, "folder").entries.iter().find(|entry| entry.name == "moved.bin").unwrap().id, "existing");
    assert_eq!(read(mount.join("Folder/moved.bin")).await, REMOTE);
    assert_eq!(tokio::fs::metadata(mount.join("renamed.bin")).await.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    assert_eq!(opened_before_rename.metadata().await.unwrap().len(), REMOTE.len() as u64);
    let mut retained_bytes = Vec::new();
    opened_before_rename.read_to_end(&mut retained_bytes).await.unwrap();
    assert_eq!(retained_bytes, REMOTE);
    cloud.0.lock().unwrap().uploads_unavailable = true;
    writer_before_rename.set_len(0).await.unwrap();
    writer_before_rename.write_all(LOCAL).await.unwrap();
    writer_before_rename.sync_all().await.unwrap();
    assert_eq!(writer_before_rename.metadata().await.unwrap().len(), LOCAL.len() as u64);
    assert_eq!(read(mount.join("Folder/moved.bin")).await, LOCAL);
    drop(writer_before_rename);
    drop(opened_before_rename);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmed_deletion_removes_clean_namespace_but_ambiguous_access_loss_preserves_cached_bytes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine).await;
    activate(&engine, &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    assert_eq!(read(mount.join("safe.bin")).await, ORIGINAL);
    cloud.remove("existing", true);
    let removed = browse(&engine, "root", false).await;
    assert!(!ids(&removed, "root").iter().any(|id| id == "existing"));
    assert!(!tokio::fs::try_exists(mount.join("existing.bin")).await.unwrap());
    assert_eq!(read(mount.join("safe.bin")).await, ORIGINAL);
    cloud.remove("safe", false);
    browse(&engine, "root", false).await;
    assert_eq!(read(mount.join("safe.bin")).await, ORIGINAL);
    assert!(engine.shutdown().await);
}

async fn pending_conflict_survives_restart(remote_deletes: bool) {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let mount = temp.path().join("drive");
    let cloud = Cloud::new();
    let engine = open(&database, &cloud);
    connect(&engine).await;
    activate(&engine, &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    assert_eq!(read(mount.join("safe.bin")).await, ORIGINAL);
    cloud.0.lock().unwrap().uploads_unavailable = true;
    save(mount.join("existing.bin"), LOCAL).await;
    save(mount.join("safe.bin"), LOCAL).await;
    if remote_deletes { cloud.remove("existing", true); } else { cloud.edit("existing", REMOTE); }
    cloud.add("unrelated", "unrelated.bin");
    browse(&engine, "root", false).await;
    let held = wait_for(&engine, |s| s.accounts[0].conflicts.iter().any(|c| c.entry_id == "existing")).await;
    assert!(held.accounts[0].conflicts.iter().any(|c| c.entry_id == "existing" && !c.reason.is_empty()));
    assert!(held.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(read(mount.join("unrelated.bin")).await, ORIGINAL);
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert!(retained.accounts[0].conflicts.iter().any(|c| c.entry_id == "existing"));
    assert!(retained.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    engine.resume_mounts().await.unwrap();
    mounted(&engine).await;
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    cloud.0.lock().unwrap().uploads_unavailable = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let synchronized = wait_for(&engine, |s| s.accounts[0].uploads.iter().any(|u| u.entry_id == "safe" && u.state == UploadState::Uploaded)).await;
    assert!(synchronized.accounts[0].conflicts.iter().any(|c| c.entry_id == "existing"));
    assert_eq!(cloud.item("safe").bytes, LOCAL);
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    if remote_deletes { assert!(!cloud.0.lock().unwrap().items.contains_key("existing")); } else { assert_eq!(cloud.item("existing").bytes, REMOTE); }
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_delete_versus_local_edit_is_durable_and_does_not_block_unrelated_work() {
    pending_conflict_survives_restart(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_sides_edited_is_durable_and_does_not_block_unrelated_work() {
    pending_conflict_survives_restart(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_child_scope_keeps_new_unrelated_root_files_visible_in_the_real_mount() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    cloud.move_to("existing", "existing.bin", "folder");
    let engine = open(&temp.path().join("state"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine).await;
    activate(&engine, &mount).await;
    browse(&engine, "folder", false).await;
    assert_eq!(read(mount.join("Folder/existing.bin")).await, ORIGINAL);
    cloud.remove("existing", false);
    let held = browse(&engine, "folder", false).await;
    assert!(matches!(&listing(&held, "folder").state, Discovery::Failed(reason) if !reason.is_empty()));
    cloud.add("unrelated", "unrelated.bin");
    let root = browse(&engine, "root", false).await;
    assert!(ids(&root, "root").iter().any(|id| id == "unrelated"));
    assert_eq!(read(mount.join("unrelated.bin")).await, ORIGINAL);
    assert_eq!(read(mount.join("safe.bin")).await, ORIGINAL);
    assert_eq!(read(mount.join("Folder/existing.bin")).await, ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmed_deletion_cleans_the_actually_cached_older_revision_without_a_recovery_copy() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let mount = temp.path().join("drive");
    let cloud = Cloud::new();
    let engine = open(&database, &cloud);
    connect(&engine).await;
    activate(&engine, &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    let cached = engine.command(Command::Snapshot).await.unwrap();
    assert!(cached.accounts[0].cached_entries.iter().any(|entry| entry.id == "existing" && entry.content_revision.as_deref() == Some("checksum-original")));
    cloud.edit("existing", REMOTE);
    let observed = browse(&engine, "root", false).await;
    assert_ne!(listing(&observed, "root").entries.iter().find(|entry| entry.id == "existing").unwrap().content_revision.as_deref(), Some("checksum-original"));
    // Do not open revision B. Revision A is the only actual cached content.
    assert!(observed.accounts[0].cached_entries.iter().any(|entry| entry.id == "existing" && entry.content_revision.as_deref() == Some("checksum-original")));
    assert!(!observed.accounts[0].cached_entries.iter().any(|entry| entry.id == "existing" && entry.content_revision.as_deref() != Some("checksum-original")));
    cloud.remove("existing", true);
    let deleted = browse(&engine, "root", false).await;
    assert!(!ids(&deleted, "root").iter().any(|id| id == "existing"));
    assert!(!deleted.accounts[0].cached_entries.iter().any(|entry| entry.id == "existing"));
    assert!(!tokio::fs::try_exists(mount.join("existing.bin")).await.unwrap());
    assert_eq!(read(mount.join("safe.bin")).await, ORIGINAL);
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert!(!retained.accounts[0].cached_entries.iter().any(|entry| entry.id == "existing"));
    assert!(!ids(&retained, "root").iter().any(|id| id == "existing"));
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incomplete_child_scope_holds_its_pending_upload_while_unrelated_root_upload_completes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let mount = temp.path().join("drive");
    let cloud = Cloud::new();
    let engine = open(&database, &cloud);
    connect(&engine).await;
    activate(&engine, &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    assert_eq!(read(mount.join("safe.bin")).await, ORIGINAL);
    cloud.0.lock().unwrap().uploads_unavailable = true;
    save(mount.join("existing.bin"), LOCAL).await;
    save(mount.join("safe.bin"), LOCAL).await;
    // The destination has never been enumerated. A metadata-only remote move
    // retains the content checksum while moving the pending item's scope.
    cloud.move_to("existing", "existing.bin", "folder");
    browse(&engine, "root", false).await;
    cloud.0.lock().unwrap().incomplete = true;
    let incomplete = browse(&engine, "folder", false).await;
    assert_eq!(listing(&incomplete, "folder").state, Discovery::Partial);
    assert!(listing(&incomplete, "folder").incomplete);
    assert!(incomplete.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.parent_id == "folder" && upload.state != UploadState::Uploaded));
    cloud.move_to("folder", "Renamed Folder", "root");
    let renamed = browse(&engine, "root", false).await;
    assert_eq!(listing(&renamed, "root").entries.iter().find(|entry| entry.id == "folder").unwrap().name, "Renamed Folder");
    assert!(listing(&renamed, "folder").incomplete);
    assert!(renamed.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state != UploadState::Uploaded));
    cloud.0.lock().unwrap().uploads_unavailable = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let progressed = wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "safe" && upload.state == UploadState::Uploaded)).await;
    assert_eq!(cloud.item("safe").bytes, LOCAL);
    assert_eq!(cloud.item("existing").bytes, ORIGINAL);
    assert!(progressed.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state != UploadState::Uploaded));
    assert!(!progressed.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing"));
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert!(listing(&retained, "folder").incomplete);
    assert!(retained.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.parent_id == "folder" && upload.state != UploadState::Uploaded));
    engine.resume_mounts().await.unwrap();
    mounted(&engine).await;
    cloud.0.lock().unwrap().uploads_unavailable = true;
    cloud.0.lock().unwrap().incomplete = false;
    let recovered = browse(&engine, "folder", false).await;
    assert_eq!(listing(&recovered, "folder").state, Discovery::Complete);
    assert!(!listing(&recovered, "folder").incomplete);
    assert_eq!(read(mount.join("Renamed Folder/existing.bin")).await, LOCAL);
    assert_eq!(read(mount.join("safe.bin")).await, LOCAL);
    assert_eq!(cloud.item("existing").bytes, ORIGINAL);
    cloud.0.lock().unwrap().uploads_unavailable = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state == UploadState::Uploaded)).await;
    assert_eq!(cloud.item("existing").bytes, LOCAL);
    assert_eq!(cloud.item("existing").metadata.entry.parents, ["folder"]);
    assert!(engine.shutdown().await);
}
