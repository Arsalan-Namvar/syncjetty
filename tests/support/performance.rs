use async_trait::async_trait;
use serde_json::{Value, json};
use std::{collections::{HashMap, HashSet}, fs::{File, OpenOptions}, io::Write, path::Path, sync::{Arc, Mutex}, time::Instant};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct Totals {
    calls: HashMap<String, u64>,
    http: Value,
    upload_bytes: u64,
    download_bytes: u64,
    excluded_changes: u64,
    errors: u64,
}
impl Totals {
    pub fn json(&self) -> Value { json!({"provider_operations": self.calls, "http": self.http, "completed_upload_content_bytes": self.upload_bytes, "completed_download_content_bytes": self.download_bytes, "out_of_fixture_change_events": self.excluded_changes, "provider_errors": self.errors}) }
}

pub struct Recorder {
    output: Mutex<File>,
    current: Mutex<(String, Totals)>,
}
impl Recorder {
    pub fn new(path: &Path) -> Arc<Self> {
        Arc::new(Self { output: Mutex::new(OpenOptions::new().create_new(true).write(true).open(path).unwrap()), current: Mutex::new(("setup".into(), Totals::default())) })
    }
    pub fn event(&self, value: Value) {
        let mut output = self.output.lock().unwrap();
        writeln!(output, "{value}").unwrap(); output.flush().unwrap();
    }
    pub fn begin(&self, phase: &str) { *self.current.lock().unwrap() = (phase.into(), Totals::default()); }
    pub fn totals(&self) -> Value { self.current.lock().unwrap().1.json() }
    pub fn invalid(&self) -> bool {
        let current = self.current.lock().unwrap();
        current.1.errors != 0 || current.1.excluded_changes != 0 || ["throttled_responses", "denied_responses", "unavailable_responses", "transport_failures"].iter().any(|key| current.1.http[*key].as_u64().unwrap_or(0) != 0)
    }
    fn record<T>(&self, operation: &str, elapsed: f64, result: &Result<T, ProviderError>, http: google::HttpCounters, upload: u64, download: u64) {
        let mut current = self.current.lock().unwrap();
        *current.1.calls.entry(operation.into()).or_default() += 1;
        let counters = serde_json::to_value(http).unwrap();
        if !current.1.http.is_object() { current.1.http = json!({}); }
        for (key, value) in counters.as_object().unwrap() {
            current.1.http[key] = json!(current.1.http[key].as_u64().unwrap_or(0) + value.as_u64().unwrap());
        }
        if result.is_ok() { current.1.upload_bytes += upload; current.1.download_bytes += download; }
        else { current.1.errors += 1; }
        // Never preserve response bodies, URLs, tokens or arbitrary provider errors.
        self.event(json!({"kind":"operation", "phase":current.0, "operation":operation, "elapsed_ms":elapsed, "ok":result.is_ok(), "http":counters}));
    }
    pub async fn call<T>(&self, operation: &str, upload: u64, download: u64, future: impl Future<Output = Result<T, ProviderError>>) -> Result<T, ProviderError> {
        let start = Instant::now();
        let (result, counters) = google::measured_http(future).await;
        self.record(operation, start.elapsed().as_secs_f64() * 1000., &result, counters, upload, download);
        result
    }
}

pub struct Vault(pub Mutex<Credentials>);
impl CredentialStore for Vault {
    fn remove(&self, _: &str) -> anyhow::Result<()> { anyhow::bail!("Scoped live benchmark cannot remove credentials") }
    fn load(&self, _: &str) -> anyhow::Result<Credentials> { Ok(self.0.lock().unwrap().clone()) }
    fn save(&self, _: &str, credentials: &Credentials) -> anyhow::Result<()> { *self.0.lock().unwrap() = credentials.clone(); Ok(()) }
}

// A real provider adapter with an owned-identity allowlist. It exposes only the
// new benchmark root to the isolated Engine. It cannot authorize or delete a
// pre-existing identity. The real user's daemon/database are never opened here.
pub struct ScopedDrive {
    pub inner: Arc<dyn Drive>,
    pub identity: Identity,
    pub credentials: Credentials,
    pub root: String,
    pub owned: Mutex<HashSet<String>>,
    pub recorder: Arc<Recorder>,
    pub block_uploads: std::sync::atomic::AtomicBool,
    pub unavailable: std::sync::atomic::AtomicBool,
    pub journal: Mutex<File>,
}
impl ScopedDrive {
    fn allowed(&self, id: &str) -> Result<(), ProviderError> {
        if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        if self.owned.lock().unwrap().contains(id) { Ok(()) } else { Err(ProviderError::PermissionDenied("Outside disposable benchmark identities".into())) }
    }
    pub fn remember(&self, entry: &Entry) {
        // Hold one shared lock through formatting, append, flush and fsync.
        // Publishing ownership only after durability keeps later mutations
        // behind their recovery record even with concurrent provisioning.
        let mut journal = self.journal.lock().unwrap();
        writeln!(journal, "{}", json!({"id":entry.id,"parent":entry.parents,"folder":entry.is_folder(),"name":entry.name})).unwrap();
        journal.flush().unwrap();
        journal.sync_all().unwrap();
        self.owned.lock().unwrap().insert(entry.id.clone());
    }
    pub async fn provision(&self, c: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.allowed(&request.entry.id)?;
        if request.expected_revision.is_some() || request.entry.parents.len() != 1 {
            return Err(ProviderError::InvalidResponse);
        }
        self.allowed(&request.entry.parents[0])?;
        let bytes = if request.entry.is_folder() { 0 } else { std::fs::metadata(source).map_err(|_| ProviderError::Unavailable)?.len() };
        let result = self.recorder.call("upload", bytes, 0, async {
            match self.inner.upload(c, request, source).await {
                Err(ProviderError::Conflict) => {
                    // A create can commit before completion validation detects a
                    // changed version. Never repeat the mutation or adopt by name:
                    // inspect only the durably journaled reserved identity.
                    let current = self.recorder.call("reconcile_inspect", 0, 0, self.inner.inspect(c, &request.entry.id)).await?;
                    let expected = &request.entry;
                    if current.entry.id != expected.id || current.entry.name != expected.name
                        || current.entry.parents != expected.parents || current.entry.mime_type != expected.mime_type
                        || current.entry.size != expected.size || current.revision.is_empty()
                    {
                        return Err(ProviderError::Conflict);
                    }
                    if !expected.is_folder() {
                        let directory = tempfile::tempdir().map_err(|_| ProviderError::Unavailable)?;
                        let downloaded = directory.path().join("verified");
                        self.recorder.call("reconcile_download", 0, bytes, self.inner.download(c, &current.entry, &downloaded)).await?;
                        let source = source.to_owned();
                        let equal = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
                            use std::io::Read;
                            let mut local = File::open(source)?;
                            let mut remote = File::open(downloaded)?;
                            let mut left = [0; 64 * 1024];
                            let mut right = [0; 64 * 1024];
                            loop {
                                let count = local.read(&mut left)?;
                                if count == 0 { return Ok(remote.read(&mut right[..1])? == 0); }
                                remote.read_exact(&mut right[..count])?;
                                if left[..count] != right[..count] { return Ok(false); }
                            }
                        }).await.map_err(|_| ProviderError::Unavailable)?
                            .map_err(|_| ProviderError::Conflict)?;
                        if !equal { return Err(ProviderError::Conflict); }
                    }
                    let after = self.recorder.call("reconcile_inspect", 0, 0, self.inner.inspect(c, &expected.id)).await?;
                    if after.entry != current.entry || after.revision != current.revision {
                        return Err(ProviderError::Conflict);
                    }
                    self.recorder.event(json!({"kind":"provisioning_reconciliation", "outcome":"verified-committed-create", "mutation_retried":false, "verified_content_bytes":bytes}));
                    Ok(after)
                }
                result => result,
            }
        }).await?;
        self.remember(&result.entry);
        Ok(result)
    }
}
#[async_trait]
impl Drive for ScopedDrive {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { Ok((self.identity.clone(), self.credentials.clone())) }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { self.recorder.call("refresh", 0, 0, self.inner.refresh(c)).await }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> {
        self.allowed(folder)?; self.recorder.call("verify_scope", 0, 0, self.inner.verify_scope(c, folder)).await
    }
    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.allowed(id)?; self.recorder.call("inspect", 0, 0, self.inner.inspect(c, id)).await
    }
    async fn list(&self, c: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        self.allowed(folder)?;
        let result = self.recorder.call("list", 0, 0, self.inner.list(c, folder, page)).await?;
        // Never silently adopt an unrelated writer's content into the allowlist.
        if result.entries.iter().any(|entry| !self.owned.lock().unwrap().contains(&entry.id)) { return Err(ProviderError::Conflict); }
        Ok(result)
    }
    async fn list_shared(&self, _: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        Ok(Page { entries: vec![], next_page: None, incomplete: false })
    }
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> { self.recorder.call("start_changes", 0, 0, self.inner.start_changes(c)).await }
    async fn changes(&self, c: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        let mut page = self.recorder.call("changes", 0, 0, self.inner.changes(c, cursor)).await?;
        let owned = self.owned.lock().unwrap();
        let before = page.changes.len();
        page.changes.retain(|change| owned.contains(&change.id));
        self.recorder.current.lock().unwrap().1.excluded_changes += (before - page.changes.len()) as u64;
        Ok(page)
    }
    async fn reserve_id(&self, c: &Credentials) -> Result<String, ProviderError> {
        let id = self.recorder.call("reserve_id", 0, 0, self.inner.reserve_id(c)).await?;
        self.owned.lock().unwrap().insert(id.clone());
        Ok(id)
    }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.allowed(&request.entry.id)?;
        if request.entry.parents.len() != 1 { return Err(ProviderError::InvalidResponse); }
        self.allowed(&request.entry.parents[0])?;
        if self.block_uploads.load(std::sync::atomic::Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        let bytes = if request.entry.is_folder() { 0 } else { std::fs::metadata(source).map_err(|_| ProviderError::Unavailable)?.len() };
        let result = self.recorder.call("upload", bytes, 0, self.inner.upload(c, request, source)).await?;
        self.remember(&result.entry);
        Ok(result)
    }
    async fn download(&self, c: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.allowed(&entry.id)?;
        self.recorder.call("download", 0, entry.size.as_deref().and_then(|size| size.parse().ok()).ok_or(ProviderError::InvalidResponse)?, self.inner.download(c, entry, destination)).await
    }
    async fn mutate_namespace(&self, c: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        self.allowed(&expected.entry.id)?;
        if expected.entry.id == self.root || (desired.is_none() && expected.entry.is_folder()) { return Err(ProviderError::PermissionDenied("Benchmark folders must be retained".into())); }
        if expected.entry.parents.len() != 1 { return Err(ProviderError::Conflict); }
        self.allowed(&expected.entry.parents[0])?;
        if let Some(desired) = desired { for parent in &desired.parents { self.allowed(parent)?; } }
        self.recorder.call("mutate_namespace", 0, 0, self.inner.mutate_namespace(c, expected, desired)).await
    }
}
