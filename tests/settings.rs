use async_trait::async_trait;
use std::{io::Write, path::{Path, PathBuf}, process::Command as Process, sync::Arc};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

struct Vault(PathBuf);
impl CredentialStore for Vault {
    fn load(&self, account: &str) -> anyhow::Result<Credentials> {
        std::fs::read(self.0.join(format!("credential-{account}")))?;
        Ok(Credentials { access_token: account.into(), refresh_token: format!("secret-{account}") })
    }
    fn save(&self, account: &str, _: &Credentials) -> anyhow::Result<()> {
        std::fs::write(self.0.join(format!("credential-{account}")), b"controlled credential")?;
        Ok(())
    }
}

// Only the external Google/credential adapters are controlled. IPC, persistence,
// GTK accessibility, mount lifecycle, and reads/writes use their real surfaces.
struct DesktopDrive(PathBuf, std::sync::Mutex<()>);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct DesktopRecord {
    file: RemoteFile,
    bytes: Vec<u8>,
    #[serde(default)]
    trashed: bool,
    #[serde(default = "permitted")]
    can_rename: bool,
    #[serde(default = "permitted")]
    can_download: bool,
}
fn permitted() -> bool { true }
impl DesktopDrive {
    fn available(&self, credentials: &Credentials) -> Result<(), ProviderError> {
        if self.0.join(format!("revoked-{}", credentials.access_token)).exists() {
            Err(ProviderError::Unauthorized)
        } else { Ok(()) }
    }
    fn bytes(account: &str) -> Vec<u8> { format!("{account}: streamed bytes\0\u{00ff}\n").into_bytes() }
    fn records(&self, credentials: &Credentials) -> Result<std::collections::BTreeMap<String, DesktopRecord>, ProviderError> {
        self.available(credentials)?;
        let bytes = std::fs::read(self.0.join(format!("remote-{}.json", credentials.access_token)))
            .map_err(|error| ProviderError::Configuration(error.to_string()))?;
        serde_json::from_slice(&bytes).map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    fn save_records(&self, credentials: &Credentials, records: &std::collections::BTreeMap<String, DesktopRecord>) -> Result<(), ProviderError> {
        let path = self.0.join(format!("remote-{}.json", credentials.access_token));
        let partial = path.with_extension("partial");
        std::fs::write(&partial, serde_json::to_vec(records).unwrap()).and_then(|_| std::fs::rename(partial, path))
            .map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    fn bumped(mut file: RemoteFile) -> RemoteFile {
        let version = file.entry.version.as_deref().unwrap_or("0").parse::<u64>().unwrap() + 1;
        file.entry.version = Some(version.to_string());
        file.revision = format!("etag-{version}");
        file
    }
    fn file(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        if self.0.join("conflict-fixture").exists() {
            return self.records(credentials)?.get(id).map(|record| record.file.clone()).ok_or(ProviderError::NotFound);
        }
        let folder = match id { "root" => true, "file" => false, _ => return Err(ProviderError::NotFound) };
        Ok(RemoteFile {
            entry: Entry {
                id: id.into(), name: if folder { "My Drive" } else { "file.bin" }.into(), shortcut: None,
                mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
                parents: if folder { vec![] } else { vec!["root".into()] },
                size: (!folder).then(|| Self::bytes(&credentials.access_token).len().to_string()),
                modified_time: None, version: Some("1".into()), content_revision: (!folder).then(|| "content-1".into()),
                access: Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: true, can_add_children: folder }),
            },
            revision: "etag-1".into(), can_edit: true, can_add_children: folder,
        })
    }
}
#[async_trait]
impl Drive for DesktopDrive {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let identity = std::fs::read_to_string(self.0.join("next-identity"))
            .map_err(|error| ProviderError::Configuration(error.to_string()))?;
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("authorizations"))
            .map_err(|error| ProviderError::Configuration(error.to_string()))?;
        writeln!(log, "{identity}").map_err(|error| ProviderError::Configuration(error.to_string()))?;
        drop(log);
        if identity == "cancel" { cancel.cancelled().await; return Err(ProviderError::Cancelled); }
        if identity == "unavailable" { return Err(ProviderError::Unavailable); }
        let _ = std::fs::remove_file(self.0.join(format!("revoked-{identity}")));
        Ok((Identity { id: identity.clone(), email: format!("{identity}@example.test"), name: format!("名前-é-{identity}"), root_id: "root".into() },
            Credentials { access_token: identity.clone(), refresh_token: format!("secret-{identity}") }))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> {
        self.available(credentials)?;
        Ok(credentials.clone())
    }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        self.file(credentials, folder).map(|_| ())
    }
    async fn list(&self, credentials: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        self.available(credentials)?;
        if self.0.join("conflict-fixture").exists() {
            return Ok(Page { entries: self.records(credentials)?.into_values().filter(|record| !record.trashed && record.file.entry.parents.iter().any(|parent| parent == folder)).map(|record| record.file.entry).collect(), next_page: None, incomplete: false });
        }
        Ok(Page { entries: if folder == "root" { vec![self.file(credentials, "file")?.entry] } else { vec![] }, next_page: None, incomplete: false })
    }
    async fn list_shared(&self, credentials: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        self.available(credentials)?;
        Ok(Page { entries: vec![], next_page: None, incomplete: false })
    }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        self.available(credentials)?;
        Ok("cursor".into())
    }
    async fn changes(&self, credentials: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        self.available(credentials)?;
        if self.0.join("conflict-fixture").exists() {
            return Ok(ChangesPage { changes: self.records(credentials)?.into_values().filter(|record| record.file.entry.id != "root").map(|record| MetadataChange { id: record.file.entry.id.clone(), removed: record.trashed, entry: Some(record.file.entry) }).collect(), next_page: None, new_start: Some("cursor".into()) });
        }
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("cursor".into()) })
    }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> { self.file(credentials, id) }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.available(credentials)?;
        if self.0.join("hold-resolution").exists() {
            std::fs::write(self.0.join("resolution-entered"), b"held").map_err(|error| ProviderError::Configuration(error.to_string()))?;
            while self.0.join("hold-resolution").exists() { tokio::time::sleep(std::time::Duration::from_millis(20)).await; }
        }
        let bytes = if self.0.join("conflict-fixture").exists() {
            let record = self.records(credentials)?.remove(&entry.id).ok_or(ProviderError::NotFound)?;
            if !record.can_download { return Err(ProviderError::PermissionDenied("Download denied by owner".into())); }
            if record.file.entry != *entry { return Err(ProviderError::Conflict); }
            record.bytes
        } else { Self::bytes(&credentials.access_token) };
        tokio::fs::write(destination, bytes).await.map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        if !self.0.join("conflict-fixture").exists() { return Err(ProviderError::Unavailable); }
        if self.0.join("deny-upload").exists() { return Err(ProviderError::PermissionDenied("Owner denied content writes; ask the owner to restore permission".into())); }
        if self.0.join("fail-original-upload").exists() && request.expected_revision.is_some() { return Err(ProviderError::Unavailable); }
        let _mutation = self.1.lock().unwrap();
        let mut records = self.records(credentials)?;
        match (records.get(&request.entry.id), request.expected_revision.as_deref()) {
            (Some(record), Some(revision)) if record.file.revision == revision => {},
            (None, None) => {},
            _ => return Err(ProviderError::Conflict),
        }
        let bytes = std::fs::read(source).map_err(|error| ProviderError::Configuration(error.to_string()))?;
        let mut file = Self::bumped(RemoteFile { entry: request.entry.clone(), revision: String::new(), can_edit: true, can_add_children: false });
        if let Some(current) = records.get(&request.entry.id) {
            file.entry.version = current.file.entry.version.clone();
            file = Self::bumped(file);
        }
        file.entry.size = Some(bytes.len().to_string());
        file.entry.content_revision = Some(format!("content-{}", file.entry.version.as_deref().unwrap()));
        records.insert(file.entry.id.clone(), DesktopRecord { file: file.clone(), bytes, trashed: false, can_rename: true, can_download: true });
        self.save_records(credentials, &records)?;
        Ok(file)
    }
    async fn inspect_deletion(&self, credentials: &Credentials, id: &str) -> Result<DeletionRemote, ProviderError> {
        let record = self.records(credentials)?.remove(id).ok_or(ProviderError::NotFound)?;
        Ok(DeletionRemote { file: record.file, trashed: record.trashed })
    }
    async fn reserve_id(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        self.available(credentials)?;
        let _mutation = self.1.lock().unwrap();
        let id = self.0.join(format!("reserved-{}", credentials.access_token));
        let next = std::fs::read_to_string(&id).unwrap_or_else(|_| "0".into()).parse::<u64>().unwrap() + 1;
        std::fs::write(id, next.to_string()).map_err(|error| ProviderError::Configuration(error.to_string()))?;
        Ok(format!("reserved-{next}"))
    }
    async fn mutate_namespace(&self, credentials: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        let _mutation = self.1.lock().unwrap();
        let mut records = self.records(credentials)?;
        let current = records.get(&expected.entry.id).ok_or(ProviderError::NotFound)?;
        if current.file != *expected { return Err(ProviderError::Conflict); }
        if self.0.join("deny-delete").exists() && desired.is_none() { return Err(ProviderError::PermissionDenied("Owner denied permanent deletion; no Trash or access removal substituted".into())); }
        let result = if let Some(desired) = desired {
            let mut file = Self::bumped(expected.clone()); file.entry.name = desired.name.clone(); file.entry.parents = desired.parents.clone();
            records.get_mut(&expected.entry.id).unwrap().file = file.clone(); Some(file)
        } else { records.remove(&expected.entry.id); None };
        self.save_records(credentials, &records)?;
        Ok(result)
    }
    async fn delete_conflict_file(&self, credentials: &Credentials, expected: &DeletionRemote) -> Result<(), ProviderError> {
        self.mutate_namespace(credentials, &expected.file, None).await.map(|_| ())
    }
    async fn name_metadata(&self, credentials: &Credentials, id: &str) -> Result<NameMetadata, ProviderError> {
        let record = self.records(credentials)?.remove(id).ok_or(ProviderError::NotFound)?;
        Ok(NameMetadata { entry: record.file.entry, can_rename: record.can_rename, can_download: record.can_download, revision: Some(record.file.revision) })
    }
    async fn rename(&self, credentials: &Credentials, expected: &NameMetadata, name: &str) -> Result<Entry, ProviderError> {
        let _mutation = self.1.lock().unwrap();
        let mut records = self.records(credentials)?;
        let record = records.get_mut(&expected.entry.id).ok_or(ProviderError::NotFound)?;
        if !record.can_rename { return Err(ProviderError::PermissionDenied("Rename denied by owner; inspection may still be permitted".into())); }
        if Some(&record.file.revision) != expected.revision.as_ref() { return Err(ProviderError::Conflict); }
        record.file = Self::bumped(record.file.clone()); record.file.entry.name = name.into();
        let result = record.file.entry.clone(); self.save_records(credentials, &records)?; Ok(result)
    }
}

fn install_surface_capture() {
    use gtk::prelude::*;
    let Some(directory) = std::env::var_os("SYNCJETTY_SETTINGS_CAPTURE_DIR") else { return; };
    let root = std::fs::canonicalize(std::env::var_os("SYNCJETTY_SETTINGS_ROOT").unwrap()).unwrap();
    let directory = std::fs::canonicalize(directory).unwrap();
    assert!(directory.starts_with(root), "Surface capture must stay inside the isolated fixture");
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        let request = directory.join("request");
        if !request.exists() { return gtk::glib::ControlFlow::Continue; }
        let capture = || -> anyhow::Result<()> {
            let filename = std::fs::read_to_string(&request)?;
            std::fs::remove_file(&request)?;
            let filename = filename.trim();
            anyhow::ensure!(Path::new(filename).components().count() == 1 && matches!(Path::new(filename).components().next(), Some(std::path::Component::Normal(_))) && filename.ends_with(".png"), "Capture request must be a PNG filename");
            let destination = directory.join(filename);
            anyhow::ensure!(!destination.exists(), "Capture destination already exists");
            let window = gtk::Window::list_toplevels().into_iter().filter_map(|widget| widget.downcast::<gtk::Window>().ok()).find(|window| window.title().as_deref() == Some("Syncjetty Settings")).ok_or_else(|| anyhow::anyhow!("Settings window is unavailable"))?;
            anyhow::ensure!(window.is_mapped() && window.width() > 0 && window.height() > 0, "Settings window must be mapped before capture");
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, f64::from(window.width()), f64::from(window.height()));
            let node = snapshot.to_node().ok_or_else(|| anyhow::anyhow!("Settings surface has no rendered content"))?;
            let renderer = window.renderer().ok_or_else(|| anyhow::anyhow!("Settings surface renderer is unavailable"))?;
            let partial = directory.join(".capture-pending.png");
            renderer.render_texture(&node, None).save_to_png(&partial)?;
            std::fs::rename(partial, destination)?;
            Ok(())
        };
        if let Err(error) = capture() {
            eprintln!("Settings surface capture failed: {error:#}");
            let _ = std::fs::write(directory.join("error"), format!("{error:#}"));
        }
        gtk::glib::ControlFlow::Continue
    });
}

#[test]
fn graphical_settings_on_real_desktop() {
    if let Some(role) = std::env::var_os("SYNCJETTY_SETTINGS_CHILD") {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let _entered = runtime.enter();
        match role.to_str().unwrap() {
            "daemon" => runtime.block_on(async {
                let root = PathBuf::from(std::env::var_os("SYNCJETTY_SETTINGS_ROOT").unwrap());
                let daemon = ipc::Daemon::acquire().unwrap();
                let engine = Engine::open(daemon.state_path(), Dependencies {
                    drive: Arc::new(DesktopDrive(root.clone(), std::sync::Mutex::new(()))), credentials: Arc::new(Vault(root)),
                }).unwrap();
                daemon.serve(engine).await.unwrap();
            }),
            "window" => { install_surface_capture(); settings::run(ipc::Client::new().unwrap()).unwrap(); },
            "tui" => runtime.block_on(tui::run(ipc::Client::new().unwrap())).unwrap(),
            role => panic!("unknown settings acceptance child: {role}"),
        }
        return;
    }
    if std::env::var("SYNCJETTY_TEST_DESKTOP").as_deref() != Ok("1") {
        eprintln!("SKIPPED GTK desktop acceptance: opt in with SYNCJETTY_TEST_DESKTOP=1 (requires real desktop accessibility and FUSE)");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python3").arg("tests/support/settings.py")
        .arg(std::env::current_exe().unwrap()).arg(temp.path()).output().unwrap();
    if !output.status.success() {
        let retained = temp.keep();
        panic!("Desktop acceptance failed; retained fixture logs/state: {}\n{}\n{}", retained.display(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
}
