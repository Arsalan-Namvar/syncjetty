use async_trait::async_trait;
use std::{sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}, process::Command as Process};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Keyring(Mutex<Option<Credentials>>);
impl CredentialStore for Keyring {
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
        let deep_name = "long-breadcrumb-".repeat(40);
        let (name, parent, mime) = match entry_id {
            "my-root" => ("My Drive", "", "application/vnd.google-apps.folder"),
            "folder" => ("Documents", "my-root", "application/vnd.google-apps.folder"),
            "deep" => (deep_name.as_str(), "folder", "application/vnd.google-apps.folder"),
            "nested" => ("nested.txt", "folder", "text/plain"),
            _ => return Err(ProviderError::NotFound),
        };
        let version = std::fs::read_to_string(root.join("remote-version")).unwrap_or_else(|_| "fixture-v1".into());
        Ok(RemoteFile { entry: Entry { id: entry_id.into(), name: name.into(), mime_type: mime.into(),
            parents: if parent.is_empty() { vec![] } else { vec![parent.into()] },
            size: (entry_id == "nested").then(|| std::fs::metadata(root.join("remote-bytes")).map_or(28, |metadata| metadata.len()).to_string()),
            modified_time: None, version: Some(version.clone()), content_revision: None, access: None }, revision: version, can_edit: true, can_add_children: true })
    }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &std::path::Path) -> Result<RemoteFile, ProviderError> {
        let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_OPENER_ROOT").unwrap());
        if !root.join("allow-upload").exists() { return Err(ProviderError::Unavailable); }
        let current = self.inspect(credentials, &request.entry.id).await?;
        if request.expected_revision.as_deref() != Some(current.revision.as_str()) { return Err(ProviderError::Conflict); }
        let bytes = tokio::fs::read(source).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        tokio::fs::write(root.join("remote-bytes"), bytes).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        tokio::fs::write(root.join("remote-version"), "fixture-v2").await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
        self.inspect(credentials, &request.entry.id).await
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
        let mut entries = vec![Entry { id: id.into(), name: name.into(), mime_type: mime.into(), parents: vec![folder.into()], size: match id { "nested" => Some("28".into()), "second" => Some("17".into()), _ => None }, modified_time: None, version: Some("fixture-v1".into()), content_revision: None, access: None }];
        if id == "nested" {
            entries[0] = self.inspect(credentials, id).await?.entry;
        }
        if folder == "folder" {
            entries.push(Entry { id: "deep".into(), name: "long-breadcrumb-".repeat(40), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![folder.into()], size: None, modified_time: None, version: Some("fixture-v1".into()), content_revision: None, access: None });
        } else if folder == "deep" {
            entries.push(Entry { id: "deep-second".into(), name: "viewport-second.txt".into(), mime_type: "text/plain".into(), parents: vec![folder.into()], size: None, modified_time: None, version: Some("fixture-v1".into()), content_revision: None, access: None });
        }
        Ok(Page { entries, next_page: next, incomplete: false })
    }
}

fn shared_entry(id: &str, name: &str, parent: &str, writable: bool, shared_with_me: bool) -> Entry {
    Entry { id: id.into(), name: name.into(), mime_type: "application/vnd.google-apps.folder".into(),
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

#[test]
fn shared_folders_on_real_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python").arg("tests/support/shared_folders.py")
        .arg(std::env::current_exe().unwrap()).arg(temp.path())
        .env("SYNCJETTY_TEST_TUI_CHILD", "1").output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}
