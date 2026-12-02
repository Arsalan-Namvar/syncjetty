mod support;
#[path = "support/discovery.rs"]
mod discovery;
#[path = "support/account_controls.rs"]
mod accounts;
use syncjetty::*;

#[tokio::test]
async fn cross_account_cloud_only_names_keep_account_identity_without_provider_or_content_work() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = accounts::Cloud::new();
    let engine = accounts::open(&temp.path().join("state"), &cloud);
    for id in ["alice", "bob"] {
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        accounts::settled(&engine).await;
        engine.command(Command::Activate { account_id: id.into(), mount_path: temp.path().join(id), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
        engine.command(Command::SetPaused { account_id: id.into(), paused: true }).await.unwrap();
        engine.command(Command::Browse { account_id: id.into(), folder_id: "root".into(), more: false }).await.unwrap();
        accounts::settled(&engine).await;
        engine.command(Command::SetOffline { account_id: id.into(), offline: true }).await.unwrap();
    }
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    let before = [cloud.effects("alice"), cloud.effects("bob")];
    let results = snapshot.search_filenames("FILE.BIN");
    assert_eq!(results.entries.iter().map(|r| (r.account_id.as_str(), r.entry_id.as_str())).collect::<Vec<_>>(), [("alice", "file"), ("bob", "file")]);
    for result in &results.entries {
        assert_eq!(result.account_email, format!("{}@example.test", result.account_id));
        assert_eq!(result.location, "My Drive");
        assert!(result.status.contains("Cloud-only"));
        assert!(result.status.contains("offline"));
        assert!(result.can_pin);
    }
    assert!(results.accounts.iter().all(|account| account.status.contains("not a complete cloud inventory") && account.status.contains("last-known")));
    assert!(snapshot.search_filenames("").entries.is_empty());
    assert_eq!([cloud.effects("alice"), cloud.effects("bob")], before);
    assert_eq!(before[0].downloads + before[1].downloads, 0);
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn rename_and_confirmed_removal_refresh_search_durably_but_uncertain_access_stays_explained() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let cloud = discovery::Cloud::new();
    let engine = discovery::open(&database, &cloud);
    discovery::connect_metadata(&engine, &temp.path().join("mount")).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    let initial = discovery::browse(&engine, "root", false).await;
    assert_eq!(initial.search_filenames("existing").entries[0].entry_id, "existing");
    cloud.move_to("existing", "renamed.bin", "root");
    let updated = discovery::browse(&engine, "root", false).await;
    assert!(updated.search_filenames("existing").entries.is_empty());
    assert_eq!(updated.search_filenames("renamed").entries[0].entry_id, "existing");
    cloud.remove("existing", true);
    let removed = discovery::browse(&engine, "root", false).await;
    assert!(removed.search_filenames("renamed").entries.is_empty());
    cloud.remove("safe", false);
    let uncertain = discovery::browse(&engine, "root", false).await;
    let results = uncertain.search_filenames("safe");
    assert_eq!(results.entries[0].entry_id, "safe");
    assert!(!results.entries[0].can_open && !results.entries[0].can_pin);
    assert!(results.entries[0].status.contains("uncertain"));
    assert!(results.accounts[0].status.contains("incomplete/failed"));
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = discovery::open(&database, &cloud);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert!(retained.search_filenames("renamed").entries.is_empty());
    assert_eq!(retained.search_filenames("safe").entries[0].entry_id, "safe");
    assert!(!retained.search_filenames("safe").entries[0].can_pin);
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn partial_inventory_and_native_shared_read_only_entries_have_honest_actions_and_locations() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = discovery::Cloud::new();
    {
        let mut state = cloud.0.lock().unwrap();
        let item = state.items.get_mut("folder").unwrap();
        item.metadata.entry.access = Some(EntryAccess { shared_with_me: true, owners: vec!["owner@example.test".into()], can_edit: false, can_add_children: false });
        item.metadata.entry.name = "Shared plans".into();
        let native = state.items.get_mut("existing").unwrap();
        native.metadata.entry.name = "Team plan".into();
        native.metadata.entry.mime_type = "application/vnd.google-apps.document".into();
        native.metadata.entry.access = Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: false, can_add_children: false });
        state.items.get_mut("safe").unwrap().metadata.entry.access = Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: false, can_add_children: false });
    }
    cloud.move_to("safe", "Team plan.bin", "folder");
    let engine = discovery::open(&temp.path().join("state"), &cloud);
    discovery::connect_metadata(&engine, &temp.path().join("mount")).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    discovery::browse(&engine, "root", false).await;
    discovery::browse(&engine, SHARED_FOLDER_ID, false).await;
    let snapshot = discovery::browse(&engine, "folder", false).await;
    let results = snapshot.search_filenames("plan");
    let native = results.entries.iter().find(|r| r.entry_id == "existing").unwrap();
    assert!(native.kind.contains("Google Docs"));
    assert!(native.status.contains("Browser-only") && native.status.contains("Read-only"));
    assert!(!native.can_pin);
    let shared = results.entries.iter().find(|r| r.entry_id == "safe").unwrap();
    assert!(shared.location.contains("Shared plans"));
    assert!(shared.can_pin);
    assert!(shared.status.contains("Read-only"));
    cloud.add("partial-folder", "Partial folder");
    cloud.0.lock().unwrap().items.get_mut("partial-folder").unwrap().metadata.entry.mime_type = "application/vnd.google-apps.folder".into();
    discovery::browse(&engine, "root", false).await;
    cloud.add("partial", "partial-plan.bin");
    cloud.move_to("partial", "partial-plan.bin", "partial-folder");
    cloud.0.lock().unwrap().incomplete = true;
    let incomplete = discovery::browse(&engine, "partial-folder", false).await;
    let results = incomplete.search_filenames("partial-plan");
    assert_eq!(results.entries[0].entry_id, "partial");
    assert!(!results.entries[0].can_open && !results.entries[0].can_pin);
    assert!(results.accounts[0].status.contains("incomplete/failed"));
    cloud.0.lock().unwrap().changes_error = Some(ProviderError::Unavailable);
    let failed = discovery::browse(&engine, "root", false).await;
    assert!(failed.search_filenames("plan").accounts[0].status.contains("Metadata unavailable"));
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn same_name_distinct_remote_identities_are_not_collapsed_or_opened_through_ambiguous_paths() {
    let temp = tempfile::tempdir().unwrap();
    let cloud = discovery::Cloud::new();
    cloud.add("first", "Same name.bin");
    cloud.add("second", "Same name.bin");
    let engine = discovery::open(&temp.path().join("state"), &cloud);
    discovery::connect_metadata(&engine, &temp.path().join("mount")).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    let snapshot = discovery::browse(&engine, "root", false).await;
    let results = snapshot.search_filenames("same name");
    assert_eq!(results.entries.iter().map(|r| r.entry_id.as_str()).collect::<Vec<_>>(), ["first", "second"]);
    assert!(results.entries.iter().all(|r| !r.can_open && !r.can_reveal && !r.can_pin && r.status.contains("duplicate")));
    assert!(engine.shutdown().await);
}
