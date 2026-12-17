#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;
use std::{path::PathBuf, time::Duration};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Requires mount capability in an isolated user/mount namespace"]
async fn unrelated_mount_over_account_location_is_not_unmounted_by_controls() {
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    let mount = root.path().join("drive");
    connect(&engine, "alice", &mount).await;
    pause(&engine, "alice", true).await;
    let unrelated = root.path().join("unrelated");
    std::fs::create_dir(&unrelated).unwrap();
    std::fs::write(unrelated.join("sentinel"), b"unrelated mounted bytes").unwrap();
    let source = std::ffi::CString::new(unrelated.as_os_str().as_encoded_bytes()).unwrap();
    let target = std::ffi::CString::new(mount.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mount(source.as_ptr(), target.as_ptr(), std::ptr::null(), libc::MS_BIND, std::ptr::null()) }, 0, "isolated bind mount: {}", std::io::Error::last_os_error());
    engine.command(Command::Unmount { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |s| s.notice.as_deref().is_some_and(|notice| notice.contains("refusing to remove unrelated storage"))).await;
    assert_eq!(std::fs::read(mount.join("sentinel")).unwrap(), b"unrelated mounted bytes");
    assert!(engine.command(Command::Quit).await.is_err());
    assert_eq!(std::fs::read(mount.join("sentinel")).unwrap(), b"unrelated mounted bytes");
    assert_eq!(unsafe { libc::umount(target.as_ptr()) }, 0);
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_unmount_recovers_retained_work_with_and_without_snapshot_reconciliation() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    let mount = root.path().join("alice");
    connect(&engine, "alice", &mount).await;
    connect(&engine, "bob", &root.path().join("bob")).await;
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    pause(&engine, "bob", true).await;
    offline(&engine, "bob", true).await;
    engine.command(Command::PinFile { account_id: "alice".into(), entry_id: "pin".into(), pinned: true }).await.unwrap();
    wait(&engine, |s| account(s, "alice").pins.iter().any(|p| p.entry_id == "pin" && matches!(p.state, PinState::Available { .. }))).await;
    pause(&engine, "alice", true).await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    assert_eq!(read(mount.join("cold.bin")).await.unwrap(), ORIGINAL);
    save(mount.join("file.bin"), SAVED).await;
    save(mount.join("cold.bin"), b"separate pending upload\0\xff").await;
    cloud.replace("alice", "file", REMOTE);
    check(&engine, "alice").await;
    engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: DEFAULT_CACHE_BYTES / 2 }).await.unwrap();
    offline(&engine, "alice", true).await;
    let before = engine.command(Command::Snapshot).await.unwrap();
    let retained = account(&before, "alice");
    assert!(retained.conflicts.iter().any(|c| c.entry_id == "file"));
    assert!(retained.uploads.iter().any(|u| u.entry_id == "cold" && u.state != UploadState::Uploaded));
    let effects = [cloud.effects("alice"), cloud.effects("bob")];

    for reconcile_first in [true, false] {
        let output = tokio::process::Command::new("fusermount3").arg("-u").arg("--").arg(&mount).output().await.unwrap();
        assert!(output.status.success(), "independent unmount: {}", String::from_utf8_lossy(&output.stderr));
        // A different engine can immediately receive the detached mount's kernel
        // ID. Its live filesystem must not make Alice's retired session live.
        let unrelated_cloud = Cloud::new();
        let unrelated = open(&root.path().join(format!("unrelated-{reconcile_first}.sqlite")), &unrelated_cloud);
        connect(&unrelated, "alice", &root.path().join(format!("unrelated-{reconcile_first}"))).await;
        if reconcile_first {
            // Status is read-only; the existing lifecycle observer publishes
            // independent unmounts without making polling join a FUSE thread.
            let detached = wait(&engine, |state| account(state, "alice").mount == MountState::Unmounted).await;
            assert_eq!(account(&detached, "bob").mount, MountState::Mounted);
            assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
        }
        // The second iteration deliberately sends Mount before any Snapshot.
        engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
        mounted(&engine, "alice").await;
        let recovered = engine.command(Command::Snapshot).await.unwrap();
        let actual = account(&recovered, "alice");
        assert_eq!(actual.mount_path, retained.mount_path);
        assert_eq!(actual.mount_identity, retained.mount_identity);
        assert_eq!(actual.activated, retained.activated);
        assert_eq!(actual.cache_bytes, retained.cache_bytes);
        assert!(actual.paused && actual.work_offline);
        assert_eq!(serde_json::to_value(&actual.uploads).unwrap(), serde_json::to_value(&retained.uploads).unwrap());
        assert_eq!(serde_json::to_value(&actual.conflicts).unwrap(), serde_json::to_value(&retained.conflicts).unwrap());
        assert_eq!(actual.pins, retained.pins);
        assert_eq!(read(mount.join("file.bin")).await.unwrap(), SAVED);
        assert_eq!(read(mount.join("cold.bin")).await.unwrap(), b"separate pending upload\0\xff");
        assert_eq!(read(mount.join("pin.bin")).await.unwrap(), ORIGINAL);
        assert_eq!(account(&recovered, "bob").mount, MountState::Mounted);
        assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
        assert_eq!([cloud.effects("alice"), cloud.effects("bob")], effects);
        assert_eq!(cloud.bytes("alice", "file"), REMOTE);
        assert_eq!(cloud.bytes("alice", "cold"), ORIGINAL);
        unrelated.command(Command::Quit).await.unwrap();
    }
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unmount_refuses_an_open_file_then_retries_without_losing_pending_bytes() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    let mount = root.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    pause(&engine, "alice", true).await;
    save(mount.join("file.bin"), SAVED).await;
    offline(&engine, "alice", true).await;
    let busy = tokio::task::spawn_blocking({ let path = mount.join("file.bin"); move || std::fs::File::open(path).unwrap() }).await.unwrap();
    engine.command(Command::Unmount { account_id: "alice".into() }).await.unwrap();
    let refused = wait(&engine, |s| s.notice.as_deref().is_some_and(|n| n.contains("Cannot unmount account alice") && n.contains("remains mounted"))).await;
    assert_eq!(account(&refused, "alice").mount, MountState::Mounted);
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), SAVED);
    drop(busy);
    engine.command(Command::Unmount { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |s| account(s, "alice").mount == MountState::Unmounted).await;
    engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), SAVED);
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unmount_refuses_a_subprocess_working_directory_then_retries_after_it_exits() {
    if !fuse_enabled() { return; }
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    let mount = root.path().join("drive");
    connect(&engine, "alice", &mount).await;
    pause(&engine, "alice", true).await;
    let mut child = tokio::process::Command::new("sh").arg("-c").arg("printf 'ready\\n'; read release")
        .current_dir(&mount).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    tokio::time::timeout(Duration::from_secs(2), output.read_line(&mut ready)).await.unwrap().unwrap();
    assert_eq!(ready, "ready\n");
    engine.command(Command::Unmount { account_id: "alice".into() }).await.unwrap();
    let refused = wait(&engine, |s| s.notice.as_deref().is_some_and(|n| n.contains("Cannot unmount account alice") && n.contains("remains mounted"))).await;
    assert_eq!(account(&refused, "alice").mount, MountState::Mounted);
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    child.stdin.take().unwrap().write_all(b"release\n").await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(2), child.wait()).await.unwrap().unwrap().success());
    engine.command(Command::Unmount { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |s| account(s, "alice").mount == MountState::Unmounted).await;
    engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("file.bin")).await.unwrap(), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quit_refuses_busy_files_and_retries_without_losing_four_accounts_or_conflicts() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("state.sqlite");
    let cloud = Cloud::new();
    let engine = open(&database, &cloud);
    for id in ["alice", "bob", "carol", "dave"] {
        cloud.next_identity(id);
        connect(&engine, id, &root.path().join(id)).await;
        assert_eq!(read(root.path().join(id).join("file.bin")).await.unwrap(), ORIGINAL);
        pause(&engine, id, true).await;
        if id == "alice" {
            save(root.path().join(id).join("file.bin"), SAVED).await;
            cloud.replace(id, "file", REMOTE);
            check(&engine, id).await;
        } else {
            save(root.path().join(id).join("file.bin"), id.as_bytes()).await;
        }
        offline(&engine, id, true).await;
    }
    let before = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&before, "alice").conflicts.iter().any(|c| c.entry_id == "file"));
    let busy = tokio::task::spawn_blocking({ let path = root.path().join("dave/file.bin"); move || std::fs::File::open(path).unwrap() }).await.unwrap();
    let error = engine.command(Command::Quit).await.unwrap_err().to_string();
    assert!(error.contains("dave") && error.contains("remains"), "actionable refusal: {error}");
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(account(&retained, "dave").mount, MountState::Mounted);
    for id in ["alice", "bob", "carol"] {
        assert_eq!(account(&retained, id).mount, MountState::Unmounted, "Quit must report each successfully detached account accurately");
    }
    assert_eq!(read(root.path().join("dave/file.bin")).await.unwrap(), b"dave");
    assert!(account(&retained, "alice").conflicts.iter().any(|c| c.entry_id == "file"));
    engine.command(Command::SetPaused { account_id: "dave".into(), paused: true }).await.unwrap();
    drop(busy);
    let stopped = engine.command(Command::Quit).await.unwrap();
    assert!(stopped.accounts.iter().all(|a| a.mount == MountState::Unmounted));
    assert!(engine.command(Command::Connect { reconnect: None }).await.is_err(), "a stopped engine cannot accept work");
    drop(engine);
    let restarted = open(&database, &cloud);
    let effects = ["alice", "bob", "carol", "dave"].map(|id| cloud.effects(id));
    restarted.resume_mounts().await.unwrap();
    for (index, id) in ["alice", "bob", "carol", "dave"].into_iter().enumerate() {
        mounted(&restarted, id).await;
        let expected = if id == "alice" { SAVED } else { id.as_bytes() };
        assert_eq!(read(root.path().join(id).join("file.bin")).await.unwrap(), expected);
        let snapshot = restarted.command(Command::Snapshot).await.unwrap();
        assert!(account(&snapshot, id).uploads.iter().any(|u| u.entry_id == "file" && u.state != UploadState::Uploaded));
        assert_eq!(cloud.effects(id), effects[index], "offline restart must not contact a provider");
    }
    assert_eq!(cloud.bytes("alice", "file"), REMOTE);
    assert_eq!(cloud.bytes("bob", "file"), ORIGINAL);
    assert!(account(&restarted.command(Command::Snapshot).await.unwrap(), "alice").conflicts.iter().any(|c| c.entry_id == "file"));
    restarted.command(Command::Quit).await.unwrap();
    assert!(restarted.shutdown().await, "a repeated stop is idempotent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quit_interrupts_metadata_before_busy_refusal_and_allows_a_fresh_check() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &root.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    let gate = cloud.gate_next_check();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified()).await.unwrap();
    let path = root.path().join("drive/file.bin");
    let held = std::fs::File::open(&path).unwrap();
    let error = engine.command(Command::Quit).await.unwrap_err();
    assert!(error.to_string().contains("remains"));
    let interrupted = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(account(&interrupted, "alice").mount, MountState::Mounted);
    assert!(!account(&interrupted, "alice").checking);
    assert!(account(&interrupted, "alice").check_error.as_deref().is_some_and(|error| error.contains("interrupted")));
    assert_eq!(read(path).await.unwrap(), ORIGINAL);
    gate.release.notify_one();
    let checks = cloud.effects("alice").checks;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |snapshot| !account(snapshot, "alice").checking && account(snapshot, "alice").check_error.is_none()).await;
    assert!(cloud.effects("alice").checks > checks, "retry must reach the provider");
    drop(held);
    let stopped = engine.command(Command::Quit).await.unwrap();
    assert_eq!(account(&stopped, "alice").mount, MountState::Unmounted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quit_interrupts_blocked_metadata_and_retires_the_mount_without_provider_release() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &root.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    let gate = cloud.gate_next_check();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified()).await.unwrap();
    let stopped = tokio::time::timeout(Duration::from_secs(2), engine.command(Command::Quit)).await.unwrap().unwrap();
    assert_eq!(account(&stopped, "alice").mount, MountState::Unmounted);
    assert!(!account(&stopped, "alice").checking);
    assert!(account(&stopped, "alice").check_error.as_deref().is_some_and(|error| error.contains("interrupted")));
    assert!(engine.command(Command::SyncNow { account_id: "alice".into() }).await.is_err());
    gate.release.notify_one();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abandoning_a_quit_caller_does_not_cancel_its_admitted_shutdown() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &root.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    let gate = cloud.gate_next_check();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified()).await.unwrap();
    let caller = tokio::spawn({ let engine = engine.clone(); async move { engine.command(Command::Quit).await } });
    wait(&engine, |s| s.notice.as_deref().is_some_and(|n| n.starts_with("Stopping"))).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    gate.release.notify_one();
    wait(&engine, |s| s.accounts[0].mount == MountState::Unmounted).await;
    assert!(engine.command(Command::Mount { account_id: "alice".into() }).await.is_err());
    assert!(engine.shutdown().await);
}

// Run in a separate process: it owns only the acceptance harness's XDG paths.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seed_isolated_background_state() {
    let Some(root) = std::env::var_os("SYNCJETTY_LIFECYCLE_SEED") else { return; };
    let root = PathBuf::from(root);
    let daemon = ipc::Daemon::acquire().unwrap();
    let cloud = Cloud::new();
    let engine = open(daemon.state_path(), &cloud);
    for id in ["alice", "bob", "carol", "dave"] {
        cloud.next_identity(id);
        connect(&engine, id, &root.join(id)).await;
        assert_eq!(read(root.join(id).join("file.bin")).await.unwrap(), ORIGINAL);
        pause(&engine, id, true).await;
        save(root.join(id).join("file.bin"), if id == "alice" { SAVED } else { id.as_bytes() }).await;
        if id == "alice" { cloud.replace(id, "file", REMOTE); check(&engine, id).await; }
        offline(&engine, id, true).await;
    }
    engine.command(Command::Quit).await.unwrap();
}

#[test]
fn actual_daemon_cli_tui_and_isolated_user_service_preserve_acknowledged_work() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("python").arg("tests/support/lifecycle.py")
        .arg(env!("CARGO_BIN_EXE_syncjetty")).arg(std::env::current_exe().unwrap()).arg(root.path())
        .output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}
