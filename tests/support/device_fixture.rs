use async_trait::async_trait;
use std::{path::{Path, PathBuf}, sync::Arc};
use syncjetty::*;
use tokio_util::sync::CancellationToken;
use super::controls::{Cloud, ORIGINAL, REMOTE};

// External adapters only: account state is created through public controls and
// survives process restarts in the engine's own database.
pub struct DeviceVault(pub PathBuf);
impl CredentialStore for DeviceVault {
    fn load(&self, id: &str) -> anyhow::Result<Credentials> {
        let (access_token, refresh_token) = serde_json::from_slice(&std::fs::read(self.0.join(id))?)?;
        Ok(Credentials { access_token, refresh_token })
    }
    fn save(&self, id: &str, credentials: &Credentials) -> anyhow::Result<()> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        std::fs::create_dir_all(&self.0)?;
        let temporary = self.0.join(format!("{id}.partial"));
        let mut file = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&temporary)?;
        file.write_all(&serde_json::to_vec(&(&credentials.access_token, &credentials.refresh_token))?)?;
        file.sync_all()?;
        std::fs::rename(temporary, self.0.join(id))?;
        std::fs::File::open(&self.0)?.sync_all()?;
        Ok(())
    }
    fn remove(&self, id: &str) -> anyhow::Result<()> {
        match std::fs::remove_file(self.0.join(id)) {
            Ok(()) => std::fs::File::open(&self.0)?.sync_all()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
}

pub struct DeviceCloud {
    pub cloud: Arc<Cloud>,
    pub root: PathBuf,
    replaced: std::sync::atomic::AtomicBool,
}
impl DeviceCloud {
    pub fn new(root: PathBuf) -> Arc<Self> {
        Arc::new(Self { cloud: Cloud::new(), root, replaced: false.into() })
    }
    fn prepare(&self, credentials: &Credentials) -> Result<(), ProviderError> {
        if self.root.join(format!("deny-{}", credentials.access_token)).exists() { return Err(ProviderError::Unauthorized); }
        if self.root.join("remote-edit").exists() && !self.replaced.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.cloud.replace("alice", "file", REMOTE);
        }
        Ok(())
    }
    fn extras(&self, credentials: &Credentials, template: &Entry) -> Vec<Entry> {
        let mut identity = template.clone();
        identity.id = "identity".into();
        identity.name = format!("{}-only.bin", credentials.access_token);
        identity.size = Some(credentials.access_token.len().to_string());
        let mut readonly = template.clone();
        readonly.id = "readonly".into();
        readonly.name = "readonly.bin".into();
        readonly.access.as_mut().unwrap().can_edit = false;
        let mut document = template.clone();
        document.id = "document".into();
        document.name = "notes".into();
        document.mime_type = "application/vnd.google-apps.document".into();
        document.size = None;
        document.content_revision = None;
        vec![identity, readonly, document]
    }
    fn shared_entry(&self, template: &Entry, id: &str) -> Entry {
        let mut entry = template.clone();
        entry.id = id.into();
        entry.name = match id { "team" => "Team", "shared-folder" => "Reader folder", _ => "shared.bin" }.into();
        let folder = matches!(id, "team" | "shared-folder");
        entry.mime_type = if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into();
        entry.parents = match id { "team-file" => vec!["team".into()], "shared-file" => vec!["shared-folder".into()], _ => vec![] };
        entry.size = (!folder).then(|| ORIGINAL.len().to_string());
        entry.content_revision = (!folder).then(|| "content-1".into());
        entry.access = Some(EntryAccess { shared_with_me: id == "shared-folder", owners: vec!["owner@example.test".into()], can_edit: false, can_add_children: false });
        entry
    }
}
#[async_trait]
impl Drive for DeviceCloud {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let id = std::fs::read_to_string(self.root.join("authorize-as")).map_err(|_| ProviderError::InvalidResponse)?;
        self.cloud.next_identity(id.trim());
        let (mut identity, credentials) = self.cloud.authorize(cancel).await?;
        identity.name = "Identical profile name".into();
        Ok((identity, credentials))
    }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { self.prepare(c)?; self.cloud.refresh(c).await }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> {
        self.prepare(c)?;
        if matches!(folder, "team" | "shared-folder") { return Ok(()); }
        self.cloud.verify_scope(c, folder).await
    }
    async fn list(&self, c: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        self.prepare(c)?;
        if matches!(folder, "team" | "shared-folder") {
            let template = self.cloud.inspect(c, "file").await?.entry;
            let id = if folder == "team" { "team-file" } else { "shared-file" };
            return Ok(Page { entries: vec![self.shared_entry(&template, id)], next_page: None, incomplete: false });
        }
        let mut result = self.cloud.list(c, folder, page).await?;
        if folder == "root" {
            let template = result.entries.iter().find(|e| e.id == "file").unwrap();
            let extra = self.extras(c, template);
            result.entries.extend(extra);
        }
        Ok(result)
    }
    async fn list_shared(&self, c: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        self.prepare(c)?;
        let template = self.cloud.inspect(c, "file").await?.entry;
        Ok(Page { entries: vec![self.shared_entry(&template, "shared-folder")], next_page: None, incomplete: false })
    }
    async fn shared_drives(&self, c: &Credentials, _: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        self.prepare(c)?;
        Ok(SharedDrivesPage { drives: vec![SharedDrive { id: "team".into(), name: "Team".into(), available: true, last_success: None, error: None }], next_page: None })
    }
    async fn list_in_drive(&self, c: &Credentials, folder: &str, page: Option<&str>, _: Option<&str>) -> Result<Page, ProviderError> { self.list(c, folder, page).await }
    async fn start_drive_changes(&self, c: &Credentials, _: Option<&str>) -> Result<String, ProviderError> { self.start_changes(c).await }
    async fn drive_changes(&self, c: &Credentials, cursor: &str, drive: Option<&str>) -> Result<ChangesPage, ProviderError> {
        if drive.is_none() { return self.changes(c, cursor).await; }
        self.prepare(c)?;
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("cursor".into()) })
    }
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> { self.prepare(c)?; self.cloud.start_changes(c).await }
    async fn changes(&self, c: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> { self.prepare(c)?; self.cloud.changes(c, cursor).await }
    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.prepare(c)?;
        if matches!(id, "team" | "shared-folder" | "team-file" | "shared-file") {
            let mut file = self.cloud.inspect(c, "file").await?;
            file.entry = self.shared_entry(&file.entry, id);
            file.can_edit = false;
            file.can_add_children = false;
            return Ok(file);
        }
        if matches!(id, "readonly" | "identity" | "document") {
            let mut file = self.cloud.inspect(c, "file").await?;
            file.entry = self.extras(c, &file.entry).into_iter().find(|e| e.id == id).unwrap();
            file.can_edit = id != "readonly";
            return Ok(file);
        }
        self.cloud.inspect(c, id).await
    }
    async fn native_document(&self, c: &Credentials, id: &str) -> Result<Entry, ProviderError> { Ok(self.inspect(c, id).await?.entry) }
    async fn download(&self, c: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        use std::io::Write;
        if c.access_token == "bob" && entry.id == "cold" && self.root.join("hold-bob-cold").exists() {
            return Err(ProviderError::Unavailable);
        }
        self.prepare(c)?;
        writeln!(std::fs::OpenOptions::new().create(true).append(true).open(self.root.join("downloads")).unwrap(), "{} {}", c.access_token, entry.id).unwrap();
        if matches!(entry.id.as_str(), "identity" | "readonly" | "team-file" | "shared-file") {
            let bytes = if entry.id == "identity" { c.access_token.as_bytes() } else { ORIGINAL };
            return tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable);
        }
        assert_ne!(entry.id, "document", "native documents must not download");
        self.cloud.download(c, entry, destination).await
    }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> { self.prepare(c)?; self.cloud.upload(c, request, source).await }
}
