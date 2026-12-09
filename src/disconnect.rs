use super::*;
use sha2::{Digest, Sha256};
use std::{ffi::CString, io::{Read, Write}, os::fd::{AsRawFd, FromRawFd}};

pub(super) fn command_account(command: &Command) -> Option<&str> {
    match command {
        Command::Connect { reconnect } => reconnect.as_deref(),
        Command::Activate { account_id, .. } | Command::Browse { account_id, .. }
        | Command::Mount { account_id } | Command::Unmount { account_id }
        | Command::OpenStorage { account_id } | Command::Open { account_id, .. }
        | Command::Reveal { account_id, .. } | Command::RenameRemote { account_id, .. }
        | Command::InspectName { account_id, .. } | Command::ReviewName { account_id, .. }
        | Command::SyncNow { account_id } | Command::ReviewConflict { account_id, .. }
        | Command::ResolveConflict { account_id, .. } | Command::ReviewDeletionConflict { account_id, .. }
        | Command::ResolveDeletionConflict { account_id, .. } | Command::RenameLocal { account_id, .. }
        | Command::DeleteLocal { account_id, .. } | Command::ResolveNamespace { account_id, .. }
        | Command::SetOffline { account_id, .. } | Command::SetPaused { account_id, .. }
        | Command::SetCacheBudget { account_id, .. } | Command::CleanCache { account_id }
        | Command::ResolveShortcut { account_id, .. } | Command::PinShortcut { account_id, .. }
        | Command::PinFile { account_id, .. } => Some(account_id),
        _ => None,
    }
}

fn pending(upload: &PendingUpload) -> bool {
    !matches!(upload.state, UploadState::Uploaded) || upload.generation != upload.committed_generation || upload.attempt_generation.is_some()
}
fn ordinary(entry: &Entry) -> bool { !entry.is_folder() && !entry.is_shortcut() }
fn safe_filename(name: &str) -> Result<()> {
    anyhow::ensure!(!name.is_empty() && Path::new(name).components().count() == 1 && matches!(Path::new(name).components().next(), Some(Component::Normal(_))), "Unsafe recovery content filename; source retained");
    Ok(())
}
fn digest(file: &mut fs::File) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop { let bytes = file.read(&mut buffer)?; if bytes == 0 { break; } hash.update(&buffer[..bytes]); }
    Ok(format!("{:x}", hash.finalize()))
}
fn directory(path: &Path) -> Result<fs::File> {
    anyhow::ensure!(path.is_absolute(), "Export destination must be absolute");
    let mut dir = fs::File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir => {},
            Component::Normal(value) => {
                let value = CString::new(value.as_encoded_bytes())?;
                let fd = unsafe { libc::openat(dir.as_raw_fd(), value.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
                if fd < 0 { return Err(std::io::Error::last_os_error().into()); }
                dir = unsafe { fs::File::from_raw_fd(fd) };
            },
            _ => bail!("Export directory cannot contain parent traversal"),
        }
    }
    Ok(dir)
}
fn pinned(dir: &fs::File) -> PathBuf { PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())) }

struct Source { name: String, content: DisconnectContent }
struct Fence { engine: Engine, account: String, retain: bool }
impl Drop for Fence {
    fn drop(&mut self) {
        if !self.retain { self.engine.0.work.lock().unwrap().fenced.remove(&self.account); }
    }
}

impl Engine {
    fn disconnect_sources(&self, account: &Account) -> Result<Vec<Source>> {
        let mut sources = Vec::new();
        let mut add = |name: String, entry: &Entry, role: &str, required: bool| -> Result<()> {
            if !ordinary(entry) { return Ok(()); }
            safe_filename(&name)?;
            if sources.iter().any(|source: &Source| source.name == name) { return Ok(()); }
            let mut file = match fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(self.0.cache.join(&name)) {
                Ok(file) => file,
                Err(error) if !required && error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error).context("Recoverable contents missing; disconnect refused, source state retained"),
            };
            anyhow::ensure!(file.metadata()?.is_file(), "Recovery content must be a regular file");
            let bytes = file.metadata()?.len();
            let sha256 = digest(&mut file)?;
            let output = format!("content-{:04}-{}.bin", sources.len() + 1, &sha256[..16]);
            sources.push(Source { name, content: DisconnectContent { entry: entry.clone(), role: role.into(), file: output, bytes, sha256 } });
            Ok(())
        };
        for upload in &account.uploads {
            let held = account.conflicts.iter().any(|conflict| conflict.entry_id == upload.entry_id);
            if pending(upload) || held {
                add(self.working_path(&account.identity.id, &upload.entry_id).file_name().unwrap().to_string_lossy().into_owned(), &upload.entry, "local pending contents", true)?;
                if let Some(generation) = upload.attempt_generation {
                    add(self.working_path(&account.identity.id, &format!("{}-upload-{generation}", upload.entry_id)).file_name().unwrap().to_string_lossy().into_owned(), &upload.entry, "uncertain upload attempt", true)?;
                }
            }
            if !pending(upload) && !held && account.namespace_changes.iter().any(|change| change.entry_id == upload.entry_id) {
                add(self.working_path(&account.identity.id, &upload.entry_id).file_name().unwrap().to_string_lossy().into_owned(), &upload.entry, "local namespace contents", false)?;
            }
        }
        for conflict in &account.conflicts {
            if let Some(review) = &conflict.review {
                add(self.working_path(&account.identity.id, &conflict.entry_id).file_name().unwrap().to_string_lossy().into_owned(), &review.local, "reviewed local conflict contents", true)?;
            }
            if let Some(review) = &conflict.deletion_review {
                if review.local_digest.is_some() {
                    add(self.working_path(&account.identity.id, &conflict.entry_id).file_name().unwrap().to_string_lossy().into_owned(), &review.local, "reviewed deletion conflict survivor", true)?;
                }
            }
            if let Some(journal) = &conflict.journal {
                add(journal.local_source.clone(), &journal.original.local, "reviewed local conflict version", true)?;
                if let Some(source) = &journal.drive_source { add(source.clone(), &journal.original.remote.entry, "reviewed Drive conflict version", true)?; }
                for copy in &journal.copies { add(copy.source.clone(), &copy.entry, "retained conflict version", true)?; }
            }
            if let Some(journal) = &conflict.deletion_journal {
                add(journal.source.clone(), &journal.destination, "retained deletion conflict survivor", true)?;
            }
        }
        // Namespace changes may have clean local content; retain it when present,
        // and always retain their original/desired stable identity in the manifest.
        for entry in &account.cached_entries {
            if account.conflicts.iter().any(|conflict| conflict.entry_id == entry.id) || account.namespace_changes.iter().any(|change| change.entry_id == entry.id) {
                add(cache::content_key(&account.identity.id, entry), entry, "cached namespace or conflict version", false)?;
            }
        }
        Ok(sources)
    }

    fn disconnect_revision(&self, account: &Account, sources: &[Source]) -> Result<String> {
        // Canonical JSON sorts map keys, independent of HashMap iteration order.
        let value = serde_json::to_value((&account.identity, &account.mount_path, &account.mount, &account.mount_identity, &account.uploads, &account.conflicts, &account.namespace_changes, &account.pending_deletions,
            sources.iter().map(|source| (&source.name, &source.content.sha256, source.content.bytes)).collect::<Vec<_>>()))?;
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&value)?)))
    }

    async fn review_disconnect_locked(&self, id: &str) -> Result<(DisconnectReview, Account, Vec<Source>)> {
        let account = self.0.state.lock().await.snapshot.accounts.iter().find(|account| account.identity.id == id).cloned().context("Unknown account")?;
        let sources = self.disconnect_sources(&account)?;
        let revision = self.disconnect_revision(&account, &sources)?;
        let mut state = self.0.state.lock().await;
        let export = state.snapshot.disconnect_reviews.iter().find(|review| review.identity.id == id && review.revision == revision).and_then(|review| review.export.clone());
        let review = DisconnectReview { identity: account.identity.clone(), mount_path: account.mount_path.clone(), mount: account.mount.clone(), pending_uploads: account.uploads.iter().filter(|upload| pending(upload)).count(), conflicts: account.conflicts.len(), namespace_changes: account.namespace_changes.len() + account.pending_deletions.len(), revision, export, removing: state.snapshot.disconnect_removals.iter().any(|removal| removal.identity.id == id) };
        state.snapshot.disconnect_reviews.retain(|review| review.identity.id != id);
        state.snapshot.disconnect_reviews.push(review.clone());
        state.persist()?;
        Ok((review, account, sources))
    }

    async fn export_disconnect_locked(&self, review: &DisconnectReview, account: &Account, sources: &[Source], destination: &Path) -> Result<DisconnectExport> {
        anyhow::ensure!(destination.is_absolute() && destination.file_name().is_some(), "Choose a new absolute export directory");
        let parent = directory(destination.parent().context("Export needs a parent directory")?)?;
        let parent_path = fs::read_link(pinned(&parent))?;
        let resolved = parent_path.join(destination.file_name().unwrap());
        anyhow::ensure!(!resolved.starts_with(fs::canonicalize(&self.0.cache)?), "Export must be outside the private cache");
        let state = self.0.state.lock().await;
        anyhow::ensure!(!state.snapshot.accounts.iter().any(|account| account.mount_path.is_absolute() && resolved.starts_with(&account.mount_path)), "Export must be outside every streamed drive");
        drop(state);
        let manifest = DisconnectManifest { identity: account.identity.clone(), revision: review.revision.clone(), contents: sources.iter().map(|source| source.content.clone()).collect(), uploads: account.uploads.iter().filter(|upload| pending(upload) || account.conflicts.iter().any(|conflict| conflict.entry_id == upload.entry_id)).cloned().collect(), conflicts: account.conflicts.clone(), namespace_changes: account.namespace_changes.clone(), pending_deletions: account.pending_deletions.clone() };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        let bytes = sources.iter().try_fold(manifest_bytes.len() as u64, |total, source| total.checked_add(source.content.bytes).context("Export size overflow"))?;
        let _reservation = self.reserve_inspection(&pinned(&parent), bytes).await?;
        let name = CString::new(destination.file_name().unwrap().as_encoded_bytes())?;
        anyhow::ensure!(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } == 0, "Cannot create export directory (collision, symlink or permission error): {}", std::io::Error::last_os_error());
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 { return Err(std::io::Error::last_os_error().into()); }
        let output = unsafe { fs::File::from_raw_fd(fd) };
        for source in sources {
            let mut input = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(self.0.cache.join(&source.name))?;
            let mut file = fs::OpenOptions::new().create_new(true).write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(pinned(&output).join(&source.content.file))?;
            anyhow::ensure!(std::io::copy(&mut input, &mut file)? == source.content.bytes, "Export source changed; pending work retained");
            file.sync_all()?;
            let mut verify = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(pinned(&output).join(&source.content.file))?;
            anyhow::ensure!(digest(&mut verify)? == source.content.sha256, "Export bytes changed; pending work retained");
        }
        // Manifest is the last file published. A partial failed export is never
        // accepted; leave it for inspection rather than deleting user-visible data.
        let mut file = fs::OpenOptions::new().create_new(true).write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(pinned(&output).join("manifest.json"))?;
        file.write_all(&manifest_bytes)?; file.sync_all()?; output.sync_all()?; parent.sync_all()?;
        Ok(DisconnectExport { destination: resolved, manifest_digest: format!("{:x}", Sha256::digest(&manifest_bytes)) })
    }

    fn verify_disconnect_export(&self, export: &DisconnectExport, id: &str, revision: &str) -> Result<()> {
        let dir = directory(&export.destination).context("Durable export unavailable; no cached contents removed")?;
        let mut file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(pinned(&dir).join("manifest.json"))?;
        anyhow::ensure!(digest(&mut file)? == export.manifest_digest, "Export manifest changed; no cached contents removed");
        let manifest: DisconnectManifest = serde_json::from_reader(fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(pinned(&dir).join("manifest.json"))?)?;
        anyhow::ensure!(manifest.identity.id == id && manifest.revision == revision, "Export belongs to different account or reviewed work");
        for content in manifest.contents {
            safe_filename(&content.file)?;
            let mut file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(pinned(&dir).join(content.file))?;
            anyhow::ensure!(file.metadata()?.is_file() && file.metadata()?.len() == content.bytes && digest(&mut file)? == content.sha256, "Exported recovery bytes missing or changed; no cached contents removed");
            file.sync_all()?;
        }
        dir.sync_all()?;
        Ok(())
    }

    pub(super) async fn disconnect_control(&self, command: Command) -> Result<Snapshot> {
        let (id, expected, destination, remove) = match command {
            Command::ReviewDisconnect { account_id } => (account_id, None, None, false),
            Command::ExportDisconnect { account_id, review, destination } => (account_id, Some(review), Some(destination), false),
            Command::Disconnect { account_id, review } => (account_id, Some(review), None, true),
            _ => unreachable!(),
        };
        let locks = self.account_locks(&id);
        let _disconnect = locks.disconnect.lock().await;
        // Publish the fence atomically with respect to credential identity publication.
        let _publication = self.0.publication.lock().await;
        anyhow::ensure!(!self.0.state.lock().await.snapshot.authorizing, "Finish or cancel browser sign-in before reviewing disconnect; credentials and data retained");
        let staged = self.0.state.lock().await.snapshot.disconnect_removals.iter().any(|removal| removal.identity.id == id);
        {
            let mut admission = self.0.work.lock().unwrap();
            anyhow::ensure!(staged || !self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine is stopping; review disconnect after restart");
            anyhow::ensure!(staged || !admission.fenced.contains(&id), "Account disconnect already in progress");
            admission.fenced.insert(id.clone());
        }
        let mut fence = Fence { engine: self.clone(), account: id.clone(), retain: staged };
        drop(_publication);
        let result = async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    let idle = self.0.idle.notified();
                    tokio::pin!(idle);
                    idle.as_mut().enable();
                    if self.0.work.lock().unwrap().accounts.get(&id).copied().unwrap_or(0) == 0 { break; }
                    idle.await;
                }
            }).await.context("Disconnect refused: account operations are still in flight; let them finish and review again. Source data retained")?;
            let _credentials = locks.credentials.lock().await;
            if staged {
                if expected.is_none() {
                    let mut state = self.0.state.lock().await;
                    if let Some(review) = state.snapshot.disconnect_reviews.iter_mut().find(|review| review.identity.id == id) { review.removing = true; review.mount = MountState::Unmounted; }
                    state.persist()?;
                    return Ok(());
                }
                anyhow::ensure!(remove, "Removal was interrupted after safe unmount. Confirm disconnect again to finish; this account stays fenced and other accounts remain usable");
                let removal = self.0.state.lock().await.snapshot.disconnect_removals.iter().find(|removal| removal.identity.id == id).cloned().unwrap();
                anyhow::ensure!(expected.as_deref() == Some(&removal.revision), "Review interrupted disconnect before retrying");
                self.finish_disconnect_removal(&id).await?;
                fence.retain = false;
                return Ok(());
            }
            let (review, account, sources) = self.review_disconnect_locked(&id).await?;
            if let Some(expected) = &expected { anyhow::ensure!(expected == &review.revision, "New work appeared since review/export; disconnect refused. Review and export current work again; source data retained"); }
            if let Some(destination) = destination {
                let export = self.export_disconnect_locked(&review, &account, &sources, &destination).await?;
                let mut state = self.0.state.lock().await;
                state.snapshot.disconnect_reviews.iter_mut().find(|review| review.identity.id == id).unwrap().export = Some(export);
                state.snapshot.notice = Some(format!("Recovery export saved durably for {}. Nothing was uploaded; confirm disconnect separately.", account.identity.email));
                state.persist()?;
            } else if remove {
                let dirty = review.pending_uploads + review.conflicts + review.namespace_changes != 0;
                if dirty {
                    let export = review.export.as_ref().context("Pending uploads, conflicts or namespace work must be resolved or explicitly exported before disconnect")?;
                    self.verify_disconnect_export(export, &id, &review.revision)?;
                }
                let _lifecycle = self.0.lifecycle.lock().await;
                anyhow::ensure!(!account.activated || self.unmount_locked(&id).await, "Disconnect refused: files, directories or storage opener are busy, or safe unmount failed. Credentials and cached contents retained; close them and review again");
                let files = self.copies(&account, &HashSet::new())?.into_iter().map(|copy| copy.name).collect();
                let mut state = self.0.state.lock().await;
                state.snapshot.disconnect_removals.push(DisconnectRemoval { identity: account.identity.clone(), revision: review.revision.clone(), export: if dirty { review.export } else { None }, cache_files: files, credentials_removed: false });
                state.snapshot.disconnect_reviews.iter_mut().find(|review| review.identity.id == id).unwrap().removing = true;
                state.persist()?;
                fence.retain = true;
                drop(state);
                drop(_lifecycle);
                self.finish_disconnect_removal(&id).await?;
                fence.retain = false;
            }
            Ok::<_, anyhow::Error>(())
        }.await;
        if let Err(error) = &result {
            let mut state = self.0.state.lock().await;
            state.snapshot.notice = Some(format!("Disconnect/export refused for account {id}: {error:#}"));
            let _ = state.persist();
        }
        result?;
        Ok(self.0.state.lock().await.snapshot.clone())
    }

    async fn finish_disconnect_removal(&self, id: &str) -> Result<()> {
        let removal = self.0.state.lock().await.snapshot.disconnect_removals.iter().find(|removal| removal.identity.id == id).cloned().context("Missing staged removal")?;
        if let Some(export) = &removal.export { self.verify_disconnect_export(export, id, &removal.revision)?; }
        if !removal.credentials_removed {
            let store = self.0.dependencies.credentials.clone(); let account = id.to_owned();
            tokio::task::spawn_blocking(move || store.remove(&account)).await??;
            let mut state = self.0.state.lock().await;
            state.snapshot.disconnect_removals.iter_mut().find(|removal| removal.identity.id == id).unwrap().credentials_removed = true;
            state.persist()?;
        }
        // After the durable removal intent, restart must never mount, authorize,
        // upload or evict this account. Retain its identity until every unlink is
        // durable; errors keep the journal retryable, never restore credentials.
        for name in &removal.cache_files {
            safe_filename(name)?;
            match fs::remove_file(self.0.cache.join(name)) {
                Ok(()) => {}, Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}, Err(error) => return Err(error.into()),
            }
        }
        fs::File::open(&self.0.cache)?.sync_all()?;
        let mut state = self.0.state.lock().await;
        state.snapshot.accounts.retain(|account| account.identity.id != id);
        state.snapshot.disconnect_reviews.retain(|review| review.identity.id != id);
        state.snapshot.disconnect_removals.retain(|removal| removal.identity.id != id);
        state.snapshot.notice = Some(format!("Disconnected {} ({id}); local credentials/cache removed. Drive contents unchanged. Recovery export, if requested, remains at its chosen destination.", removal.identity.email));
        state.persist()?;
        *self.0.work.lock().unwrap().removed.entry(id.into()).or_default() += 1;
        Ok(())
    }
}
