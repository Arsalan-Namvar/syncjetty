mod support;
use support::settled;
use async_trait::async_trait;
use std::{collections::HashMap, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}};
use syncjetty::{CredentialStoreError, *};
use tokio_util::sync::CancellationToken;

#[test]
fn native_credential_store_classifies_only_owned_service_evidence() {
    use std::{io::{BufRead, BufReader}, process::{Command as Process, Stdio}, time::Duration};
    const CHILD: &str = "SYNCJETTY_NATIVE_CREDENTIAL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let helper = root.path().join("secret-tool");
        std::fs::write(&helper, "#!/bin/sh\ncase \"$*\" in\n*\"application $SYNCJETTY_SECRET_APPLICATION account fixture-account\") ;;\n*) exit 1;;\nesac\ncase \"$(cat \"$SYNCJETTY_NATIVE_CREDENTIAL_CHILD/mode\")\" in\nhelper-failed) echo 'untrusted token-shaped helper diagnostic' >&2; exit 1;;\nesac\nif [ \"$1\" = store ]; then\ncat >/dev/null\nprintf 'stored\\n' >>\"$SYNCJETTY_NATIVE_CREDENTIAL_CHILD/helper-stores\"\nelse\nprintf 'fixture-refresh\\n'\nfi\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = Process::new("dbus-run-session").arg("--").arg(std::env::current_exe().unwrap())
            .args(["--exact", "native_credential_store_classifies_only_owned_service_evidence", "--nocapture"])
            .env(CHILD, root.path())
            .env("SYNCJETTY_SECRET_APPLICATION", "syncjetty-acceptance-0123456789abcdef0123456789abcdef")
            .env("PATH", format!("{}:{}", root.path().display(), std::env::var("PATH").unwrap()))
            .output().unwrap();
        assert!(output.status.success(), "isolated native credential regression: {}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
    let store = syncjetty::google::SecretService;
    let failure = |result: anyhow::Result<Credentials>, expected| {
        let error = match result { Err(error) => error, Ok(_) => panic!("expected sanitized credential failure") };
        assert_eq!(error.downcast_ref::<CredentialStoreError>(), Some(&expected));
        assert!(!error.to_string().contains("untrusted"));
    };
    // This bus was created by this test, so no installed keyring is contacted.
    failure(store.load("fixture-account"), CredentialStoreError::Unavailable);
    std::fs::write(root.join("mode"), "missing").unwrap();
    let mut service = Process::new("/usr/bin/python3").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/credential_service.py"))
        .arg(&root).stdout(Stdio::piped()).spawn().unwrap();
    struct Stop(std::process::Child);
    impl Drop for Stop { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
    let stdout = service.stdout.take().unwrap();
    let _stop = Stop(service);
    let (ready, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || { let _ = ready.send(BufReader::new(stdout).lines().next().unwrap().unwrap()); });
    assert_eq!(received.recv_timeout(Duration::from_secs(2)).unwrap(), "ready");
    for (mode, expected) in [("missing", CredentialStoreError::Missing), ("locked", CredentialStoreError::Locked),
        ("native-locked", CredentialStoreError::Locked), ("native-cancelled", CredentialStoreError::Cancelled),
        ("other", CredentialStoreError::Other), ("helper-failed", CredentialStoreError::Other)] {
        std::fs::write(root.join("mode"), mode).unwrap();
        failure(store.load("fixture-account"), expected);
    }
    let credentials = Credentials { access_token: String::new(), refresh_token: "fixture-refresh".into() };
    std::fs::write(root.join("mode"), "prompt-dismissed").unwrap();
    // Reads never create a collection or display a prompt.
    failure(store.load("fixture-account"), CredentialStoreError::Missing);
    assert!(!root.join("prompted").exists());
    let error = store.save("fixture-account", &credentials).unwrap_err();
    assert_eq!(error.downcast_ref::<CredentialStoreError>(), Some(&CredentialStoreError::Cancelled));
    assert!(!error.to_string().contains("untrusted"));
    assert_eq!(std::fs::read_to_string(root.join("prompted")).unwrap(), "prompt-dismissed");
    assert!(!root.join("helper-stores").exists(), "dismissal must not publish credentials");
    std::fs::write(root.join("mode"), "prompt-completed").unwrap();
    store.save("fixture-account", &credentials).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("prompted")).unwrap(), "prompt-completed");
    assert_eq!(std::fs::read_to_string(root.join("helper-stores")).unwrap(), "stored\n");
    // A helper failure alone, even after an unrelated dismissed prompt, is not cancellation.
    std::fs::write(root.join("mode"), "helper-failed").unwrap();
    assert_eq!(store.save("fixture-account", &credentials).unwrap_err().downcast_ref::<CredentialStoreError>(), Some(&CredentialStoreError::Other));
    // Missing is a lookup result, not a save failure: first-time secure save is allowed.
    std::fs::write(root.join("mode"), "missing").unwrap();
    store.save("fixture-account", &Credentials { access_token: String::new(), refresh_token: "fixture-refresh".into() }).unwrap();
    std::fs::write(root.join("mode"), "collection-locked").unwrap();
    assert_eq!(store.save("fixture-account", &credentials).unwrap_err().downcast_ref::<CredentialStoreError>(), Some(&CredentialStoreError::Locked));
    std::fs::write(root.join("mode"), "available").unwrap();
    assert_eq!(store.load("fixture-account").unwrap().refresh_token, "fixture-refresh");
    store.save("fixture-account", &credentials).unwrap();
    // Namespace validation fails closed before any metadata/helper operation.
    let output = Process::new(std::env::current_exe().unwrap())
        .args(["--exact", "native_credential_namespace_rejects_installed_fallback", "--nocapture"])
        .env("SYNCJETTY_ACCEPTANCE_SESSION", "fixture")
        .env_remove("SYNCJETTY_SECRET_APPLICATION").output().unwrap();
    assert!(output.status.success(), "missing private namespace must fail closed");
}

#[test]
fn native_credential_namespace_rejects_installed_fallback() {
    if std::env::var("SYNCJETTY_ACCEPTANCE_SESSION").as_deref() != Ok("fixture") { return; }
    let error = match syncjetty::google::SecretService.load("fixture-account") {
        Err(error) => error,
        Ok(_) => panic!("missing private namespace must not fall back to installed credentials"),
    };
    assert_eq!(error.downcast_ref::<CredentialStoreError>(), Some(&CredentialStoreError::Other));
    let error = syncjetty::google::SecretService.save("fixture-account", &Credentials {
        access_token: String::new(), refresh_token: "fixture-refresh".into(),
    }).unwrap_err();
    assert_eq!(error.downcast_ref::<CredentialStoreError>(), Some(&CredentialStoreError::Other));
}

#[derive(Default)]
struct Secrets(Mutex<HashMap<String, Credentials>>);
impl CredentialStore for Secrets {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.0.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> { self.0.lock().unwrap().get(id).cloned().ok_or_else(|| anyhow::anyhow!("locked")) }
    fn save(&self, id: &str, value: &Credentials) -> anyhow::Result<()> { self.0.lock().unwrap().insert(id.into(), value.clone()); Ok(()) }
}
struct Google {
    identity: Mutex<String>,
    wait_for_cancel: AtomicBool,
    revoked: AtomicBool,
}
#[async_trait]
impl Drive for Google {
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        if folder == format!("root-{}", credentials.access_token) { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("baseline".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("caught-up".into()) })
    }
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        if self.wait_for_cancel.load(Ordering::SeqCst) {
            cancel.cancelled().await;
            return Err(ProviderError::Cancelled);
        }
        let id = self.identity.lock().unwrap().clone();
        Ok((Identity { root_id: format!("root-{id}"), email: format!("{id}@example.test"), name: id.clone(), id: id.clone() }, Credentials { access_token: id.clone(), refresh_token: id }))
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { Err(ProviderError::Unauthorized) } else { Ok(value.clone()) }
    }
    async fn list(&self, value: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        assert_eq!(folder, format!("root-{}", value.access_token));
        Ok(Page { entries: vec![Entry { shortcut: None, id: format!("file-{}", value.access_token), name: "same-name.txt".into(), mime_type: "text/plain".into(), parents: vec![folder.into()], modified_time: None, size: Some("7".into()), version: None, content_revision: None, access: None }], next_page: None, incomplete: false })
    }
}

#[tokio::test]
async fn cancellation_revocation_and_wrong_identity_reconnect_preserve_account_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(true), revoked: AtomicBool::new(false) });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider.clone(), credentials: Arc::new(Secrets::default()) }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    let cancelled = engine.command(Command::Cancel).await.unwrap();
    assert!(!cancelled.authorizing);
    assert!(cancelled.accounts.is_empty());
    provider.wait_for_cancel.store(false, Ordering::SeqCst);
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    settled(&engine).await;
    engine.command(Command::Activate { account_id: "alice".into(), mount_path: temp.path().join("mount"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    let browse = || Command::Browse { account_id: "alice".into(), folder_id: "root-alice".into(), more: false };
    engine.command(browse()).await.unwrap();
    assert_eq!(settled(&engine).await.accounts[0].listings[0].entries[0].id, "file-alice");
    provider.revoked.store(true, Ordering::SeqCst);
    engine.command(browse()).await.unwrap();
    let revoked = settled(&engine).await;
    assert!(revoked.accounts[0].needs_reconnect);
    assert!(matches!(revoked.accounts[0].listings[0].state, Discovery::Failed(_)));
    assert_eq!(revoked.accounts[0].listings[0].entries[0].id, "file-alice");
    *provider.identity.lock().unwrap() = "bob".into();
    engine.command(Command::Connect { reconnect: Some("alice".into()) }).await.unwrap();
    let rejected = settled(&engine).await;
    assert_eq!(rejected.accounts[0].identity.id, "alice");
    assert!(rejected.accounts[0].needs_reconnect);
    assert_eq!(rejected.accounts.len(), 1);
    *provider.identity.lock().unwrap() = "alice".into();
    provider.revoked.store(false, Ordering::SeqCst);
    engine.command(Command::Connect { reconnect: Some("alice".into()) }).await.unwrap();
    assert!(!settled(&engine).await.accounts[0].needs_reconnect);
    engine.command(browse()).await.unwrap();
    assert_eq!(settled(&engine).await.accounts[0].listings[0].entries[0].id, "file-alice");
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn four_accounts_keep_same_named_files_and_credentials_isolated() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new(String::new()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider.clone(), credentials: Arc::new(Secrets::default()) }).unwrap();
    for id in ["alice", "bob", "carol", "dave"] {
        *provider.identity.lock().unwrap() = id.into();
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        settled(&engine).await;
        engine.command(Command::Activate { account_id: id.into(), mount_path: temp.path().join(id), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
        engine.command(Command::Browse { account_id: id.into(), folder_id: format!("root-{id}"), more: false }).await.unwrap();
        settled(&engine).await;
    }
    assert!(engine.command(Command::Connect { reconnect: None }).await.is_err());
    assert!(engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root-bob".into(), more: false }).await.is_err());
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    for account in snapshot.accounts {
        assert_eq!(account.listings[0].entries[0].id, format!("file-{}", account.identity.id));
    }
    assert!(engine.shutdown().await);
}

async fn reserve(engine: &Engine) -> String {
    engine.command(Command::ReserveAuthorization { reconnect: None }).await.unwrap()
        .authorization_reservation.unwrap().id
}

#[tokio::test]
async fn cancelling_completed_setup_does_not_cancel_another_surfaces_later_authorization() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider.clone(), credentials: Arc::new(Secrets::default()) }).unwrap();
    let alice = reserve(&engine).await;
    engine.command(Command::ConnectAuthorization { operation_id: alice.clone(), reconnect: None }).await.unwrap();
    let completed = settled(&engine).await;
    assert_eq!(completed.authorization_outcomes.iter().find(|outcome| outcome.operation_id == alice).unwrap().account_id.as_deref(), Some("alice"));
    let alice_notice = completed.authorization_outcomes.iter().find(|outcome| outcome.operation_id == alice).unwrap().notice.clone();
    provider.wait_for_cancel.store(true, Ordering::SeqCst);
    *provider.identity.lock().unwrap() = "bob".into();
    let bob = engine.command(Command::Connect { reconnect: None }).await.unwrap().authorization_operation.unwrap();
    assert!(engine.command(Command::ReserveAuthorization { reconnect: None }).await.is_err());
    let stale = engine.command(Command::CancelAuthorizationAttempt { operation_id: alice.clone(), reconnect: None }).await.unwrap();
    assert_eq!(stale.authorization_operation.as_ref(), Some(&bob));
    assert!(stale.authorizing);
    assert_eq!(stale.accounts[0].identity.id, "alice");
    assert_eq!(stale.authorization_outcomes.iter().find(|outcome| outcome.operation_id == alice).unwrap().notice, alice_notice);
    assert!(engine.command(Command::CancelAuthorization { operation_id: alice.clone(), reconnect: None }).await.is_err());
    assert!(engine.command(Command::CancelAuthorizationAttempt { operation_id: bob.id.clone(), reconnect: Some("alice".into()) }).await.is_err());
    assert_eq!(engine.command(Command::Snapshot).await.unwrap().authorization_operation.as_ref(), Some(&bob));
    assert!(engine.command(Command::ConnectAuthorization { operation_id: alice, reconnect: None }).await.is_err());
    engine.command(Command::CancelAuthorization { operation_id: bob.id, reconnect: None }).await.unwrap();
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn setup_failure_keeps_its_own_notice_when_a_later_authorization_starts() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider.clone(), credentials: Arc::new(Secrets::default()) }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    settled(&engine).await;
    let operation = engine.command(Command::ReserveAuthorization { reconnect: Some("alice".into()) }).await.unwrap().authorization_reservation.unwrap();
    *provider.identity.lock().unwrap() = "bob".into();
    engine.command(Command::ConnectAuthorization { operation_id: operation.id.clone(), reconnect: operation.reconnect.clone() }).await.unwrap();
    let failed = settled(&engine).await;
    let outcome = failed.authorization_outcomes.iter().find(|outcome| outcome.operation_id == operation.id).unwrap().clone();
    assert!(outcome.account_id.is_none());
    assert!(outcome.notice.as_deref().unwrap().contains("different Google account"));
    provider.wait_for_cancel.store(true, Ordering::SeqCst);
    let later = engine.command(Command::Connect { reconnect: None }).await.unwrap().authorization_operation.unwrap();
    let snapshot = engine.command(Command::CancelAuthorizationAttempt { operation_id: operation.id.clone(), reconnect: operation.reconnect }).await.unwrap();
    assert_eq!(snapshot.authorization_operation.as_ref(), Some(&later));
    assert_eq!(snapshot.authorization_outcomes.iter().find(|outcome| outcome.operation_id == operation.id), Some(&outcome));
    engine.command(Command::CancelAuthorization { operation_id: later.id, reconnect: None }).await.unwrap();
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn setup_cancellation_fences_delayed_and_unknown_connect_requests() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let vault = Arc::new(Secrets::default());
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider, credentials: vault.clone() }).unwrap();
    let operation_id = reserve(&engine).await;
    let cancelled = engine.command(Command::CancelAuthorizationAttempt { operation_id: operation_id.clone(), reconnect: None }).await.unwrap();
    assert!(!cancelled.authorizing);
    assert_eq!(cancelled.authorization_outcomes.iter().find(|outcome| outcome.operation_id == operation_id).unwrap().account_id, None);
    assert!(engine.command(Command::ConnectAuthorization { operation_id: operation_id.clone(), reconnect: None }).await.is_err());
    engine.command(Command::CancelAuthorizationAttempt { operation_id: operation_id.clone(), reconnect: None }).await.unwrap();
    let unknown = format!("{operation_id}-unknown");
    engine.command(Command::CancelAuthorizationAttempt { operation_id: unknown.clone(), reconnect: None }).await.unwrap();
    assert!(engine.command(Command::ConnectAuthorization { operation_id: unknown, reconnect: None }).await.is_err());
    let (nonce, sequence) = operation_id.rsplit_once('-').unwrap();
    let future = format!("{nonce}-{}", sequence.parse::<u64>().unwrap() + 1);
    engine.command(Command::CancelAuthorizationAttempt { operation_id: future.clone(), reconnect: None }).await.unwrap();
    let next = reserve(&engine).await;
    assert_ne!(operation_id, next);
    assert_ne!(future, next);
    assert!(engine.command(Command::ConnectAuthorization { operation_id: future, reconnect: None }).await.is_err());
    engine.command(Command::CancelAuthorizationAttempt { operation_id: next, reconnect: None }).await.unwrap();
    // Retired ids remain unusable even after the bounded outcome history rolls.
    for _ in 0..70 {
        let newer = reserve(&engine).await;
        engine.command(Command::CancelAuthorizationAttempt { operation_id: newer, reconnect: None }).await.unwrap();
    }
    let rolled = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(rolled.authorization_outcomes.len(), 64);
    assert!(rolled.authorization_outcomes.iter().all(|outcome| outcome.operation_id != operation_id));
    assert!(engine.command(Command::ConnectAuthorization { operation_id, reconnect: None }).await.is_err());
    let mut pending = Vec::new();
    for _ in 0..64 { pending.push(reserve(&engine).await); }
    assert!(engine.command(Command::ReserveAuthorization { reconnect: None }).await.is_err());
    let retired = pending.pop().unwrap();
    engine.command(Command::CancelAuthorizationAttempt { operation_id: retired.clone(), reconnect: None }).await.unwrap();
    let replacement = reserve(&engine).await;
    assert_ne!(retired, replacement);
    assert!(engine.command(Command::ConnectAuthorization { operation_id: retired, reconnect: None }).await.is_err());
    assert!(engine.command(Command::Snapshot).await.unwrap().accounts.is_empty());
    assert!(vault.0.lock().unwrap().is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn setup_with_lost_connect_response_can_be_cancelled_by_its_reservation() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(true), revoked: AtomicBool::new(false) });
    let vault = Arc::new(Secrets::default());
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider, credentials: vault.clone() }).unwrap();
    let operation_id = reserve(&engine).await;
    drop(engine.command(Command::ConnectAuthorization { operation_id: operation_id.clone(), reconnect: None }).await.unwrap());
    let cancelled = engine.command(Command::CancelAuthorizationAttempt { operation_id: operation_id.clone(), reconnect: None }).await.unwrap();
    assert!(!cancelled.authorizing);
    assert!(cancelled.authorization_operation.is_none());
    assert!(cancelled.accounts.is_empty());
    assert!(vault.0.lock().unwrap().is_empty());
    assert!(engine.command(Command::ConnectAuthorization { operation_id, reconnect: None }).await.is_err());
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn activation_rejects_approved_overlap_before_traversing_its_filesystem() {
    let temp = tempfile::tempdir().unwrap();
    let state_path = temp.path().join("state");
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let vault = Arc::new(Secrets::default());
    let engine = Engine::open(&state_path, Dependencies { drive: provider.clone(), credentials: vault.clone() }).unwrap();
    for id in ["alice", "bob"] {
        *provider.identity.lock().unwrap() = id.into();
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        settled(&engine).await;
    }
    let mut snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);
    let approved = temp.path().join("approved");
    let alice = snapshot.accounts.iter_mut().find(|account| account.identity.id == "alice").unwrap();
    alice.activated = true;
    alice.mount_path = approved.clone();
    alice.work_offline = true;
    rusqlite::Connection::open(&state_path).unwrap().execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&snapshot).unwrap()]).unwrap();
    // A symlink error signals traversal; overlap must be rejected before that.
    // For a live FUSE mount this same traversal would reenter the state mutex.
    std::os::unix::fs::symlink(temp.path(), &approved).unwrap();
    let engine = Engine::open(&state_path, Dependencies { drive: provider, credentials: vault }).unwrap();
    for path in [approved.clone(), approved.join("./nested"), temp.path().to_path_buf()] {
        let error = engine.command(Command::Activate { account_id: "bob".into(), mount_path: path, cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap_err();
        assert!(error.to_string().contains("Mount locations must be separate dedicated directories"), "Unexpected activation rejection: {error:#}");
    }
    let unchanged = engine.command(Command::Snapshot).await.unwrap();
    assert!(!unchanged.accounts.iter().find(|account| account.identity.id == "bob").unwrap().activated);
    assert!(!temp.path().join("nested").exists());
    drop(engine);
}

#[tokio::test]
async fn scoped_cancellation_rejects_a_settled_operation_without_cancelling_a_later_reconnect() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let vault = Arc::new(Secrets::default());
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider.clone(), credentials: vault.clone() }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    settled(&engine).await;
    *provider.identity.lock().unwrap() = "bob".into();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    settled(&engine).await;

    *provider.identity.lock().unwrap() = "alice".into();
    let alice = engine.command(Command::Connect { reconnect: Some("alice".into()) }).await.unwrap().authorization_operation.unwrap();
    assert_eq!(alice.reconnect.as_deref(), Some("alice"));
    let completed = settled(&engine).await;
    assert!(completed.authorization_operation.is_none());
    let alice_account = serde_json::to_value(&completed.accounts[0]).unwrap();
    let alice_credentials = vault.load("alice").unwrap();

    provider.wait_for_cancel.store(true, Ordering::SeqCst);
    let bob = engine.command(Command::Connect { reconnect: Some("bob".into()) }).await.unwrap().authorization_operation.unwrap();
    assert_ne!(alice.id, bob.id);
    assert_eq!(bob.reconnect.as_deref(), Some("bob"));
    let stale = engine.command(Command::CancelAuthorization { operation_id: alice.id, reconnect: alice.reconnect }).await;
    assert!(stale.is_err(), "A stale Alice operation must not cancel Bob's later reconnect");
    let wrong_target = engine.command(Command::CancelAuthorization { operation_id: bob.id.clone(), reconnect: Some("alice".into()) }).await;
    assert!(wrong_target.is_err(), "An operation id alone must not authorize cancellation for another target");
    let active = engine.command(Command::Snapshot).await.unwrap();
    assert!(active.authorizing);
    assert_eq!(active.authorization_operation.as_ref(), Some(&bob));

    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(3), engine.command(Command::CancelAuthorization { operation_id: bob.id, reconnect: bob.reconnect })).await.unwrap().unwrap();
    assert!(!cancelled.authorizing);
    assert!(cancelled.authorization_operation.is_none());
    assert_eq!(serde_json::to_value(&cancelled.accounts[0]).unwrap(), alice_account);
    let retained = vault.load("alice").unwrap();
    assert_eq!(retained.access_token, alice_credentials.access_token);
    assert_eq!(retained.refresh_token, alice_credentials.refresh_token);
    assert!(engine.shutdown().await);
}

struct DelayedSecrets {
    values: Mutex<HashMap<String, Credentials>>,
    entered: tokio::sync::Notify,
    release: (Mutex<bool>, std::sync::Condvar),
    delay: AtomicBool,
}
impl CredentialStore for DelayedSecrets {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.values.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> {
        self.values.lock().unwrap().get(id).cloned().ok_or_else(|| anyhow::anyhow!("absent"))
    }
    fn save(&self, id: &str, value: &Credentials) -> anyhow::Result<()> {
        if self.delay.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            let mut released = self.release.0.lock().unwrap();
            while !*released { released = self.release.1.wait(released).unwrap(); }
        }
        self.values.lock().unwrap().insert(id.into(), value.clone());
        Ok(())
    }
}

struct ReleasePublication(Arc<DelayedSecrets>);
impl Drop for ReleasePublication {
    fn drop(&mut self) {
        *self.0.release.0.lock().unwrap() = true;
        self.0.release.1.notify_all();
    }
}

#[tokio::test]
async fn scoped_cancellation_waits_for_credential_publication_without_mutating_another_account() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let vault = Arc::new(DelayedSecrets { values: Mutex::new(HashMap::new()), entered: tokio::sync::Notify::new(), release: (Mutex::new(false), std::sync::Condvar::new()), delay: AtomicBool::new(false) });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider.clone(), credentials: vault.clone() }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    settled(&engine).await;
    *provider.identity.lock().unwrap() = "bob".into();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    settled(&engine).await;
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    let before = engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    let alice_account = serde_json::to_value(&before.accounts[0]).unwrap();
    let alice_credentials = vault.load("alice").unwrap();

    let release = ReleasePublication(vault.clone());
    vault.delay.store(true, Ordering::SeqCst);
    let connecting = engine.command(Command::Connect { reconnect: Some("bob".into()) }).await.unwrap();
    let operation = connecting.authorization_operation.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), vault.entered.notified()).await.unwrap();
    let mut cancel = Box::pin(engine.command(Command::CancelAuthorization { operation_id: operation.id.clone(), reconnect: operation.reconnect.clone() }));
    let premature_ack = tokio::time::timeout(std::time::Duration::from_millis(50), &mut cancel).await;
    let publishing = engine.command(Command::Snapshot).await.unwrap();
    drop(release);
    assert!(premature_ack.is_err(), "Scoped cancellation acknowledged before the credential publication settled");
    assert!(publishing.authorizing);
    assert_eq!(publishing.authorization_operation.as_ref(), Some(&operation));
    let finished = tokio::time::timeout(std::time::Duration::from_secs(3), cancel).await.unwrap().unwrap();
    assert!(!finished.authorizing);
    assert!(finished.authorization_operation.is_none());
    assert_eq!(finished.accounts[1].identity.id, "bob");
    assert!(!finished.accounts[1].needs_reconnect);
    assert_eq!(serde_json::to_value(&finished.accounts[0]).unwrap(), alice_account);
    let retained = vault.load("alice").unwrap();
    assert_eq!(retained.access_token, alice_credentials.access_token);
    assert_eq!(retained.refresh_token, alice_credentials.refresh_token);
    assert_eq!(vault.load("bob").unwrap().access_token, "bob");
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn cancellation_does_not_acknowledge_while_credential_publication_is_in_flight() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let vault = Arc::new(DelayedSecrets { values: Mutex::new(HashMap::new()), entered: tokio::sync::Notify::new(), release: (Mutex::new(false), std::sync::Condvar::new()), delay: AtomicBool::new(true) });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider, credentials: vault.clone() }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    vault.entered.notified().await;
    let mut cancel = Box::pin(engine.command(Command::Cancel));
    let premature_ack = tokio::time::timeout(std::time::Duration::from_millis(50), &mut cancel).await;
    // Always release the external helper, including on the old broken implementation.
    *vault.release.0.lock().unwrap() = true;
    vault.release.1.notify_all();
    assert!(premature_ack.is_err(), "Cancellation acknowledged while a keyring write could still replace credentials");
    let snapshot = cancel.await.unwrap();
    assert!(!snapshot.authorizing);
    assert_eq!(snapshot.accounts[0].identity.id, "alice");
    assert!(!snapshot.notice.unwrap().contains("existing accounts are unchanged"));
    engine.command(Command::Activate { account_id: "alice".into(), mount_path: temp.path().join("mount"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root-alice".into(), more: false }).await.unwrap();
    assert_eq!(settled(&engine).await.accounts[0].listings[0].entries[0].id, "file-alice");
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn scoped_setup_cancellation_waits_for_blocked_credential_publication() {
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let vault = Arc::new(DelayedSecrets { values: Mutex::new(HashMap::new()), entered: tokio::sync::Notify::new(), release: (Mutex::new(false), std::sync::Condvar::new()), delay: AtomicBool::new(true) });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider, credentials: vault.clone() }).unwrap();
    let operation_id = reserve(&engine).await;
    engine.command(Command::ConnectAuthorization { operation_id: operation_id.clone(), reconnect: None }).await.unwrap();
    vault.entered.notified().await;
    let active = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(active.authorization_operation.unwrap().id, operation_id);
    let mut cancel = Box::pin(engine.command(Command::CancelAuthorizationAttempt { operation_id: operation_id.clone(), reconnect: None }));
    let premature_ack = tokio::time::timeout(std::time::Duration::from_millis(50), &mut cancel).await;
    *vault.release.0.lock().unwrap() = true;
    vault.release.1.notify_all();
    assert!(premature_ack.is_err(), "Scoped cancellation acknowledged before keyring publication settled");
    let snapshot = cancel.await.unwrap();
    assert!(!snapshot.authorizing);
    assert!(snapshot.authorization_operation.is_none());
    assert_eq!(snapshot.accounts[0].identity.id, "alice");
    assert_eq!(snapshot.authorization_outcomes.iter().find(|outcome| outcome.operation_id == operation_id).unwrap().account_id.as_deref(), Some("alice"));
    assert_eq!(vault.load("alice").unwrap().access_token, "alice");
    assert!(engine.command(Command::ConnectAuthorization { operation_id, reconnect: None }).await.is_err());
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn quit_refuses_blocked_credential_publication_then_preserves_connected_identity_on_restart() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let provider = Arc::new(Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) });
    let vault = Arc::new(DelayedSecrets { values: Mutex::new(HashMap::new()), entered: tokio::sync::Notify::new(), release: (Mutex::new(false), std::sync::Condvar::new()), delay: AtomicBool::new(true) });
    let engine = Engine::open(&database, Dependencies { drive: provider.clone(), credentials: vault.clone() }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    vault.entered.notified().await;

    let quit = tokio::time::timeout(std::time::Duration::from_secs(4), engine.command(Command::Quit)).await;
    let refused = engine.command(Command::Snapshot).await.unwrap();
    // Release before assertions, even when the broken implementation cancelled
    // publication or a regression made Quit wait beyond its refusal deadline.
    *vault.release.0.lock().unwrap() = true;
    vault.release.1.notify_all();

    let error = quit.expect("Quit must refuse rather than wait indefinitely on a keyring save").unwrap_err();
    assert!(format!("{error:#}").contains("credential publication"), "{error:#}");
    assert!(refused.authorizing, "a refused Quit must not cancel an in-flight credential publication");
    assert!(refused.accounts.is_empty());
    let connected = settled(&engine).await;
    assert_eq!(connected.accounts[0].identity.id, "alice");
    assert_eq!(vault.load("alice").unwrap().refresh_token, "alice");
    engine.command(Command::Quit).await.unwrap();
    drop(engine);

    let restarted = Engine::open(&database, Dependencies { drive: provider, credentials: vault.clone() }).unwrap();
    let recovered = restarted.command(Command::Snapshot).await.unwrap();
    assert!(!recovered.authorizing);
    assert_eq!(recovered.accounts[0].identity.id, "alice");
    assert_eq!(recovered.accounts[0].identity.email, "alice@example.test");
    assert_eq!(vault.load(&recovered.accounts[0].identity.id).unwrap().refresh_token, "alice");
    restarted.command(Command::Quit).await.unwrap();
}

struct IndependentGoogle {
    google: Google,
    blocked: Mutex<Option<String>>,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl Drive for IndependentGoogle {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        self.google.authorize(cancel).await
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> {
        let blocked = self.blocked.lock().unwrap().as_deref() == Some(credentials.access_token.as_str());
        if blocked {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.google.refresh(credentials).await
    }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> { self.google.verify_scope(c, folder).await }
    async fn list(&self, c: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> { self.google.list(c, folder, page).await }
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> { self.google.start_changes(c).await }
    async fn changes(&self, c: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> { self.google.changes(c, cursor).await }
}

#[tokio::test]
async fn stalled_account_refresh_and_browser_consent_do_not_block_other_accounts() {
    use std::time::Duration;
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(IndependentGoogle {
        google: Google { identity: Mutex::new("alice".into()), wait_for_cancel: AtomicBool::new(false), revoked: AtomicBool::new(false) },
        blocked: Mutex::new(None), entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new(),
    });
    let engine = Engine::open(&temp.path().join("state"), Dependencies { drive: provider.clone(), credentials: Arc::new(Secrets::default()) }).unwrap();
    for id in ["alice", "bob"] {
        *provider.google.identity.lock().unwrap() = id.into();
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        settled(&engine).await;
        engine.command(Command::Activate { account_id: id.into(), mount_path: temp.path().join(id), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    }
    *provider.blocked.lock().unwrap() = Some("alice".into());
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root-alice".into(), more: false }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), provider.entered.notified()).await.unwrap();
    // New browser consent is independent of Alice's stalled discovery. Bob's
    // files must stay available during both, without borrowing Alice's token.
    provider.google.wait_for_cancel.store(true, Ordering::SeqCst);
    let connecting = engine.command(Command::Connect { reconnect: None }).await;
    assert!(connecting.is_ok(), "Other-account discovery must not block browser consent: {connecting:?}");
    engine.command(Command::Browse { account_id: "bob".into(), folder_id: "root-bob".into(), more: false }).await.unwrap();
    let bob = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if snapshot.accounts[1].listings.first().is_some_and(|listing| listing.state == Discovery::Complete) { break snapshot; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await;
    *provider.blocked.lock().unwrap() = None;
    provider.release.notify_waiters();
    engine.command(Command::Cancel).await.unwrap();
    let snapshot = bob.expect("Bob's discovery waited for Alice's stalled refresh");
    assert_eq!(snapshot.accounts[1].listings[0].entries[0].id, "file-bob");
    assert!(snapshot.authorizing);
    assert_eq!(snapshot.accounts[0].listings[0].state, Discovery::Loading);
    settled(&engine).await;
    assert!(engine.shutdown().await);
}
