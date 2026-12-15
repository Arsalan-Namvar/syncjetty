mod support;
#[path = "support/discovery.rs"]
mod fixture;
use fixture::*;
use syncjetty::*;

fn insert(cloud: &Cloud, id: &str, name: &str, parent: &str, folder: bool, access: Option<EntryAccess>) {
    let mut entry = entry(id, name, parent, folder);
    entry.access = access.clone();
    cloud.0.lock().unwrap().items.insert(id.into(), Item {
        metadata: RemoteFile { entry, revision: "etag-1".into(), can_edit: access.as_ref().is_none_or(|a| a.can_edit), can_add_children: access.as_ref().is_none_or(|a| a.can_add_children) },
        bytes: if folder { vec![] } else { ORIGINAL.to_vec() },
    });
}

#[tokio::test]
async fn real_former_root_names_and_other_owned_my_drive_items_retain_identity_and_capabilities() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let cloud = Cloud::new();
    let other_owned = EntryAccess { shared_with_me: true, owners: vec!["Other owner".into()], can_edit: false, can_add_children: false };
    insert(&cloud, "ordinary-drives", "Shared Drives", "root", true, None);
    insert(&cloud, "ordinary-shared", "Shared with you", "root", true, Some(other_owned.clone()));
    insert(&cloud, "other-owned", "other-owned.bin", "ordinary-shared", false, Some(other_owned));
    insert(&cloud, "shared-by-me", "shared-by-me.bin", "ordinary-drives", false, Some(EntryAccess { shared_with_me: false, owners: vec!["Alice".into()], can_edit: true, can_add_children: false }));
    let engine = open(&database, &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let root = browse(&engine, "root", false).await;
    for (id, name) in [("ordinary-drives", "Shared Drives"), ("ordinary-shared", "Shared with you")] {
        let folder = listing(&root, "root").entries.iter().find(|e| e.id == id).unwrap();
        assert_eq!(folder.name, name);
        assert_eq!(folder.parents, ["root"]);
        assert!(root.search_filenames(name).entries.iter().any(|entry| entry.entry_id == id && entry.can_pin));
    }
    browse(&engine, "ordinary-drives", false).await;
    let discovered = browse(&engine, "ordinary-shared", false).await;
    assert_eq!(ids(&discovered, "ordinary-shared"), ["other-owned"]);
    assert_eq!(ids(&discovered, "ordinary-drives"), ["shared-by-me"]);
    let found = discovered.search_filenames("other-owned");
    assert_eq!(found.entries[0].location, "My Drive/Shared with you");
    assert!(found.entries[0].status.contains("Read-only"));
    assert!(found.entries[0].can_pin);
    assert!(discovered.accounts[0].downloads.is_empty());
    if fuse_enabled() {
        mounted(&engine).await;
        assert_eq!(read(temp.path().join("mount/Shared Drives/shared-by-me.bin")).await, ORIGINAL);
        assert_eq!(read(temp.path().join("mount/Shared with you/other-owned.bin")).await, ORIGINAL);
        let denied = temp.path().join("mount/Shared with you/other-owned.bin");
        tokio::task::spawn_blocking(move || {
            assert_eq!(std::fs::OpenOptions::new().write(true).open(denied).unwrap_err().raw_os_error(), Some(libc::EACCES));
        }).await.unwrap();
    }
    assert!(engine.shutdown().await);
    drop(engine);
    let restarted = open(&database, &cloud);
    let snapshot = restarted.command(Command::Snapshot).await.unwrap();
    assert_eq!(snapshot.search_filenames("shared-by-me").entries[0].location, "My Drive/Shared Drives");
    assert_eq!(snapshot.search_filenames("other-owned").entries[0].entry_id, "other-owned");
    assert_eq!(cloud.item("other-owned").metadata.entry.access.as_ref().unwrap().owners, ["Other owner"]);
    assert_eq!(cloud.item("shared-by-me").metadata.entry.access.as_ref().unwrap().owners, ["Alice"]);
    assert!(restarted.shutdown().await);
}

#[tokio::test]
async fn inspected_ancestors_and_external_changes_never_become_searchable_roots_or_actions() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    insert(&cloud, "external-root", "External accessible folder", "", true, None);
    insert(&cloud, "external-folder", "External nested folder", "external-root", true, None);
    insert(&cloud, "undiscovered", "Unlisted internal ancestor", "root", true, None);
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, "root", false).await;
    cloud.add("outside-file", "External secret.bin");
    cloud.move_to("outside-file", "External secret.bin", "external-folder");
    // The ancestry evidence is inspected on the change path, not enumerated.
    cloud.add("inside-file", "Unlisted descendant.bin");
    cloud.move_to("inside-file", "Unlisted descendant.bin", "undiscovered");
    let snapshot = browse(&engine, "root", false).await;
    assert!(snapshot.search_filenames("External").entries.is_empty());
    assert!(snapshot.search_filenames("Unlisted descendant").entries.is_empty());
    assert!(!snapshot.accounts[0].listings.iter().any(|l| l.folder_id.starts_with("external")));
    for id in ["external-root", "external-folder", "outside-file"] {
        assert!(engine.command(Command::Browse { account_id: "alice".into(), folder_id: id.into(), more: false }).await.is_err());
        for command in [Command::Open { account_id: "alice".into(), entry_id: id.into() }, Command::Reveal { account_id: "alice".into(), entry_id: id.into() }, Command::PinFile { account_id: "alice".into(), entry_id: id.into(), pinned: true }] {
            if engine.command(command).await.is_ok() {
                let failed = wait_for(&engine, |snapshot| snapshot.notice.as_ref().is_some_and(|notice| notice.contains("failed") && notice.contains(id))).await;
                assert!(failed.notice.unwrap().contains(id));
            }
        }
    }
    assert_eq!(cloud.item("outside-file").bytes, ORIGINAL);
    assert_eq!(cloud.item("outside-file").metadata.entry.parents, ["external-folder"]);
    assert!(cloud.0.lock().unwrap().mutations.is_empty());
    assert!(cloud.0.lock().unwrap().downloaded_ids.is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn unresolved_or_external_placement_withholds_actions_without_remote_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    browse(&engine, "root", false).await;
    cloud.move_to("existing", "existing.bin", "missing-ancestor");
    let unknown = browse(&engine, "root", false).await;
    let found = unknown.search_filenames("existing");
    assert_eq!(found.entries[0].entry_id, "existing");
    assert!(!found.entries[0].can_open && !found.entries[0].can_reveal && !found.entries[0].can_pin);
    assert!(found.entries[0].status.contains("Incomplete My Drive scope check"), "{}", found.entries[0].status);
    insert(&cloud, "external", "External", "", true, None);
    cloud.move_to("existing", "existing.bin", "external");
    let external = browse(&engine, "root", false).await;
    assert!(external.search_filenames("existing").entries.is_empty());
    assert_eq!(cloud.item("existing").bytes, ORIGINAL);
    assert_eq!(cloud.item("existing").metadata.entry.parents, ["external"]);
    assert!(cloud.0.lock().unwrap().mutations.is_empty());
    assert!(cloud.0.lock().unwrap().downloaded_ids.is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locally_created_conflict_recovers_when_parent_ancestry_returns() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state"), &cloud);
    let mount = temp.path().join("mount");
    std::fs::create_dir(&mount).unwrap();
    connect(&engine).await;
    activate(&engine, &mount).await;
    browse(&engine, "folder", false).await;
    let path = mount.join("Folder/created.bin");
    tokio::task::spawn_blocking({ let path = path.clone(); move || {
        let mut file = std::fs::File::create(path).unwrap();
        use std::io::Write;
        file.write_all(ORIGINAL).unwrap();
        file.sync_all().unwrap();
    }}).await.unwrap();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let uploaded = wait_for(&engine, |s| s.accounts[0].uploads.iter().any(|u| u.entry.name == "created.bin" && u.state == UploadState::Uploaded)).await;
    let upload = uploaded.accounts[0].uploads.iter().find(|u| u.entry.name == "created.bin").unwrap();
    let local_id = upload.entry_id.clone();
    let remote_id = upload.remote_id.clone().unwrap();
    assert_ne!(local_id, remote_id);
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(path.clone(), LOCAL).await;
    cloud.move_to(&remote_id, "created.bin", "missing-ancestor");
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    browse(&engine, "root", false).await;
    assert!(engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: local_id.clone() }).await.is_err());
    assert_eq!(read(path.clone()).await, LOCAL);
    cloud.move_to(&remote_id, "created.bin", "folder");
    cloud.edit(&remote_id, REMOTE);
    browse(&engine, "folder", false).await;
    engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: local_id.clone() }).await.expect("verified placement must clear the aliased hold");
    assert_eq!(read(path.clone()).await, LOCAL);
    assert_eq!(cloud.item(&remote_id).bytes, REMOTE);

    // Recovery of an ancestor alone need not emit another event for the file.
    cloud.move_to(&remote_id, "created.bin", "returning-parent");
    browse(&engine, "folder", false).await;
    assert!(engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: local_id.clone() }).await.is_err());
    cloud.add("returning-parent", "Returned parent");
    cloud.0.lock().unwrap().items.get_mut("returning-parent").unwrap().metadata.entry = entry("returning-parent", "Returned parent", "root", true);
    let recovered = browse(&engine, "folder", false).await;
    assert!(!recovered.accounts[0].discovery_holds.contains_key(&local_id));
    assert!(!recovered.accounts[0].discovery_holds.contains_key(&remote_id));
    browse(&engine, "root", false).await;
    browse(&engine, "returning-parent", false).await;
    engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: local_id.clone() }).await.expect("idle replay must recheck recovered ancestry");
    let review = engine.command(Command::Snapshot).await.unwrap().accounts[0].conflicts.iter().find(|c| c.entry_id == local_id).unwrap().review.clone().unwrap();
    assert_eq!(review.remote.entry.parents, ["returning-parent"]);
    assert_eq!(read(path).await, LOCAL);
    assert_eq!(cloud.item(&remote_id).bytes, REMOTE);
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn externally_scoped_initial_payload_is_rejected_without_downloads_or_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    insert(&cloud, "external", "External payload.bin", "outside-root", false, None);
    let injected = cloud.item("external").metadata.entry;
    cloud.0.lock().unwrap().injected_entries.push(injected);
    let engine = open(&temp.path().join("state"), &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    let snapshot = browse(&engine, "root", false).await;
    assert!(snapshot.search_filenames("External payload").entries.is_empty());
    assert!(matches!(listing(&snapshot, "root").state, Discovery::Failed(_)));
    assert!(snapshot.accounts[0].downloads.is_empty());
    assert!(cloud.0.lock().unwrap().mutations.is_empty());
    assert!(cloud.0.lock().unwrap().downloaded_ids.is_empty());
    assert_eq!(cloud.item("external").bytes, ORIGINAL);
    assert_eq!(cloud.item("external").metadata.entry.parents, ["outside-root"]);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_save_survives_unknown_then_external_placement_and_restart_without_external_writes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let mount = temp.path().join("mount");
    std::fs::create_dir(&mount).unwrap();
    let cloud = Cloud::new();
    let engine = open(&database, &cloud);
    connect(&engine).await;
    activate(&engine, &mount).await;
    let path = mount.join("existing.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(path.clone(), LOCAL).await;
    assert_eq!(read(path.clone()).await, LOCAL);
    cloud.move_to("existing", "existing.bin", "missing-ancestor");
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    let unknown = browse(&engine, "root", false).await;
    assert!(unknown.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state != UploadState::Uploaded));
    assert!(unknown.accounts[0].discovery_holds.contains_key("existing"));
    assert_eq!(read(path.clone()).await, LOCAL);
    insert(&cloud, "external-parent", "External parent", "", true, None);
    cloud.move_to("existing", "existing.bin", "external-parent");
    let outside = browse(&engine, "root", false).await;
    assert!(outside.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing"));
    let found = outside.search_filenames("existing");
    assert!(!found.entries[0].can_open && !found.entries[0].can_reveal && !found.entries[0].can_pin);
    assert_eq!(read(path.clone()).await, LOCAL);
    assert!(cloud.0.lock().unwrap().mutations.is_empty());
    assert_eq!(cloud.item("existing").bytes, ORIGINAL);
    assert_eq!(cloud.item("existing").metadata.entry.parents, ["external-parent"]);
    assert!(engine.shutdown().await);
    drop(engine);
    let restarted = open(&database, &cloud);
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted).await;
    let durable = restarted.command(Command::Snapshot).await.unwrap();
    assert!(durable.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state != UploadState::Uploaded));
    assert!(durable.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing"));
    assert_eq!(read(path).await, LOCAL);
    assert!(cloud.0.lock().unwrap().mutations.is_empty());
    assert!(restarted.shutdown().await);
}
