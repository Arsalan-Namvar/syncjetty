#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_suspends_background_work_but_explicit_check_browse_and_mounted_open_still_work() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    pause(&engine, "alice", true).await;
    save(mount.join("file.bin"), SAVED).await;
    let before = cloud.effects("alice");
    engine.command(Command::PinFile { account_id: "alice".into(), entry_id: "pin".into(), pinned: true }).await.unwrap();
    background_window().await;
    let after = cloud.effects("alice");
    assert_eq!(after.checks, before.checks, "Pause must stop automatic metadata checks");
    assert_eq!(after.uploads, before.uploads, "Pause must retain pending saves");
    assert_eq!(after.downloads, before.downloads, "Pause must suspend pin downloads");
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot, "alice").uploads.iter().any(|u| u.entry_id == "file" && u.state != UploadState::Uploaded));

    let before_check = cloud.effects("alice");
    let checked = check(&engine, "alice").await;
    assert!(account(&checked, "alice").paused);
    assert!(account(&checked, "alice").last_successful_check.is_some());
    assert!(cloud.effects("alice").checks > before_check.checks);
    assert_eq!(cloud.effects("alice").uploads, before_check.uploads);
    assert_eq!(cloud.effects("alice").downloads, before_check.downloads);
    let before_browse = cloud.effects("alice");
    cloud.replace("alice", "cold", REMOTE);
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    settled(&engine).await;
    assert!(cloud.effects("alice").checks > before_browse.checks, "Explicit Browse must perform metadata discovery while paused");
    let before_open = cloud.effects("alice");
    assert_eq!(read(mount.join("cold.bin")).await.unwrap(), REMOTE);
    assert_eq!(cloud.effects("alice").downloads, before_open.downloads + 1);
    assert_eq!(cloud.effects("alice").uploads, before_open.uploads);
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);

    pause(&engine, "alice", false).await;
    wait(&engine, |s| account(s, "alice").uploads.iter().any(|u| u.entry_id == "file" && u.state == UploadState::Uploaded)
        && account(s, "alice").downloads.iter().any(|d| d.entry_id == "pin" && matches!(d.state, ContentState::Cached { .. }))).await;
    assert_eq!(cloud.bytes("alice", "file"), SAVED);
    assert_eq!(read(mount.join("pin.bin")).await.unwrap(), ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_upload_resumes_before_unrelated_metadata_check_finishes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    pause(&engine, "alice", true).await;
    save(mount.join("file.bin"), SAVED).await;
    let gate = cloud.gate_next_check();
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: false }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(8), gate.entered.notified()).await.unwrap();
    let uploaded = cloud.bytes("alice", "file");
    gate.release.notify_one();
    settled(&engine).await;
    assert!(engine.shutdown().await);
    assert_eq!(uploaded, SAVED, "A slow account check must not starve a revalidated pending save");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_offline_blocks_all_provider_effects_and_cached_edits_survive_restart_independently_of_pause() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    offline(&engine, "alice", true).await;
    pause(&engine, "alice", true).await;
    let before = cloud.effects("alice");
    save(mount.join("file.bin"), SAVED).await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), SAVED);
    let error = read(mount.join("cold.bin")).await.unwrap_err();
    assert!(matches!(error.raw_os_error(), Some(libc::ENETDOWN | libc::EHOSTUNREACH | libc::EIO)));
    let error = engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap_err().to_string().to_lowercase();
    assert!(error.contains("offline") && (error.contains("online") || error.contains("turn")), "actionable offline error: {error}");
    let error = engine.command(Command::Connect { reconnect: Some("alice".into()) }).await.unwrap_err().to_string().to_lowercase();
    assert!(error.contains("offline"), "reconnect explains offline restriction: {error}");
    let _ = engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await;
    settled(&engine).await;
    engine.command(Command::PinFile { account_id: "alice".into(), entry_id: "pin".into(), pinned: true }).await.unwrap();
    pause(&engine, "alice", false).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot, "alice").work_offline, "Resume must not turn networking on");
    assert!(!account(&snapshot, "alice").paused);
    background_window().await;
    assert_eq!(cloud.effects("alice"), before, "Offline must prevent every provider entry point, including authorization");
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    assert!(engine.shutdown().await);
    drop(engine);

    let restarted = open(&database, &cloud);
    let restored = restarted.command(Command::Snapshot).await.unwrap();
    assert!(account(&restored, "alice").work_offline);
    assert!(account(&restored, "alice").uploads.iter().any(|u| u.entry_id == "file" && u.state != UploadState::Uploaded));
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), SAVED);
    assert!(read(mount.join("cold.bin")).await.is_err());
    assert_eq!(cloud.effects("alice"), before);
    pause(&restarted, "alice", true).await;
    offline(&restarted, "alice", false).await;
    assert!(account(&restarted.command(Command::Snapshot).await.unwrap(), "alice").paused, "Online must not resume Pause");
    let online_paused = cloud.effects("alice");
    background_window().await;
    assert_eq!(cloud.effects("alice"), online_paused);
    pause(&restarted, "alice", false).await;
    wait(&restarted, |s| account(s, "alice").uploads.iter().any(|u| u.entry_id == "file" && u.state == UploadState::Uploaded)).await;
    assert_eq!(cloud.bytes("alice", "file"), SAVED);
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_reconciles_current_remote_contents_and_retains_conflicts_across_restart() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    pause(&engine, "alice", true).await;
    save(mount.join("file.bin"), SAVED).await;
    cloud.replace("alice", "file", REMOTE);
    let before = cloud.effects("alice");
    pause(&engine, "alice", false).await;
    let held = wait(&engine, |s| account(s, "alice").conflicts.iter().any(|c| c.entry_id == "file")).await;
    assert!(cloud.effects("alice").checks > before.checks);
    assert_eq!(cloud.effects("alice").uploads, before.uploads, "Reconcile must discover conflict before uploading stale local work");
    assert!(account(&held, "alice").uploads.iter().any(|u| u.entry_id == "file" && u.state != UploadState::Uploaded));
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), SAVED);
    assert_eq!(cloud.bytes("alice", "file"), REMOTE);
    pause(&engine, "alice", true).await;
    assert!(engine.shutdown().await);
    drop(engine);
    let before_restart = cloud.effects("alice");
    let restarted = open(&database, &cloud);
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    let restored = restarted.command(Command::Snapshot).await.unwrap();
    assert!(account(&restored, "alice").conflicts.iter().any(|c| c.entry_id == "file"));
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), SAVED);
    background_window().await;
    assert_eq!(cloud.effects("alice"), before_restart, "Paused restart/mount must not inspect or fetch in the background");
    check(&restarted, "alice").await;
    assert_eq!(cloud.bytes("alice", "file"), REMOTE);
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_and_expired_authorization_checks_preserve_last_success_and_explain_recovery() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &temp.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    let successful = check(&engine, "alice").await;
    let last = account(&successful, "alice").last_successful_check;
    assert!(last.is_some());
    // Cross the timestamp resolution so falsely recording a failed check is observable.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    for (failure, recovery) in [(ProviderError::Unavailable, "online"), (ProviderError::Unauthorized, "reconnect")] {
        cloud.fail("alice", Some(failure));
        let _ = engine.command(Command::SyncNow { account_id: "alice".into() }).await;
        let failed = wait(&engine, |s| !account(s, "alice").checking && account(s, "alice").check_error.is_some()).await;
        let account = account(&failed, "alice");
        assert_eq!(account.last_successful_check, last);
        assert!(account.check_error.as_ref().unwrap().to_lowercase().contains(recovery), "check failure must explain recovery: {:?}", account.check_error);
        if recovery == "reconnect" { assert!(account.needs_reconnect); }
        cloud.fail("alice", None);
    }
    cloud.next_identity("alice");
    engine.command(Command::Connect { reconnect: Some("alice".into()) }).await.unwrap();
    wait(&engine, |s| !s.authorizing && !account(s, "alice").needs_reconnect).await;
    let recovered = check(&engine, "alice").await;
    assert!(account(&recovered, "alice").check_error.is_none());
    assert!(account(&recovered, "alice").last_successful_check.is_some());
    assert!(account(&recovered, "alice").paused);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identical_remote_ids_do_not_share_pause_offline_cache_uploads_or_check_status() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    cloud.replace("bob", "file", b"Bob's distinct file contents");
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    connect(&engine, "alice", &alice).await;
    connect(&engine, "bob", &bob).await;
    assert_eq!(read(alice.join("file.bin")).await.unwrap(), ORIGINAL);
    assert_eq!(read(bob.join("file.bin")).await.unwrap(), b"Bob's distinct file contents");
    pause(&engine, "alice", true).await;
    offline(&engine, "alice", true).await;
    let before = cloud.effects("alice");
    save(alice.join("file.bin"), SAVED).await;
    save(bob.join("file.bin"), b"Bob saved independently").await;
    wait(&engine, |s| account(s, "bob").uploads.iter().any(|u| u.entry_id == "file" && u.state == UploadState::Uploaded)).await;
    let bob_before = cloud.effects("bob");
    check(&engine, "bob").await;
    assert!(cloud.effects("bob").checks > bob_before.checks);
    assert_eq!(cloud.effects("alice"), before);
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    assert_eq!(cloud.bytes("bob", "file"), b"Bob saved independently");
    assert_eq!(read(alice.join("file.bin")).await.unwrap(), SAVED);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot, "alice").paused && account(&snapshot, "alice").work_offline);
    assert!(!account(&snapshot, "bob").paused && !account(&snapshot, "bob").work_offline);
    assert!(account(&snapshot, "bob").last_successful_check.is_some());
    offline(&engine, "alice", false).await;
    pause(&engine, "alice", false).await;
    wait(&engine, |s| account(s, "alice").uploads.iter().any(|u| u.entry_id == "file" && u.state == UploadState::Uploaded)).await;
    assert_eq!(cloud.bytes("alice", "file"), SAVED);
    assert_eq!(cloud.bytes("bob", "file"), b"Bob saved independently");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_allows_in_flight_metadata_to_finish_but_gates_the_next_provider_boundary() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    let gate = cloud.gate_next_check();
    tokio::time::timeout(std::time::Duration::from_secs(8), gate.entered.notified()).await.expect("automatic metadata request must reach provider");
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    let admitted = cloud.effects("alice");
    gate.release.notify_one();
    settled(&engine).await;
    background_window().await;
    assert_eq!(cloud.effects("alice"), admitted, "In-flight completion must not admit subsequent background provider calls after Pause");
    // A user check requested during an interrupted automatic cycle is retained.
    pause(&engine, "alice", false).await;
    let gate = cloud.gate_next_check();
    tokio::time::timeout(std::time::Duration::from_secs(8), gate.entered.notified()).await.unwrap();
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let before_explicit = cloud.effects("alice");
    gate.release.notify_one();
    let checked = settled(&engine).await;
    assert!(account(&checked, "alice").check_error.is_none(), "Explicit check must survive Pause interrupting background discovery");
    assert!(cloud.effects("alice").checks > before_explicit.checks);
    assert_eq!(read(mount.join("cold.bin")).await.unwrap(), ORIGINAL);
    assert_eq!(cloud.effects("alice").downloads, admitted.downloads + 1, "Pause must still allow explicit open after an interrupted background cycle");
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn policy_changes_settle_queued_checks_without_network_effects() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &temp.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    let before = cloud.effects("alice");
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: false }).await.unwrap();
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    let cancelled = settled(&engine).await;
    assert!(!account(&cancelled, "alice").checking);
    assert!(account(&cancelled, "alice").paused);
    offline(&engine, "alice", true).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: false }).await.unwrap();
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    let cancelled = settled(&engine).await;
    assert!(!account(&cancelled, "alice").checking);
    assert!(account(&cancelled, "alice").work_offline);
    assert_eq!(cloud.effects("alice"), before);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_replay_recovers_automatically_without_another_control() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &temp.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    cloud.fail_next_changes();
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    let failed = settled(&engine).await;
    let listing = account(&failed, "alice").listings.iter().find(|listing| listing.folder_id == "root").unwrap();
    assert!(matches!(listing.state, Discovery::Failed(_)) && listing.replay_pending);
    cloud.fail_next_changes();
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: false }).await.unwrap();
    wait(&engine, |s| !account(s, "alice").checking && account(s, "alice").check_error.is_some()).await;
    cloud.replace("alice", "cold", REMOTE);
    wait(&engine, |s| account(s, "alice").last_successful_check.is_some() && account(s, "alice").check_error.is_none()).await;
    assert_eq!(read(temp.path().join("drive/cold.bin")).await.unwrap(), REMOTE);
    assert!(engine.shutdown().await);
}
