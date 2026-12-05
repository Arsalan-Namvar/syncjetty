#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;
use std::{path::PathBuf, time::Duration};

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
async fn quit_drains_an_admitted_check_and_rejects_new_work_until_it_finishes() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &root.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    let gate = cloud.gate_next_check();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified()).await.unwrap();
    let quit = tokio::spawn({ let engine = engine.clone(); async move { engine.command(Command::Quit).await } });
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if snapshot.notice.as_deref().is_some_and(|n| n.contains("Stopping")) { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(!quit.is_finished(), "shutdown must not abandon an admitted provider request");
    assert!(engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.is_err());
    gate.release.notify_one();
    let stopped = quit.await.unwrap().unwrap();
    assert_eq!(stopped.accounts[0].mount, MountState::Unmounted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quit_timeout_leaves_admitted_operations_owned_and_retryable() {
    if !fuse_enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &root.path().join("drive")).await;
    pause(&engine, "alice", true).await;
    let gate = cloud.gate_next_check();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), gate.entered.notified()).await.unwrap();
    let error = engine.command(Command::Quit).await.unwrap_err();
    assert!(format!("{error:#}").contains("in flight"));
    assert_eq!(account(&engine.command(Command::Snapshot).await.unwrap(), "alice").mount, MountState::Mounted);
    gate.release.notify_one();
    settled(&engine).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    engine.command(Command::Quit).await.unwrap();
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
