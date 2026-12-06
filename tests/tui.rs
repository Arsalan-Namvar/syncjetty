use async_trait::async_trait;
use std::{sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, process::Command as Process};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Keyring(Mutex<Option<Credentials>>);
impl CredentialStore for Keyring {
    fn remove(&self, _: &str) -> anyhow::Result<()> {
        let path = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap()).join("fixture-credentials");
        match std::fs::remove_file(path) { Ok(()) => {}, Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}, Err(error) => return Err(error.into()) }
        *self.0.lock().unwrap() = None; Ok(())
    }
    fn load(&self, _: &str) -> anyhow::Result<Credentials> {
        if let Some(value) = self.0.lock().unwrap().clone() { return Ok(value); }
        let path = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap()).join("fixture-credentials");
        std::fs::read(path)?;
        Ok(Credentials { access_token: "access".into(), refresh_token: "refresh".into() })
    }
    fn save(&self, _: &str, value: &Credentials) -> anyhow::Result<()> {
        *self.0.lock().unwrap() = Some(value.clone());
        let path = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap()).join("fixture-credentials");
        std::fs::write(path, b"authorized fixture")?;
        Ok(())
    }
}
struct DriveFixture(AtomicUsize, AtomicUsize);
#[async_trait]
impl Drive for DriveFixture {
    async fn verify_scope(&self, _: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if matches!(folder, "my-root" | "folder" | "deep" | "shared-edit" | "shared-read" | "shared-child" | "shared-read-child") { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("baseline".into()) }
    async fn changes(&self, credentials: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        if root.join("discovery-denied").exists() { return Err(ProviderError::PermissionDenied("Fixture access revoked; data retained".into())); }
        let changes = if std::env::var_os("SYNCJETTY_OPENER_ROOT").is_some() {
            let entry = self.inspect(credentials, "nested").await?.entry;
            vec![MetadataChange { id: entry.id.clone(), entry: Some(entry), removed: false }]
        } else { vec![] };
        Ok(ChangesPage { changes, next_page: None, new_start: Some("caught-up".into()) })
    }
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        match self.0.fetch_add(1, Ordering::SeqCst) {
            0 => { cancel.cancelled().await; Err(ProviderError::Cancelled) },
            1 => Err(ProviderError::Unavailable),
            attempt => {
                let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
                let reconnect = root.join("authorization-revoked").exists();
                let _ = std::fs::remove_file(root.join("authorization-revoked"));
                let second_account = attempt > 2 && !reconnect;
                Ok((Identity { id: if second_account { "bob" } else { "alice" }.into(), email: if second_account { "bob@example.test" } else { "alice@example.test" }.into(), name: "名前-é-Alice".into(), root_id: "my-root".into() }, Credentials { access_token: "access".into(), refresh_token: "refresh".into() }))
            },
        }
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> {
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        if root.join("authorization-revoked").exists() { return Err(ProviderError::Unauthorized); }
        Ok(value.clone())
    }
    async fn download(&self, _: &Credentials, entry: &Entry, destination: &std::path::Path) -> Result<(), ProviderError> {
        if entry.id != "nested" {
            return Err(ProviderError::Configuration("This fixture only serves nested.txt".into()));
        }
        if self.1.fetch_add(1, Ordering::SeqCst) == 0 && !std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap()).join("remote-bytes").exists() {
            return Err(ProviderError::Unavailable);
        }
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        let bytes = std::fs::read(root.join("remote-bytes")).unwrap_or_else(|_| b"streamed bytes\0not metadata\n".to_vec());
        tokio::fs::write(destination, bytes).await
            .map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    async fn inspect(&self, _: &Credentials, entry_id: &str) -> Result<RemoteFile, ProviderError> {
        if matches!(entry_id, "shared-edit" | "shared-read" | "shared-child" | "shared-read-child" | "shared-file") {
            let (name, parent, writable, shared) = match entry_id {
                "shared-edit" => ("Shared writable", "outside-root", true, true),
                "shared-read" => ("Shared read-only", "outside-root", false, true),
                "shared-child" => ("Shared nested", "shared-edit", true, false),
                "shared-read-child" => ("Shared nested", "shared-read", false, false),
                _ => ("shared-note.txt", "shared-child", false, false),
            };
            let mut entry = shared_entry(entry_id, name, parent, writable, shared);
            if entry_id == "shared-file" { entry.mime_type = "text/plain".into(); }
            return Ok(RemoteFile { entry, revision: "shared-v1".into(), can_edit: writable, can_add_children: writable });
        }
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        if entry_id == "delete-me" {
            if root.join("deleted-remotely").exists() { return Err(ProviderError::NotFound); }
            return Ok(RemoteFile { entry: Entry { shortcut: None, id: entry_id.into(), name: "delete-me.txt".into(), mime_type: "text/plain".into(), parents: vec!["folder".into()], size: Some("24".into()), modified_time: None, version: Some("delete-v1".into()), content_revision: None, access: None }, revision: "delete-v1".into(), can_edit: true, can_add_children: false });
        }
        let deep_name = "long-breadcrumb-".repeat(40);
        let (name, parent, mime) = match entry_id {
            "my-root" => ("My Drive", "", "application/vnd.google-apps.folder"),
            "folder" => ("Documents", "my-root", "application/vnd.google-apps.folder"),
            "deep" => (deep_name.as_str(), "folder", "application/vnd.google-apps.folder"),
            "nested" => ("nested.txt", "folder", "text/plain"),
            _ => return Err(ProviderError::NotFound),
        };
        let version = std::fs::read_to_string(root.join("remote-version")).unwrap_or_else(|_| "fixture-v1".into());
        Ok(RemoteFile { entry: Entry { shortcut: None, id: entry_id.into(), name: name.into(), mime_type: mime.into(),
            parents: if parent.is_empty() { vec![] } else { vec![parent.into()] },
            size: (entry_id == "nested").then(|| std::fs::metadata(root.join("remote-bytes")).map_or(28, |metadata| metadata.len()).to_string()),
            modified_time: None, version: Some(version.clone()), content_revision: None, access: None }, revision: version, can_edit: true, can_add_children: true })
    }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &std::path::Path) -> Result<RemoteFile, ProviderError> {
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        if root.join("write-denied").exists() { return Err(ProviderError::PermissionDenied("Owner removed write permission; accepted bytes remain local".into())); }
        if !root.join("allow-upload").exists() { return Err(ProviderError::Unavailable); }
        let current = self.inspect(credentials, &request.entry.id).await?;
        if request.expected_revision.as_deref() != Some(current.revision.as_str()) { return Err(ProviderError::Conflict); }
        let bytes = tokio::fs::read(source).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        tokio::fs::write(root.join("remote-bytes"), bytes).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        tokio::fs::write(root.join("remote-version"), "fixture-v2").await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        self.inspect(credentials, &request.entry.id).await
    }
    async fn mutate_namespace(&self, credentials: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        if root.join("delete-denied").exists() { return Err(ProviderError::PermissionDenied("Owner removed permanent-delete permission; not trashed or unshared".into())); }
        let current = self.inspect(credentials, &expected.entry.id).await?;
        if current.revision != expected.revision { return Err(ProviderError::Conflict); }
        if desired.is_some() || expected.entry.id != "delete-me" { return Err(ProviderError::Configuration("Fixture only permits delete-me permanent deletion".into())); }
        std::fs::write(root.join("deleted-remotely"), b"permanent deletion confirmed").map_err(|error| ProviderError::Configuration(error.to_string()))?;
        std::fs::remove_file(root.join("remote-delete-bytes")).map_err(|error| ProviderError::Configuration(error.to_string()))?;
        Ok(None)
    }
    async fn list_shared(&self, _: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        Ok(Page { entries: vec![shared_entry("shared-edit", "Shared writable", "outside-root", true, true),
            shared_entry("shared-read", "Shared read-only", "outside-root", false, true)], next_page: None, incomplete: false })
    }
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        if matches!(folder, "shared-edit" | "shared-read" | "shared-child" | "shared-read-child") {
            let entries = if matches!(folder, "shared-child" | "shared-read-child") {
                let mut entry = shared_entry("shared-file", "shared-note.txt", folder, false, false);
                entry.mime_type = "text/plain".into();
                vec![entry]
            } else { vec![shared_entry(if folder == "shared-edit" { "shared-child" } else { "shared-read-child" }, "Shared nested", folder, folder == "shared-edit", false)] };
            return Ok(Page { entries, next_page: None, incomplete: false });
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let (id, name, mime, next) = if folder == "deep" { ("deep-first", "viewport-first.txt", "text/plain", None) }
            else if folder == "folder" { ("nested", "nested.txt", "text/plain", None) }
            else if page.is_some() { ("second", "second-page.txt", "text/plain", None) }
            else { ("folder", "Documents", "application/vnd.google-apps.folder", Some("page-2".into())) };
        let mut entries = vec![Entry { shortcut: None, id: id.into(), name: name.into(), mime_type: mime.into(), parents: vec![folder.into()], size: match id { "nested" => Some("28".into()), "second" => Some("17".into()), _ => None }, modified_time: None, version: Some("fixture-v1".into()), content_revision: None, access: None }];
        if id == "nested" {
            entries[0] = self.inspect(credentials, id).await?.entry;
        }
        if folder == "folder" {
            entries.push(Entry { shortcut: None, id: "deep".into(), name: "long-breadcrumb-".repeat(40), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![folder.into()], size: None, modified_time: None, version: Some("fixture-v1".into()), content_revision: None, access: None });
            let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
            if root.join("recovery-fixture").exists() && !root.join("deleted-remotely").exists() { entries.push(self.inspect(credentials, "delete-me").await?.entry); }
        } else if folder == "deep" {
            entries.push(Entry { shortcut: None, id: "deep-second".into(), name: "viewport-second.txt".into(), mime_type: "text/plain".into(), parents: vec![folder.into()], size: None, modified_time: None, version: Some("fixture-v1".into()), content_revision: None, access: None });
        }
        Ok(Page { entries, next_page: next, incomplete: false })
    }
}

fn shared_entry(id: &str, name: &str, parent: &str, writable: bool, shared_with_me: bool) -> Entry {
    Entry { shortcut: None, id: id.into(), name: name.into(), mime_type: "application/vnd.google-apps.folder".into(),
        parents: vec![parent.into()], size: None, modified_time: None, version: Some("shared-v1".into()), content_revision: None,
        access: Some(EntryAccess { shared_with_me, owners: vec!["owner@example.test".into()], can_edit: writable, can_add_children: writable }) }
}

#[tokio::test]
async fn keyboard_onboarding_browsing_and_restart_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_TEST_TUI_CHILD").is_some() {
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(DriveFixture(AtomicUsize::new(0), AtomicUsize::new(0))), credentials: Arc::new(Keyring::default()) }).unwrap();
        let serve = tokio::spawn(daemon.serve(engine));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        // Closing the interface must leave controls usable until daemon shutdown.
        assert!(!ipc::Client::new().unwrap().request(Command::Snapshot).await.unwrap().authorizing);
        serve.abort();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python").arg("tests/support/tui.py")
        .arg(std::env::current_exe().unwrap()).arg(temp.path())
        .env("SYNCJETTY_TEST_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert_eq!(std::fs::read(temp.path().join("populated/keep.txt")).unwrap(), b"untouched user contents");
}

struct SharedDriveFixture;
impl SharedDriveFixture {
    fn root() -> std::path::PathBuf { std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap().into() }
    fn entry(id: &str, name: &str, parent: &str) -> Entry {
        Entry { shortcut: None, id: id.into(), name: name.into(), mime_type: "application/vnd.google-apps.folder".into(),
            parents: if parent.is_empty() { vec![] } else { vec![parent.into()] }, size: None,
            modified_time: None, version: Some("v1".into()), content_revision: None, access: None }
    }
}
#[async_trait]
impl Drive for SharedDriveFixture {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        Ok((Identity { id: "workspace".into(), email: "workspace@example.test".into(), name: "Workspace user".into(), root_id: "my-root".into() },
            Credentials { access_token: "access".into(), refresh_token: "refresh".into() }))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { Ok(credentials.clone()) }
    async fn verify_scope(&self, _: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if matches!(folder, "my-root" | "team-stable-id" | "project" | "personal") { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn list(&self, _: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        Ok(Page { entries: if folder == "my-root" { vec![Self::entry("personal", "Personal documents", "my-root")] } else { vec![] }, next_page: None, incomplete: false })
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("personal-cursor".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("personal-cursor".into()) })
    }
    async fn shared_drives(&self, _: &Credentials, _: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        if Self::root().join("membership-denied").exists() { return Err(ProviderError::PermissionDenied("Workspace membership check denied".into())); }
        Ok(SharedDrivesPage { drives: vec![SharedDrive { id: "team-stable-id".into(), name: "Research Workspace".into(), available: true,
            last_success: None, error: None }], next_page: None })
    }
    async fn list_in_drive(&self, credentials: &Credentials, folder: &str, page: Option<&str>, drive: Option<&str>) -> Result<Page, ProviderError> {
        if drive.is_none() { return self.list(credentials, folder, page).await; }
        assert_eq!(drive, Some("team-stable-id"));
        assert!(matches!(folder, "team-stable-id" | "project"));
        if Self::root().join("drive-denied").exists() { return Err(ProviderError::PermissionDenied("Workspace files access denied".into())); }
        Ok(Page { entries: if folder == "team-stable-id" { vec![Self::entry("project", "Shared project", folder)] } else { vec![] }, next_page: None, incomplete: false })
    }
    async fn start_drive_changes(&self, credentials: &Credentials, drive: Option<&str>) -> Result<String, ProviderError> {
        if drive.is_none() { return self.start_changes(credentials).await; }
        assert_eq!(drive, Some("team-stable-id"));
        Ok("team-cursor".into())
    }
    async fn drive_changes(&self, credentials: &Credentials, cursor: &str, drive: Option<&str>) -> Result<ChangesPage, ProviderError> {
        if drive.is_none() { return self.changes(credentials, cursor).await; }
        assert_eq!(drive, Some("team-stable-id"));
        if Self::root().join("drive-denied").exists() { return Err(ProviderError::PermissionDenied("Workspace files access denied".into())); }
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("team-cursor".into()) })
    }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        let (name, parent) = match id {
            "my-root" => ("My Drive", ""),
            "team-stable-id" => ("Research Workspace", ""),
            "project" => ("Shared project", "team-stable-id"),
            "personal" => ("Personal documents", "my-root"),
            _ => return Err(ProviderError::NotFound),
        };
        if matches!(id, "team-stable-id" | "project") && Self::root().join("drive-denied").exists() {
            return Err(ProviderError::PermissionDenied("Workspace files access denied".into()));
        }
        Ok(RemoteFile { entry: Self::entry(id, name, parent), revision: "v1".into(), can_edit: false, can_add_children: false })
    }
}

#[tokio::test]
async fn shared_drive_navigation_and_retained_status_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_TEST_SHARED_TUI_CHILD").is_some() {
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(SharedDriveFixture), credentials: Arc::new(Keyring::default()) }).unwrap();
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if !engine.command(Command::Snapshot).await.unwrap().accounts.is_empty() { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let mount = SharedDriveFixture::root().join("mount");
        std::fs::create_dir(&mount).unwrap();
        engine.command(Command::Activate { account_id: "workspace".into(), mount_path: mount, cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
        let serve = tokio::spawn(daemon.serve(engine.clone()));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        assert!(engine.shutdown().await);
        serve.abort();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let script = r#"
import errno, fcntl, os, pathlib, pty, re, select, signal, struct, subprocess, sys, termios, time
root = pathlib.Path(sys.argv[2])
runtime = root / 'runtime'
runtime.mkdir(mode=0o700)
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 45, 180, 0, 0))
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / 'state'), SYNCJETTY_OPENER_ROOT=str(root))
process = subprocess.Popen([sys.argv[1], '--exact', 'shared_drive_navigation_and_retained_status_on_real_terminal', '--nocapture'], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
os.close(slave)
buffer = b''
def expect(text, regex=False):
    global buffer
    needle = re.compile(text.encode() if regex else re.escape(text.encode()))
    deadline = time.monotonic() + 3
    while not needle.search(buffer):
        if time.monotonic() >= deadline:
            raise AssertionError('Missing ' + repr(text) + '\\n' + buffer.decode(errors='replace'))
        if select.select([master], [], [], .05)[0]:
            try: part = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO: part = b''
                else: raise
            if not part: raise AssertionError('TUI exited: ' + buffer.decode(errors='replace'))
            buffer += part
    match = needle.search(buffer)
    buffer = buffer[match.end():]
    return match.group()
def key(data):
    global buffer
    buffer = b''
    while select.select([master], [], [], 0)[0]: os.read(master, 65536)
    os.write(master, data)
try:
    expect('g Shared Drives')
    expect('Personal documents')
    key(b'g')
    expect('Shared Drive: Research Workspace')
    expect('Stable drive ID: team-stable-id | available: true')
    expect(r'Membership last successful check \(Unix seconds\): [0-9]+', regex=True)
    key(b'\r')
    expect('Shared project')
    root_check = expect(r'Drive root listing last successful check \(Unix seconds\): [0-9]+', regex=True)
    expect('Capabilities: not inspected; no permission assumptions')
    expect('Permissions are capability-based, not guessed membership roles')
    (root / 'drive-denied').touch()
    key(b'f')
    expect('Drive error: Permission denied: Workspace files access denied')
    expect(root_check.decode())
    expect('Shared project')
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack('HHHH', 12, 120, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
    expect('Shared Drive: Research Workspace')
    expect('Stable drive ID: team-stable-id | available: true')
    expect('Drive error: Permission denied: Workspace files access denied')
    expect('Shared project')
    (root / 'membership-denied').touch()
    key(b'\x7f')
    expect('Stable drive ID: team-stable-id | available: true')
    key(b'f')
    expect('Membership error: Permission denied: Workspace membership check denied')
    expect('Research Workspace')
    key(b'\x7f')
    expect('Personal documents')
    key(b'q')
    assert process.wait(timeout=3) == 0
finally:
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
    os.close(master)
"#;
    let output = Process::new("python").arg("-c").arg(script).arg(std::env::current_exe().unwrap()).arg(temp.path())
        .env("SYNCJETTY_TEST_SHARED_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

#[test]
fn shared_folders_on_real_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python").arg("tests/support/shared_folders.py")
        .arg(std::env::current_exe().unwrap()).arg(temp.path())
        .env("SYNCJETTY_TEST_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

#[tokio::test]
async fn pending_namespace_intent_is_visible_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_NAMESPACE_TUI_CHILD").is_some() {
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(DriveFixture(AtomicUsize::new(2), AtomicUsize::new(0))), credentials: Arc::new(Keyring::default()) }).unwrap();
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while engine.command(Command::Snapshot).await.unwrap().accounts.is_empty() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
        }).await.unwrap();
        engine.command(Command::Activate { account_id: "alice".into(), mount_path: std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap()).join("mount"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
        engine.command(Command::Browse { account_id: "alice".into(), folder_id: "my-root".into(), more: false }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !engine.command(Command::Snapshot).await.unwrap().accounts[0].listings.iter().any(|listing| listing.folder_id == "my-root" && listing.entries.iter().any(|entry| entry.id == "folder")) { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
        }).await.unwrap();
        engine.command(Command::Browse { account_id: "alice".into(), folder_id: "folder".into(), more: false }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !engine.command(Command::Snapshot).await.unwrap().accounts[0].listings.iter().any(|listing| listing.folder_id == "folder" && listing.state == Discovery::Complete) { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
        }).await.unwrap();
        engine.command(Command::RenameLocal { account_id: "alice".into(), entry_id: "nested".into(), parent_id: "folder".into(), name: "renamed-offline.txt".into(), replace: false }).await.unwrap();
        let serve = tokio::spawn(daemon.serve(engine.clone()));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        assert!(engine.shutdown().await); serve.abort(); return;
    }
    let temp = tempfile::tempdir().unwrap();
    let script = r#"
import errno, fcntl, os, pathlib, pty, select, signal, struct, subprocess, sys, termios, time
root = pathlib.Path(sys.argv[2]); runtime = root / 'runtime'; runtime.mkdir(mode=0o700)
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 45, 180, 0, 0))
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / 'state'), SYNCJETTY_OPENER_ROOT=str(root))
process = subprocess.Popen([sys.argv[1], '--exact', 'pending_namespace_intent_is_visible_on_real_terminal', '--nocapture'], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
os.close(slave); buffer = b''
try:
    deadline = time.monotonic() + 8
    while b'Pending namespace changes' not in buffer or b'renamed-offline.txt' not in buffer:
        if time.monotonic() > deadline: raise AssertionError(buffer.decode(errors='replace'))
        if select.select([master], [], [], .05)[0]:
            try: part = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO: part = b''
                else: raise
            if not part: raise AssertionError(buffer.decode(errors='replace'))
            buffer += part
    os.write(master, b'q'); assert process.wait(timeout=5) == 0
finally:
    if process.poll() is None: os.killpg(process.pid, signal.SIGKILL); process.wait()
    os.close(master)
"#;
    let output = Process::new("python").arg("-c").arg(script).arg(std::env::current_exe().unwrap()).arg(temp.path()).env("SYNCJETTY_NAMESPACE_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

#[tokio::test]
async fn permission_blocked_pending_work_recovers_after_restart_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_RECOVERY_TUI_CHILD").is_some() {
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(DriveFixture(AtomicUsize::new(2), AtomicUsize::new(1))), credentials: Arc::new(Keyring::default()) }).unwrap();
        if engine.command(Command::Snapshot).await.unwrap().accounts.is_empty() {
            engine.command(Command::Connect { reconnect: None }).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while engine.command(Command::Snapshot).await.unwrap().accounts.is_empty() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
            }).await.unwrap();
            engine.command(Command::Activate { account_id: "alice".into(), mount_path: root.join("mount"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
            for folder in ["my-root", "folder"] {
                engine.command(Command::Browse { account_id: "alice".into(), folder_id: folder.into(), more: false }).await.unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    while !engine.command(Command::Snapshot).await.unwrap().accounts[0].listings.iter().any(|listing| listing.folder_id == folder && !matches!(listing.state, Discovery::Loading | Discovery::NotStarted)) { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
                }).await.unwrap();
            }
        } else {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            assert!(snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "nested" && matches!(upload.state, UploadState::Failed(_))));
            assert!(snapshot.accounts[0].namespace_changes.iter().any(|change| change.entry_id == "delete-me" && change.desired.is_none() && change.error.is_some()));
        }
        let serve = tokio::spawn(daemon.serve(engine.clone()));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        if root.join("recovered").exists() {
            assert!(snapshot.accounts[0].namespace_changes.is_empty());
            assert!(snapshot.accounts[0].uploads.iter().all(|upload| matches!(upload.state, UploadState::Uploaded) && upload.committed_generation == upload.generation));
            assert!(snapshot.accounts[0].conflicts.is_empty());
        } else {
            assert!(snapshot.accounts[0].uploads.iter().any(|upload| upload.write_denied));
            assert!(snapshot.accounts[0].namespace_changes.iter().any(|change| change.entry_id == "delete-me" && change.desired.is_none()));
            assert!(!snapshot.accounts[0].listings.iter().flat_map(|listing| &listing.entries).any(|entry| entry.id == "delete-me"));
        }
        assert!(engine.shutdown().await);
        serve.abort();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let script = r#"
import errno, fcntl, os, pathlib, pty, select, signal, struct, subprocess, sys, termios, time
root = pathlib.Path(sys.argv[2]); runtime = root / 'runtime'; runtime.mkdir(mode=0o700)
for marker in ['recovery-fixture', 'write-denied', 'delete-denied', 'allow-upload']: (root / marker).touch()
original = b'remote original bytes\n'; local = b'accepted pending bytes\x00preserved across restart\n'; deleted = b'keep until authorized\n'
(root / 'remote-bytes').write_bytes(original); (root / 'remote-delete-bytes').write_bytes(deleted)
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / 'state'), SYNCJETTY_OPENER_ROOT=str(root))
def launch():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 150, 0, 0))
    process = subprocess.Popen([sys.argv[1], '--exact', 'permission_blocked_pending_work_recovers_after_restart_on_real_terminal', '--nocapture'], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
    os.close(slave); return master, process
master, process = launch(); buffer = b''
def expect(text):
    global buffer
    needle = text.encode(); deadline = time.monotonic() + 8
    while needle not in buffer:
        if time.monotonic() > deadline: raise AssertionError('Missing ' + repr(text) + '\n' + buffer.decode(errors='replace'))
        if select.select([master], [], [], .05)[0]:
            try: part = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO: part = b''
                else: raise
            if not part: raise AssertionError('Child exited: ' + buffer.decode(errors='replace'))
            buffer += part
    buffer = buffer[buffer.index(needle) + len(needle):]
def key(data):
    global buffer
    while select.select([master], [], [], 0)[0]: os.read(master, 65536)
    buffer = b''; os.write(master, data)
def close():
    key(b'q'); assert process.wait(timeout=5) == 0; os.close(master)
def resize(rows, columns):
    global buffer
    buffer = b''; fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0)); os.killpg(process.pid, signal.SIGWINCH)
try:
    expect('Mounted - U safely unmounts'); expect('Documents')
    path = root / 'mount' / 'Documents' / 'nested.txt'
    assert path.read_bytes() == original
    with path.open('wb') as saved:
        saved.write(local); saved.flush(); os.fsync(saved.fileno())
    (root / 'mount' / 'Documents' / 'delete-me.txt').unlink()
    key(b'P'); expect('PENDING WORK'); expect('alice@example.test'); expect('stable account ID: alice')
    expect('Item: nested.txt | stable item ID: nested'); expect('Requested action: WRITE contents')
    expect('Owner removed write permission'); expect('Remote completion is NOT confirmed')
    expect('s revalidates current access and remote state'); expect('r reconnect is only for account authorization, not item permissions')
    key(b'r'); expect('Reconnect is only for authorization')
    key(b'\x1b[B'); expect('Item: delete-me.txt | stable item ID: delete-me')
    expect('Requested action: PERMANENT DELETE; locally hidden, NOT confirmed deleted remotely')
    expect('Owner removed permanent-delete permission')
    assert not (root / 'mount' / 'Documents' / 'delete-me.txt').exists()
    assert (root / 'remote-delete-bytes').read_bytes() == deleted
    assert (root / 'remote-bytes').read_bytes() == original
    assert path.read_bytes() == local
    key(b's'); expect('Owner removed permanent-delete permission')
    close(); master, process = launch(); buffer = b''
    expect('alice@example.test'); key(b'M'); expect('Mounted - U safely unmounts')
    assert path.read_bytes() == local
    key(b'P'); expect('Item: nested.txt | stable item ID: nested'); expect('Owner removed write permission')
    resize(8, 60); expect('PENDING WORK')
    key(b'\x1b[F'); expect('r reconnect is only for account authorization')
    key(b'\x1b[H'); expect('alice@example.test')
    key(b'\x1b[B'); expect('delete-me.txt'); key(b'\x1b[6~'); expect('not trashed or unshared')
    resize(40, 150); key(b'\x1b[H'); expect('Item: delete-me.txt | stable item ID: delete-me')
    expect('Owner removed permanent-delete permission')
    (root / 'write-denied').unlink(); (root / 'delete-denied').unlink()
    key(b's'); expect('No pending work')
    assert (root / 'remote-bytes').read_bytes() == local
    assert (root / 'deleted-remotely').read_bytes() == b'permanent deletion confirmed'
    assert not (root / 'remote-delete-bytes').exists()
    assert path.read_bytes() == local
    (root / 'recovered').touch(); close()
finally:
    if process.poll() is None: os.killpg(process.pid, signal.SIGKILL); process.wait()
"#;
    let output = Process::new("python").arg("-c").arg(script).arg(std::env::current_exe().unwrap()).arg(temp.path()).env("SYNCJETTY_RECOVERY_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

struct AccountKeyring;
impl CredentialStore for AccountKeyring {
    fn remove(&self, account: &str) -> anyhow::Result<()> {
        match std::fs::remove_file(AccountsDrive::root().join(format!("credentials-{account}"))) { Ok(()) => {}, Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}, Err(error) => return Err(error.into()) }
        std::fs::File::open(AccountsDrive::root())?.sync_all()?; Ok(())
    }
    fn load(&self, account: &str) -> anyhow::Result<Credentials> {
        let token = std::fs::read_to_string(AccountsDrive::root().join(format!("credentials-{account}")))?;
        Ok(Credentials { access_token: token.clone(), refresh_token: token })
    }
    fn save(&self, account: &str, value: &Credentials) -> anyhow::Result<()> {
        Ok(std::fs::write(AccountsDrive::root().join(format!("credentials-{account}")), &value.refresh_token)?)
    }
}

struct AccountsDrive;
impl AccountsDrive {
    fn root() -> std::path::PathBuf { std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap().into() }
    fn entry(id: &str) -> Entry {
        Entry { shortcut: None, id: id.into(), name: match id { "same-root" => "My Drive", "same-folder" => "Same folder", _ => "same.txt" }.into(),
            mime_type: if id == "same-file" { "text/plain" } else { "application/vnd.google-apps.folder" }.into(),
            parents: match id { "same-root" => vec![], "same-folder" => vec!["same-root".into()], _ => vec!["same-folder".into()] },
            size: Some("16".into()), modified_time: None, version: Some("same-version".into()), content_revision: None, access: None }
    }
}
#[async_trait]
impl Drive for AccountsDrive {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let account = std::fs::read_to_string(Self::root().join("browser-account")).unwrap();
        let _ = std::fs::remove_file(Self::root().join(format!("revoked-{account}")));
        Ok((Identity { id: account.clone(), email: format!("{account}@example.test"), name: if account == "account-4" { "Long account name ".repeat(90) } else { "Same account name".into() }, root_id: "same-root".into() },
            Credentials { access_token: account.clone(), refresh_token: account }))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> {
        if Self::root().join(format!("revoked-{}", credentials.access_token)).exists() { Err(ProviderError::Unauthorized) }
        else { Ok(credentials.clone()) }
    }
    async fn verify_scope(&self, _: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if matches!(folder, "same-root" | "same-folder") { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("same-cursor".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("same-cursor".into()) })
    }
    async fn list(&self, _: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        Ok(Page { entries: vec![Self::entry(if folder == "same-root" { "same-folder" } else { "same-file" })], next_page: None, incomplete: false })
    }
    async fn list_shared(&self, _: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        Ok(Page { entries: vec![], next_page: None, incomplete: false })
    }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        Ok(RemoteFile { entry: Self::entry(id), revision: "same-version".into(), can_edit: true, can_add_children: true })
    }
    async fn download(&self, credentials: &Credentials, _: &Entry, destination: &std::path::Path) -> Result<(), ProviderError> {
        tokio::fs::write(destination, format!("{} bytes\n", credentials.access_token)).await.map_err(|error| ProviderError::Configuration(error.to_string()))
    }
}

#[tokio::test]
async fn four_accounts_are_independent_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_TEST_ACCOUNTS_TUI_CHILD").is_some() {
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(AccountsDrive), credentials: Arc::new(AccountKeyring) }).unwrap();
        let serve = tokio::spawn(daemon.serve(engine.clone()));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        assert!(engine.shutdown().await);
        serve.abort();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python").arg("tests/support/accounts.py").arg(std::env::current_exe().unwrap()).arg(temp.path())
        .env("SYNCJETTY_TEST_ACCOUNTS_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

struct PinsDrive;
impl PinsDrive {
    fn root() -> std::path::PathBuf { std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap().into() }
    fn entry(id: &str) -> Entry {
        Entry { id: id.into(), name: match id { "my-root" => "My Drive".into(), "file" => format!("{}-offline.txt", "資料é".repeat(25)), "doc" | "nested-doc" => "Browser document".into(), "folder" => "Folder".into(), "blocked" => "Restricted folder".into(), "nested" => "nested.txt".into(), id if id.starts_with("native-") => id.into(), _ => "Shortcut".into() },
            mime_type: if id.starts_with("native-") { "application/vnd.google-apps.document" } else { match id { "my-root" | "folder" | "blocked" => "application/vnd.google-apps.folder", "doc" | "nested-doc" => "application/vnd.google-apps.document", "link" => "application/vnd.google-apps.shortcut", _ => "text/plain" } }.into(),
            parents: if id == "my-root" { vec![] } else if matches!(id, "nested" | "nested-doc" | "blocked") || id.starts_with("native-") { vec!["folder".into()] } else { vec!["my-root".into()] }, size: matches!(id, "file" | "nested").then(|| "12".into()),
            modified_time: None, version: Some("v1".into()), content_revision: None, access: None,
            shortcut: (id == "link").then(|| ShortcutDetails { target_id: "file".into(), target_mime_type: "text/plain".into(), target_resource_key: None }) }
    }
}
#[async_trait]
impl Drive for PinsDrive {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        Ok((Identity { id: "alice".into(), email: "alice@example.test".into(), name: "Alice".into(), root_id: "my-root".into() }, Credentials { access_token: "access".into(), refresh_token: "refresh".into() }))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { Ok(credentials.clone()) }
    async fn verify_scope(&self, _: &Credentials, _: &str) -> Result<(), ProviderError> { Ok(()) }
    async fn list(&self, _: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        if folder == "blocked" { return Err(ProviderError::PermissionDenied("Restricted descendants unavailable; owner must restore access".into())); }
        let mut entries: Vec<_> = match folder { "my-root" => ["file", "doc", "folder", "link"].into_iter().map(Self::entry).collect(), "folder" => ["nested", "nested-doc", "blocked"].into_iter().map(Self::entry).collect(), _ => vec![] };
        if folder == "folder" { entries.extend((0..12).map(|index| Self::entry(&format!("native-{index:02}")))); }
        Ok(Page { entries, next_page: None, incomplete: false })
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("cursor".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> { Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("cursor".into()) }) }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        let mut entry = Self::entry(id);
        let revision = std::fs::read_to_string(Self::root().join("pin-version")).unwrap_or_else(|_| "v1".into());
        entry.version = Some(revision.clone());
        Ok(RemoteFile { entry, revision, can_edit: true, can_add_children: true })
    }
    async fn shortcut_target(&self, _: &Credentials, _: &Entry) -> Result<Entry, ProviderError> { Ok(Self::entry("file")) }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &std::path::Path) -> Result<RemoteFile, ProviderError> {
        let bytes = tokio::fs::read(source).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        tokio::fs::write(Self::root().join("pin-uploaded"), bytes).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        tokio::fs::write(Self::root().join("pin-version"), "v2").await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        self.inspect(credentials, &request.entry.id).await
    }
    async fn download(&self, _: &Credentials, _: &Entry, destination: &std::path::Path) -> Result<(), ProviderError> {
        if Self::root().join("download-fail").exists() { return Err(ProviderError::PermissionDenied(format!("Fixture download denied: {}", "所有者がアクセスを拒否しました; permission revoked; ".repeat(12)))); }
        tokio::fs::write(destination, b"hello").await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        while !Self::root().join("download-finish").exists() { tokio::time::sleep(std::time::Duration::from_millis(20)).await; }
        tokio::fs::write(destination, b"hello world\n").await.map_err(|error| ProviderError::Configuration(error.to_string()))
    }
}

#[tokio::test]
async fn ordinary_file_pins_and_unsupported_types_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_PINS_TUI_CHILD").is_some() {
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(PinsDrive), credentials: Arc::new(Keyring::default()) }).unwrap();
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while engine.command(Command::Snapshot).await.unwrap().accounts.is_empty() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
        }).await.unwrap();
        engine.command(Command::Activate { account_id: "alice".into(), mount_path: PinsDrive::root().join("mount"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
        engine.command(Command::Browse { account_id: "alice".into(), folder_id: "my-root".into(), more: false }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !engine.command(Command::Snapshot).await.unwrap().accounts[0].listings.iter().any(|listing| listing.folder_id == "my-root" && listing.state == Discovery::Complete) { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
        }).await.unwrap();
        engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
        let serve = tokio::spawn(daemon.serve(engine.clone()));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        let account = engine.command(Command::Snapshot).await.unwrap().accounts.remove(0);
        assert!(account.pins.is_empty());
        assert!(account.pinned_shortcuts.is_empty());
        assert!(engine.shutdown().await);
        serve.abort();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let script = r#"
import errno, fcntl, os, pathlib, pty, select, signal, struct, subprocess, sys, termios, time
root = pathlib.Path(sys.argv[2]); runtime = root / 'runtime'; runtime.mkdir(mode=0o700)
(root / 'download-fail').touch()
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 65, 220, 0, 0))
env = dict(os.environ, XDG_RUNTIME_DIR=str(runtime), XDG_STATE_HOME=str(root / 'state'), SYNCJETTY_OPENER_ROOT=str(root))
process = subprocess.Popen([sys.argv[1], '--exact', 'ordinary_file_pins_and_unsupported_types_on_real_terminal', '--nocapture'], stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
os.close(slave)
def expect(*texts):
    buffer = b''; deadline = time.monotonic() + 10
    while not all(text.encode() in buffer for text in texts):
        if time.monotonic() > deadline: raise AssertionError(repr(texts) + '\n' + buffer.decode(errors='replace'))
        if select.select([master], [], [], .05)[0]:
            try: part = os.read(master, 65536)
            except OSError as error:
                if error.errno == errno.EIO: part = b''
                else: raise
            if not part: raise AssertionError(buffer.decode(errors='replace'))
            buffer += part
def key(value): os.write(master, value)
def resize(rows, columns):
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0))
    os.killpg(process.pid, signal.SIGWINCH)
try:
    expect('cloud-only | p pin offline')
    key(b'p'); expect('pinned: queued for offline download')
    key(b'A'); expect('Pinned items: 1 | queued: 1')
    key(b'A'); expect('pinned: queued for offline download')
    resize(24, 72)
    expect('p pin/unpin/retry | u unpin', 'pinned: queued for offline download', '資料é資料é')
    key(b'\x1b[B'); expect('Google Docs browser link')
    key(b'\x1b[A'); expect('pinned: queued for offline download')
    key(b'o'); expect('pinned: error | p retry | u unpin', 'p pin/unpin/retry | u unpin')
    (root / 'download-fail').unlink()
    key(b'p'); expect('pinned: downloading 5/12 bytes')
    (root / 'download-finish').touch(); expect('pinned: available offline (12 bytes)', 'p pin/unpin/retry | u unpin')
    resize(65, 220)
    expect('pinned: available offline (12 bytes)')
    key(b'A'); expect('available offline: 1 | errors: 0')
    key(b'Ao'); expect('pinned: available offline (12 bytes)')
    path = root / 'mount' / (('資料é' * 25) + '-offline.txt')
    with path.open('wb') as saved:
        saved.write(b'edited bytes'); saved.flush(); os.fsync(saved.fileno())
    expect('pinned: available offline (12 bytes) | p unpin | Pending upload - local save retained')
    key(b'o'); expect('pinned: available offline (12 bytes) | p unpin | Uploaded - cloud confirmed')
    assert (root / 'pin-uploaded').read_bytes() == b'edited bytes'
    key(b'p'); expect('Uploaded - cloud confirmed')
    key(b'\x1b[Bp'); expect('Google-native documents are browser-only; offline file pinning is not supported')
    key(b'\x1b[Bp'); expect('pinned: error', '1/1 ordinary files available', '12 bytes downloaded', 'p retry | u unpin')
    key(b'p'); expect('pinned: error', '1/1 ordinary files available')
    resize(24, 72); expect('P details')
    key(b'P'); expect('PENDING WORK / OFFLINE PINS', 'Offline pin | stable item ID: folder', 'Exception | entry ID: native-', 'Native Google document: browser only, not available offline')
    key(b'\x1b[F'); expect('Exception | entry ID: blocked', 'Storage or access is uncertain; offline availability incomplete', 'Exception | entry ID: nested-doc', 'Native Google document: browser only, not available offline')
    key(b'P'); expect('P details')
    resize(65, 220); expect('1/1 ordinary files available')
    key(b'o'); expect('Work offline - o reconnects network')
    assert (root / 'mount' / 'Folder' / 'nested.txt').read_bytes() == b'hello world\n'
    key(b'u'); expect('folder | p pin offline recursively')
    key(b'o\x1b[Bp'); expect('1/1 ordinary files available', 'discovery complete', 'pinned: available offline')
    key(b'u'); expect('Enter follows; p pins target')
    key(b'q'); assert process.wait(timeout=5) == 0
finally:
    if process.poll() is None: os.killpg(process.pid, signal.SIGKILL); process.wait()
    os.close(master)
"#;
    let output = Process::new("python").arg("-c").arg(script).arg(std::env::current_exe().unwrap()).arg(temp.path()).env("SYNCJETTY_PINS_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

struct ControlsDrive;
#[async_trait]
impl Drive for ControlsDrive {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        AccountsDrive.authorize(cancel).await
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { Ok(credentials.clone()) }
    async fn verify_scope(&self, _: &Credentials, _: &str) -> Result<(), ProviderError> { Ok(()) }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("controls-cursor".into()) }
    async fn changes(&self, credentials: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        let root = AccountsDrive::root();
        let account = &credentials.access_token;
        let calls = root.join(format!("checks-{account}"));
        let count = std::fs::read_to_string(&calls).unwrap_or_default().parse::<usize>().unwrap_or(0);
        std::fs::write(calls, (count + 1).to_string()).unwrap();
        while root.join(format!("hold-{account}")).exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        if root.join(format!("fail-{account}")).exists() {
            return Err(ProviderError::PermissionDenied("Fixture access denied; restore permission and retry".into()));
        }
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("controls-cursor".into()) })
    }
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        AccountsDrive.list(credentials, folder, page).await
    }
    async fn list_shared(&self, credentials: &Credentials, page: Option<&str>) -> Result<Page, ProviderError> {
        AccountsDrive.list_shared(credentials, page).await
    }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        AccountsDrive.inspect(credentials, id).await
    }
}

#[tokio::test]
async fn pause_offline_and_sync_are_independent_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_TEST_CONTROLS_TUI_CHILD").is_some() {
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(ControlsDrive), credentials: Arc::new(AccountKeyring) }).unwrap();
        let serve = tokio::spawn(daemon.serve(engine.clone()));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        assert!(engine.shutdown().await);
        serve.abort();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python").arg("tests/support/controls.py").arg(std::env::current_exe().unwrap()).arg(temp.path())
        .env("SYNCJETTY_TEST_CONTROLS_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

struct SearchDrive;
impl SearchDrive {
    fn entry(id: &str) -> Entry {
        let mut entry = AccountsDrive::entry("same-file");
        entry.id = id.into();
        entry.parents = vec!["same-root".into()];
        entry.name = match id { "doc" => "Browser search document", "readonly" => "Shared search report.txt", _ => "same search.txt" }.into();
        if id == "doc" { entry.mime_type = "application/vnd.google-apps.document".into(); }
        if id == "readonly" { entry.access = Some(EntryAccess { shared_with_me: true, owners: vec!["owner@example.test".into()], can_edit: false, can_add_children: false }); }
        if id == "same-root" || id == "unavailable" {
            entry.name = if id == "same-root" { "My Drive" } else { "Unavailable metadata" }.into();
            entry.mime_type = "application/vnd.google-apps.folder".into();
            entry.parents = if id == "same-root" { vec![] } else { vec!["same-root".into()] };
            entry.size = None;
        }
        entry
    }
}
#[async_trait]
impl Drive for SearchDrive {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { AccountsDrive.authorize(cancel).await }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { AccountsDrive.refresh(credentials).await }
    async fn verify_scope(&self, _: &Credentials, _: &str) -> Result<(), ProviderError> { Ok(()) }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("cursor".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        if AccountsDrive::root().join("removed").exists() {
            return Ok(ChangesPage { changes: vec![MetadataChange { id: "same-file".into(), removed: true, entry: Some(Self::entry("same-file")) }], next_page: None, new_start: Some("cursor".into()) });
        }
        let changes = if AccountsDrive::root().join("renamed").exists() {
            let mut entry = Self::entry("same-file"); entry.name = "renamed search.txt".into();
            vec![MetadataChange { id: "same-file".into(), removed: false, entry: Some(entry) }]
        } else { vec![] };
        Ok(ChangesPage { changes, next_page: None, new_start: Some("cursor".into()) })
    }
    async fn list(&self, _: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        if folder == "unavailable" { return Err(ProviderError::PermissionDenied("Search fixture metadata unavailable".into())); }
        Ok(Page { entries: ["same-file", "doc", "readonly", "unavailable"].into_iter().map(Self::entry).collect(), next_page: None, incomplete: false })
    }
    async fn list_shared(&self, _: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> { Ok(Page { entries: vec![], next_page: None, incomplete: false }) }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        Ok(RemoteFile { entry: Self::entry(id), revision: "same-version".into(), can_edit: id != "readonly", can_add_children: false })
    }
    async fn native_document(&self, _: &Credentials, id: &str) -> Result<Entry, ProviderError> {
        Ok(Self::entry(id))
    }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &std::path::Path) -> Result<(), ProviderError> {
        if AccountsDrive::root().join("deny-download").exists() { return Err(ProviderError::PermissionDenied("Search download access revoked by owner".into())); }
        std::fs::write(AccountsDrive::root().join(format!("downloaded-{}-{}", credentials.access_token, entry.id)), b"download observed").unwrap();
        AccountsDrive.download(credentials, entry, destination).await
    }
}

#[tokio::test]
async fn cross_account_filename_search_on_real_terminal() {
    if std::env::var_os("SYNCJETTY_SEARCH_TUI_CHILD").is_some() {
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = Engine::open(daemon.state_path(), Dependencies { drive: Arc::new(SearchDrive), credentials: Arc::new(AccountKeyring) }).unwrap();
        for number in 1..=2 {
            let id = format!("account-{number}");
            std::fs::write(AccountsDrive::root().join("browser-account"), &id).unwrap();
            engine.command(Command::Connect { reconnect: None }).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while engine.command(Command::Snapshot).await.unwrap().accounts.len() < number { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
            }).await.unwrap();
            engine.command(Command::Activate { account_id: id.clone(), mount_path: AccountsDrive::root().join(format!("mount-{number}")), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
            engine.command(Command::Browse { account_id: id.clone(), folder_id: "same-root".into(), more: false }).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while !engine.command(Command::Snapshot).await.unwrap().accounts[number - 1].listings.iter().any(|listing| listing.folder_id == "same-root" && listing.state == Discovery::Complete) { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
            }).await.unwrap();
        }
        engine.command(Command::SetOffline { account_id: "account-2".into(), offline: true }).await.unwrap();
        engine.command(Command::Browse { account_id: "account-1".into(), folder_id: "unavailable".into(), more: false }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !engine.command(Command::Snapshot).await.unwrap().accounts[0].listings.iter().any(|listing| listing.folder_id == "unavailable" && matches!(listing.state, Discovery::Failed(_))) { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
        }).await.unwrap();
        let serve = tokio::spawn(daemon.serve(engine.clone()));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        assert!(engine.shutdown().await);
        serve.abort();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python").arg("tests/support/search.py").arg(std::env::current_exe().unwrap()).arg(temp.path())
        .env("SYNCJETTY_SEARCH_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}
