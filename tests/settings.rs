use async_trait::async_trait;
use sha2::Digest;
use std::{io::Write, path::{Path, PathBuf}, process::Command as Process, sync::Arc};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

struct Vault(PathBuf);
impl CredentialStore for Vault {
    fn remove(&self, account: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.0.join("fail-credential-removal").exists(), "controlled locked keyring; selected account stays staged");
        if self.0.join("hold-credential-removal").exists() {
            std::fs::write(self.0.join("credential-removal-entered"), account)?;
            while self.0.join("hold-credential-removal").exists() { std::thread::sleep(std::time::Duration::from_millis(20)); }
        }
        match std::fs::remove_file(self.0.join(format!("credential-{account}"))) { Ok(()) => {}, Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}, Err(error) => return Err(error.into()) }
        std::fs::File::open(&self.0)?.sync_all()?; Ok(())
    }
    fn load(&self, account: &str) -> anyhow::Result<Credentials> {
        std::fs::read(self.0.join(format!("credential-{account}")))?;
        Ok(Credentials { access_token: account.into(), refresh_token: format!("secret-{account}") })
    }
    fn save(&self, account: &str, _: &Credentials) -> anyhow::Result<()> {
        if self.0.join("hold-credential-save").exists() {
            std::fs::write(self.0.join("credential-save-entered"), account)?;
            while self.0.join("hold-credential-save").exists() { std::thread::sleep(std::time::Duration::from_millis(20)); }
        }
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("credential-saves"))?;
        writeln!(log, "{account}")?;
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
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct DesktopMetadata {
    file: RemoteFile,
    trashed: bool,
    can_rename: bool,
    can_download: bool,
}
fn permitted() -> bool { true }
struct DesktopDisk(PathBuf);
impl DiskSpace for DesktopDisk {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
        if self.0.join("disk-space-unavailable").exists() { return Err(std::io::Error::other("controlled export destination disk failure")); }
        Ok(if self.0.join("low-space").exists() { 0 } else { 1024 * 1024 * 1024 })
    }
}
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
    fn metadata(&self, credentials: &Credentials) -> Result<std::collections::BTreeMap<String, DesktopMetadata>, ProviderError> {
        Ok(self.records(credentials)?.into_iter().map(|(id, record)| (id, DesktopMetadata {
            file: record.file, trashed: record.trashed, can_rename: record.can_rename, can_download: record.can_download,
        })).collect())
    }
    fn metadata_cursor(&self, credentials: &Credentials, metadata: &std::collections::BTreeMap<String, DesktopMetadata>) -> Result<String, ProviderError> {
        // Retain provider-side baselines across daemon restarts. A replay from
        // each folder's own token must see additions, updates and removals.
        let bytes = serde_json::to_vec(metadata).map_err(|error| ProviderError::Configuration(error.to_string()))?;
        let cursor = format!("{:x}", sha2::Sha256::digest(&bytes));
        let path = self.0.join(format!("changes-{}-{cursor}.json", credentials.access_token));
        if !path.exists() {
            std::fs::write(path, bytes).map_err(|error| ProviderError::Configuration(error.to_string()))?;
        }
        Ok(cursor)
    }
    fn bumped(mut file: RemoteFile) -> RemoteFile {
        let version = file.entry.version.as_deref().unwrap_or("0").parse::<u64>().unwrap() + 1;
        file.entry.version = Some(version.to_string());
        file.revision = format!("etag-{version}");
        file
    }
    fn contents(account: &str, id: &str) -> Vec<u8> {
        if id == "file" { Self::bytes(account) }
        else { format!("{account}/{id}: offline bytes\0\u{00ff}\n").into_bytes() }
    }
    fn record(&self, credentials: &Credentials, operation: &str, id: &str) -> Result<(), ProviderError> {
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("network"))
            .map_err(|error| ProviderError::Configuration(error.to_string()))?;
        writeln!(log, "{} {operation} {id}", credentials.access_token)
            .map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    fn file(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        if self.0.join("conflict-fixture").exists() {
            return self.records(credentials)?.get(id).map(|record| record.file.clone()).ok_or(ProviderError::NotFound);
        }
        let (name, parent, kind, target) = match id {
            "root" => ("My Drive", "", "folder", None),
            "file" => ("file.bin", "root", "file", None),
            "archive" => ("Archive", "root", "folder", None),
            "leaf" => ("leaf.bin", "archive", "file", None),
            "future" => ("future.bin", "archive", "file", None),
            "mixed" => ("Mixed exceptions", "root", "folder", None),
            "doc" => ("Browser document", "mixed", "document", None),
            "denied" => ("denied.bin", "mixed", "file", None),
            "cycle" => ("Cycle shortcut", "mixed", "shortcut", Some("cycle")),
            "link" => ("Target shortcut", "root", "shortcut", Some("target")),
            "target" => ("target.bin", "", "file", None),
            "space" => ("low-space.bin", "root", "file", None),
            "slow" => ("slow.bin", "root", "file", None),
            "demand" => ("on-demand.bin", "root", "file", None),
            id if id.starts_with("bulk-") => (id, "root", "file", None),
            id if id.starts_with("held-delete-") => (id, "root", "file", None),
            _ => return Err(ProviderError::NotFound),
        };
        let folder = kind == "folder";
        let ordinary = kind == "file";
        Ok(RemoteFile {
            entry: Entry {
                id: id.into(), name: name.into(),
                shortcut: target.map(|target| ShortcutDetails { target_id: target.into(),
                    target_mime_type: if target == "cycle" { "application/vnd.google-apps.shortcut" } else { "application/octet-stream" }.into(), target_resource_key: None }),
                mime_type: if ordinary { "application/octet-stream".into() } else { format!("application/vnd.google-apps.{kind}") },
                parents: if parent.is_empty() { vec![] } else { vec![parent.into()] },
                size: ordinary.then(|| Self::contents(&credentials.access_token, id).len().to_string()),
                modified_time: None, version: Some("1".into()), content_revision: ordinary.then(|| "content-1".into()),
                access: Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: id != "leaf", can_add_children: folder }),
            },
            revision: "etag-1".into(), can_edit: id != "leaf", can_add_children: folder,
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
        if identity == "configuration" { return Err(ProviderError::Configuration("Google sign-in is unavailable in this build. Install a release with Google sign-in enabled, then retry. No account was activated.".into())); }
        if identity == "invalid" { return Err(ProviderError::InvalidResponse); }
        let _ = std::fs::remove_file(self.0.join(format!("revoked-{identity}")));
        let name = std::fs::read_to_string(self.0.join(format!("display-name-{identity}")))
            .unwrap_or_else(|_| format!("名前-é-{identity}"));
        Ok((Identity { id: identity.clone(), email: format!("{identity}@example.test"), name, root_id: "root".into() },
            Credentials { access_token: identity.clone(), refresh_token: format!("secret-{identity}") }))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "refresh", "")?;
        Ok(credentials.clone())
    }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        self.record(credentials, "verify", folder)?;
        if self.0.join(format!("denied-scope-{folder}")).exists() { return Err(ProviderError::PermissionDenied("Scope permission lost; last-known data retained".into())); }
        self.file(credentials, folder).map(|_| ())
    }
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "list", folder)?;
        while self.0.join(format!("hold-list-{}", credentials.access_token)).exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        if self.0.join(format!("fail-list-{}", credentials.access_token)).exists() {
            return Err(ProviderError::Unavailable);
        }
        if self.0.join("files-fixture").exists() {
            if self.0.join(format!("denied-scope-{folder}")).exists() { return Err(ProviderError::PermissionDenied("Scope permission lost; last-known data retained".into())); }
            let entries: Vec<_> = self.records(credentials)?.into_values().filter(|record| !record.trashed && record.file.entry.parents.iter().any(|parent| parent == folder)).map(|record| record.file.entry).collect();
            let offset = page.unwrap_or("0").parse::<usize>().map_err(|_| ProviderError::InvalidResponse)?;
            return Ok(Page { next_page: (offset + 55 < entries.len()).then(|| (offset + 55).to_string()),
                entries: entries.into_iter().skip(offset).take(55).collect(), incomplete: self.0.join(format!("partial-scope-{folder}")).exists() });
        }
        if self.0.join("conflict-fixture").exists() {
            return Ok(Page { entries: self.records(credentials)?.into_values().filter(|record| !record.trashed && record.file.entry.parents.iter().any(|parent| parent == folder)).map(|record| record.file.entry).collect(), next_page: None, incomplete: false });
        }
        let ids = match folder {
            "root" => vec!["file", "archive", "mixed", "link", "space", "slow", "demand"],
            "archive" => if self.0.join("future").exists() { vec!["leaf", "future"] } else { vec!["leaf"] },
            "mixed" => vec!["doc", "denied", "cycle"],
            _ => vec![],
        };
        let mut entries = ids.into_iter().map(|id| self.file(credentials, id).map(|file| file.entry)).collect::<Result<Vec<_>, _>>()?;
        if folder == "root" && credentials.access_token == "alice" && self.0.join("large-inventory").exists() {
            for index in 0..2_000 { entries.push(self.file(credentials, &format!("bulk-{index:05}"))?.entry); }
        }
        if folder == "root" && credentials.access_token == "alice" && self.0.join("pending-deletes").exists() {
            for index in 0..25 { entries.push(self.file(credentials, &format!("held-delete-{index:02}"))?.entry); }
        }
        if self.0.join("remove-pinned-scope").exists() {
            entries.retain(|entry| !matches!(entry.id.as_str(), "demand" | "archive" | "link"));
        }
        Ok(Page { entries, next_page: None, incomplete: false })
    }
    async fn list_shared(&self, credentials: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        self.record(credentials, "shared", "")?;
        self.available(credentials)?;
        if self.0.join("files-fixture").exists() {
            while self.0.join(format!("hold-list-{}", credentials.access_token)).exists() { tokio::time::sleep(std::time::Duration::from_millis(20)).await; }
            if self.0.join("fail-shared").exists() { return Err(ProviderError::Unavailable); }
            return Ok(Page { entries: self.records(credentials)?.into_values().filter(|record| record.file.entry.access.as_ref().is_some_and(|access| access.shared_with_me)).map(|record| record.file.entry).collect(), next_page: None, incomplete: self.0.join("partial-shared").exists() });
        }
        Ok(Page { entries: vec![], next_page: None, incomplete: false })
    }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        self.record(credentials, "start", "")?;
        self.available(credentials)?;
        if self.0.join("files-fixture").exists() {
            let _changes = self.1.lock().unwrap();
            return self.metadata_cursor(credentials, &self.metadata(credentials)?);
        }
        Ok("cursor".into())
    }
    async fn list_in_drive(&self, credentials: &Credentials, folder: &str, page: Option<&str>, _: Option<&str>) -> Result<Page, ProviderError> {
        self.list(credentials, folder, page).await
    }
    async fn start_drive_changes(&self, credentials: &Credentials, _: Option<&str>) -> Result<String, ProviderError> {
        self.start_changes(credentials).await
    }
    async fn drive_changes(&self, credentials: &Credentials, cursor: &str, _: Option<&str>) -> Result<ChangesPage, ProviderError> {
        self.changes(credentials, cursor).await
    }
    async fn shared_drives(&self, credentials: &Credentials, page: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        self.record(credentials, "shared-drives", "")?;
        self.available(credentials)?;
        if self.0.join("fail-drives").exists() { return Err(ProviderError::Unavailable); }
        if self.0.join("files-fixture").exists() {
            let id = if page.is_some() { "team-two" } else { "team" };
            let drives = if self.0.join("lost-membership").exists() && id == "team" { vec![] } else {
                vec![SharedDrive { id: id.into(), name: format!("Workspace {id}"), available: true, last_success: None, error: None }]
            };
            return Ok(SharedDrivesPage { drives, next_page: page.is_none().then(|| "second".into()) });
        }
        Ok(SharedDrivesPage { drives: vec![], next_page: None })
    }
    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "changes", cursor)?;
        while self.0.join(format!("hold-list-{}", credentials.access_token)).exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        if self.0.join("files-fixture").exists() {
            if self.0.join("fail-shared").exists() || self.0.join(format!("fail-list-{}", credentials.access_token)).exists() { return Err(ProviderError::Unavailable); }
            let _changes = self.1.lock().unwrap();
            if cursor.len() != 64 || !cursor.bytes().all(|byte| byte.is_ascii_hexdigit()) { return Err(ProviderError::InvalidResponse); }
            let path = self.0.join(format!("changes-{}-{cursor}.json", credentials.access_token));
            let previous = std::fs::read(path).map_err(|error| ProviderError::Configuration(error.to_string()))?;
            let previous: std::collections::BTreeMap<String, DesktopMetadata> = serde_json::from_slice(&previous)
                .map_err(|error| ProviderError::Configuration(error.to_string()))?;
            let current = self.metadata(credentials)?;
            let changes = current.iter().filter(|(id, record)| previous.get(*id) != Some(*record))
                .map(|(id, record)| MetadataChange { id: id.clone(), removed: record.trashed, entry: Some(record.file.entry.clone()) })
                .chain(previous.keys().filter(|id| !current.contains_key(*id))
                    .map(|id| MetadataChange { id: id.clone(), removed: true, entry: None })).collect();
            let cursor = self.metadata_cursor(credentials, &current)?;
            return Ok(ChangesPage { changes, next_page: None, new_start: Some(cursor) });
        }
        if self.0.join(format!("fail-list-{}", credentials.access_token)).exists() {
            return Err(ProviderError::Unavailable);
        }
        if self.0.join("conflict-fixture").exists() {
            return Ok(ChangesPage { changes: self.records(credentials)?.into_values().filter(|record| record.file.entry.id != "root").map(|record| MetadataChange { id: record.file.entry.id.clone(), removed: record.trashed, entry: Some(record.file.entry) }).collect(), next_page: None, new_start: Some("cursor".into()) });
        }
        let future = self.0.join("future").exists();
        let pending = self.0.join("pending-deletes").exists();
        let removed = self.0.join("remove-pinned-scope").exists();
        let next = format!("future={future};pending={pending};removed={removed}");
        let mut changes = vec![];
        if cursor != next {
            if future { changes.push(MetadataChange { id: "future".into(), entry: Some(self.file(credentials, "future")?.entry), removed: false }); }
            if pending {
                for index in 0..25 {
                    let id = format!("held-delete-{index:02}");
                    changes.push(MetadataChange { entry: Some(self.file(credentials, &id)?.entry), id, removed: false });
                }
            }
            if removed {
                for id in ["demand", "archive", "link"] {
                    changes.push(MetadataChange { id: id.into(), entry: Some(self.file(credentials, id)?.entry), removed: true });
                }
            }
        }
        Ok(ChangesPage { changes, next_page: None, new_start: Some(next) })
    }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.record(credentials, "inspect", id)?;
        if self.0.join("remove-pinned-scope").exists() && matches!(id, "demand" | "archive" | "link") {
            return Err(ProviderError::NotFound);
        }
        self.file(credentials, id)
    }
    async fn native_document(&self, credentials: &Credentials, id: &str) -> Result<Entry, ProviderError> {
        self.record(credentials, "native", id)?;
        let entry = self.file(credentials, id)?.entry;
        if self.0.join("native-mismatch").exists() { let mut changed = entry; changed.name.push_str(" changed"); return Ok(changed); }
        Ok(entry)
    }
    async fn shortcut_target(&self, credentials: &Credentials, shortcut: &Entry) -> Result<Entry, ProviderError> {
        self.record(credentials, "shortcut", &shortcut.id)?;
        self.file(credentials, &shortcut.shortcut.as_ref().unwrap().target_id).map(|file| file.entry)
    }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "download", &entry.id)?;
        if self.0.join("hold-resolution").exists() {
            std::fs::write(self.0.join("resolution-entered"), b"held").map_err(|error| ProviderError::Configuration(error.to_string()))?;
            while self.0.join("hold-resolution").exists() { tokio::time::sleep(std::time::Duration::from_millis(20)).await; }
        }
        let bytes = if self.0.join("conflict-fixture").exists() {
            let record = self.records(credentials)?.remove(&entry.id).ok_or(ProviderError::NotFound)?;
            if !record.can_download { return Err(ProviderError::PermissionDenied("Download denied by owner".into())); }
            if record.file.entry != *entry { return Err(ProviderError::Conflict); }
            record.bytes
        } else {
            if entry.id == "denied" { return Err(ProviderError::PermissionDenied("Download denied by owner".into())); }
            let contents = Self::contents(&credentials.access_token, &entry.id);
            if entry.id == "slow" {
                tokio::fs::write(destination, &contents[..5]).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
                while self.0.join("hold-download").exists() { tokio::time::sleep(std::time::Duration::from_millis(40)).await; }
            }
            contents
        };
        // Graphical pin acceptance controls only the external provider. The
        // engine still owns partial publication, policy, retry and persistence.
        if self.0.join("pins-hold-download").exists() && entry.id == "pin-slow" {
            tokio::fs::write(destination, &bytes[..5]).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
            while self.0.join("pins-hold-download").exists() {
                if self.0.join("pins-interrupt-download").exists() { return Err(ProviderError::Unavailable); }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
        tokio::fs::write(destination, bytes).await.map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "upload", &request.entry.id)?;
        let result = (|| {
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
        })();
        self.record(credentials, if result.is_ok() { "upload-complete" } else { "upload-failed" }, &request.entry.id)?;
        result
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
        if !self.0.join("conflict-fixture").exists() {
            self.record(credentials, "MUTATION", &expected.entry.id)?;
            return Err(ProviderError::PermissionDenied("No desktop acceptance mutation is authorized".into()));
        }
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


// Render only this controlled child's existing GTK widgets. No screen pixels,
// compositor geometry, synthetic UI, or arbitrary filesystem destinations.
fn install_window_capture() {
    use gtk::prelude::*;
    let Some(directory) = std::env::var_os("SYNCJETTY_SETTINGS_CAPTURE_DIR") else { return; };
    let directory = std::fs::canonicalize(directory).unwrap();
    let root = std::fs::canonicalize(std::env::var_os("SYNCJETTY_SETTINGS_ROOT").unwrap()).unwrap();
    assert!(directory.starts_with(&root) && directory != root, "Capture directory must be a private fixture subdirectory");
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        let request = directory.join("request");
        let Ok(name) = std::fs::read_to_string(&request) else { return gtk::glib::ControlFlow::Continue; };
        let _ = std::fs::remove_file(request);
        let capture = || -> anyhow::Result<()> {
            let name = name.trim();
            let mut components = Path::new(name).components();
            anyhow::ensure!(matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none() && name.ends_with(".png"), "Capture requires one PNG filename");
            let destination = directory.join(name);
            anyhow::ensure!(!destination.symlink_metadata().is_ok(), "Capture destination already exists");
            let window = gtk::Window::list_toplevels().into_iter().filter_map(|widget| widget.downcast::<gtk::Window>().ok())
                .find(|window| window.title().as_deref() == Some("Syncjetty Settings")).ok_or_else(|| anyhow::anyhow!("Fixture window unavailable"))?;
            anyhow::ensure!(window.width() > 0 && window.height() > 0, "Fixture window has no rendered extent");
            let contents = window.child().ok_or_else(|| anyhow::anyhow!("Fixture window contents unavailable"))?;
            let snapshot = gtk::Snapshot::new();
            window.snapshot_child(&contents, &snapshot);
            let node = snapshot.to_node().ok_or_else(|| anyhow::anyhow!("Fixture window snapshot is empty"))?;
            let renderer = window.renderer().ok_or_else(|| anyhow::anyhow!("Fixture renderer unavailable"))?;
            let temporary = directory.join(".capture-pending.png");
            anyhow::ensure!(!temporary.symlink_metadata().is_ok(), "Capture temporary file already exists");
            renderer.render_texture(&node, None).save_to_png(&temporary)?;
            std::fs::rename(temporary, destination)?;
            Ok(())
        };
        if let Err(error) = capture() {
            eprintln!("Fixture widget capture failed: {error:#}");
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
                let engine = Engine::open_with_disk_space(daemon.state_path(), Dependencies {
                    drive: Arc::new(DesktopDrive(root.clone(), std::sync::Mutex::new(()))), credentials: Arc::new(Vault(root.clone())),
                }, Arc::new(DesktopDisk(root.clone()))).unwrap();
                let program = root.join("bin/syncjetty");
                let program = if program.exists() { program } else { PathBuf::from(env!("CARGO_BIN_EXE_syncjetty")) };
                daemon.serve_with_settings_program(engine, program).await.unwrap();
            }),
            "window" => { install_window_capture(); settings::run_targeted(ipc::Client::new().unwrap(), None).unwrap(); }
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
        let evidence = temp.keep();
        panic!("Desktop acceptance failed; private child evidence retained at {}\n{}\n{}",
            evidence.display(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
}
