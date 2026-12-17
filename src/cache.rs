use super::*;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) struct LocalDisk;
impl DiskSpace for LocalDisk {
    fn available_bytes(&self, path: &Path) -> std::io::Result<u64> { fs2::available_space(path) }
}

// Leave room for durable SQLite/WAL and directory commits, never fill the volume
// with admitted content. Concurrent transfers reserve against the same volume.
const COMMIT_RESERVE: u64 = 1024 * 1024;
pub(super) struct Reservation { total: Arc<AtomicU64>, bytes: u64 }
impl Drop for Reservation {
    fn drop(&mut self) { self.total.fetch_sub(self.bytes, Ordering::SeqCst); }
}

pub(super) struct Copy {
    pub(super) name: String,
    entry: String,
    bytes: u64,
    protected: bool,
    opened: bool,
    recency: u64,
}

pub(super) fn content_key(account: &str, entry: &Entry) -> String {
    format!("{:x}", Sha256::digest(serde_json::to_vec(&(account, &entry.id, entry.content_revision.as_ref().or(entry.version.as_ref()))).expect("string identities serialize")))
}

fn cache_inode(cache: &Path, target: &Path) -> Option<(u64, u64)> {
    if !target.starts_with(cache) { return None; }
    let metadata = fs::symlink_metadata(target).ok()?;
    metadata.is_file().then(|| (metadata.dev(), metadata.ino()))
}

fn pinned(account: &Account, id: &str) -> bool {
    if account.pins.iter().any(|pin| pin.entry_id == id) { return true; }
    // Existing shortcut pin intent also protects folder descendants and chains.
    // Unresolved pins conservatively protect contents until resolution succeeds.
    let mut pending = vec![id];
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) { continue; }
        if account.pins.iter().any(|pin| pin.entry_id == id || pin.progress.as_ref().is_some_and(|progress| progress.entries.iter().any(|entry| entry.entry_id == id)))
            || account.pinned_shortcuts.iter().any(|source| source == id) { return true; }
        for entry in account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets) {
            if entry.id == id { pending.extend(entry.parents.iter().map(String::as_str)); }
            if entry.shortcut.as_ref().is_some_and(|shortcut| shortcut.target_id == id) { pending.push(&entry.id); }
        }
    }
    false
}

impl Engine {
    pub(super) fn copies(&self, account: &Account, opened: &HashSet<(u64, u64)>) -> Result<Vec<Copy>> {
        let mut copies = HashMap::new();
        let mut add = |name: String, entry: &str, protected: bool| -> Result<()> {
            if name.is_empty() { return Ok(()); } // Shortcut journals contain metadata, not content.
            match fs::symlink_metadata(self.0.cache.join(&name)) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    let copy = Copy { recency: account.cache_access.get(&name).copied().unwrap_or(0), name: name.clone(), entry: entry.into(), bytes: metadata.len(), protected, opened: opened.contains(&(metadata.dev(), metadata.ino())) };
                    copies.entry(name).and_modify(|known: &mut Copy| known.protected |= protected).or_insert(copy);
                },
                Ok(_) => bail!("Cache content is not a private regular file"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error.into()),
            }
            Ok(())
        };
        for entry in &account.cached_entries {
            let protected = pinned(account, &entry.id) || account.conflicts.iter().any(|conflict| conflict.entry_id == entry.id);
            add(content_key(&account.identity.id, entry), &entry.id, protected)?;
        }
        for upload in &account.uploads {
            let path = self.working_path(&account.identity.id, &upload.entry_id);
            let protected = !matches!(upload.state, UploadState::Uploaded) || upload.generation != upload.committed_generation
                || upload.attempt_generation.is_some() || pinned(account, &upload.entry_id)
                || account.conflicts.iter().any(|conflict| conflict.entry_id == upload.entry_id)
                || account.namespace_changes.iter().any(|change| change.entry_id == upload.entry_id);
            add(path.file_name().unwrap().to_string_lossy().into_owned(), &upload.entry_id, protected)?;
            if let Some(generation) = upload.attempt_generation {
                let path = self.working_path(&account.identity.id, &format!("{}-upload-{generation}", upload.entry_id));
                add(path.file_name().unwrap().to_string_lossy().into_owned(), &upload.entry_id, true)?;
            }
        }
        for conflict in &account.conflicts {
            if let Some(journal) = &conflict.journal {
                add(journal.local_source.clone(), &conflict.entry_id, true)?;
                if let Some(source) = &journal.drive_source { add(source.clone(), &conflict.entry_id, true)?; }
                for copy in &journal.copies { add(copy.source.clone(), &conflict.entry_id, true)?; }
            }
            if let Some(journal) = &conflict.deletion_journal { add(journal.source.clone(), &conflict.entry_id, true)?; }
        }
        Ok(copies.into_values().collect())
    }

    fn opened_cache_inodes(&self) -> Result<HashSet<(u64, u64)>> {
        // FUSE descriptors live in this process, including opens not yet handed
        // to the adapter. Do not unlink them and pretend their blocks are free.
        let mut opened = HashSet::new();
        for entry in fs::read_dir("/proc/self/fd")? {
            let path = entry?.path();
            // A descriptor can be closed and reused after read_link. Inspect only
            // its captured private-cache target, never follow the mutable proc
            // link into FUSE. A replaced cache path is conservatively retained;
            // unlinked inodes are no longer eviction candidates.
            if let Ok(target) = fs::read_link(&path) {
                if let Some(inode) = cache_inode(&self.0.cache, &target) { opened.insert(inode); }
            }
        }
        Ok(opened)
    }

    pub(super) fn refresh_cache_usage(&self, state: &mut State) -> Result<()> {
        self.refresh_cache_snapshot(&mut state.snapshot)
    }

    pub(super) fn refresh_cache_snapshot(&self, snapshot: &mut Snapshot) -> Result<()> {
        let opened = self.opened_cache_inodes()?;
        for account in &mut snapshot.accounts {
            let mut usage = CacheUsage::default();
            for copy in self.copies(account, &opened)? {
                if copy.protected { usage.protected_bytes = usage.protected_bytes.saturating_add(copy.bytes); }
                else {
                    usage.evictable_bytes = usage.evictable_bytes.saturating_add(copy.bytes);
                    if !copy.opened { usage.reclaimable_bytes = usage.reclaimable_bytes.saturating_add(copy.bytes); }
                }
            }
            account.cache_usage = usage;
            self.refresh_file_pins(account)?;
        }
        Ok(())
    }

    pub(super) fn recover_cache(&self) -> Result<()> {
        let mut state = self.0.state.try_lock().expect("Engine is not published during recovery");
        let mut referenced = HashSet::new();
        for account in &state.snapshot.accounts {
            referenced.extend(self.copies(account, &HashSet::new())?.into_iter().map(|copy| copy.name));
        }
        for entry in fs::read_dir(&self.0.cache)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(".partial").unwrap_or(&name);
            let hash = stem.strip_prefix("pending-").or_else(|| stem.strip_prefix("conflict-")).unwrap_or(stem);
            let generated = hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
            // Only our generated, unreferenced files are obsolete. Pending saves,
            // uncertain upload attempts, and conflict sources remain referenced.
            if generated && !referenced.contains(&name) && entry.file_type()?.is_file() { fs::remove_file(entry.path())?; }
        }
        fs::File::open(&self.0.cache)?.sync_all()?;
        let accounts = state.snapshot.accounts.iter().map(|account| (account.identity.id.clone(), account.cache_bytes)).collect::<Vec<_>>();
        for (id, budget) in accounts { self.evict_locked(&mut state, &id, budget, None)?; }
        Ok(())
    }

    pub(super) async fn touch_cache(&self, account: &str, path: &Path) -> Result<()> {
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|known| known.identity.id == account).context("Unknown account")?;
        let next = account.cache_access.values().copied().max().unwrap_or(0).saturating_add(1);
        account.cache_access.insert(path.file_name().context("Cache filename missing")?.to_string_lossy().into_owned(), next);
        state.persist()
    }

    fn evict_locked(&self, state: &mut State, account_id: &str, target: u64, exclude: Option<&str>) -> Result<u64> {
        if state.snapshot.disconnect_removals.iter().any(|removal| removal.identity.id == account_id) { return Ok(0); }
        let opened = self.opened_cache_inodes()?;
        let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
        let mut copies = self.copies(account, &opened)?;
        let mut used = copies.iter().filter(|copy| !copy.protected).map(|copy| copy.bytes).sum::<u64>();
        let mut reclaimed = 0u64;
        copies.sort_unstable_by(|a, b| (a.recency, &a.name).cmp(&(b.recency, &b.name)));
        for copy in copies {
            if used <= target { break; }
            if copy.protected || copy.opened || exclude == Some(copy.entry.as_str()) { continue; }
            let lock = self.0.content.lock().unwrap().entry((account_id.into(), copy.entry.clone())).or_default().clone();
            let Ok(_guard) = lock.try_lock() else { continue; };
            let metadata = fs::symlink_metadata(self.0.cache.join(&copy.name))?;
            if self.opened_cache_inodes()?.contains(&(metadata.dev(), metadata.ino())) { continue; }
            // State lock prevents a clean entry becoming pending while unlinking.
            fs::remove_file(self.0.cache.join(&copy.name))?;
            let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).unwrap();
            account.cache_access.remove(&copy.name);
            for download in &mut account.downloads {
                let current = account.cached_entries.iter().find(|entry| entry.id == download.entry_id && entry.version == download.version);
                if download.entry_id == copy.entry && current.is_some_and(|entry| content_key(account_id, entry) == copy.name)
                    && matches!(download.state, ContentState::Cached { .. }) { download.state = ContentState::Evicted; }
            }
            reclaimed = reclaimed.saturating_add(copy.bytes);
            used = used.saturating_sub(copy.bytes);
        }
        fs::File::open(&self.0.cache)?.sync_all()?;
        self.refresh_cache_usage(state)?;
        state.persist()?;
        Ok(reclaimed)
    }

    pub(super) async fn reclaim_cache(&self, account_id: &str, all: bool) -> Result<String> {
        let _storage = self.0.storage.lock().await;
        let mut state = self.0.state.lock().await;
        let target = if all { 0 } else { state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?.cache_bytes };
        let reclaimed = self.evict_locked(&mut state, account_id, target, None)?;
        let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
        let usage = &account.cache_usage;
        let retained = usage.evictable_bytes.saturating_sub(usage.reclaimable_bytes);
        let outcome = format!("Account {account_id}: reclaimed {reclaimed} bytes of local copies; retained {retained} bytes in use and {} protected bytes. {} bytes remain eligible for retry. Cloud contents unchanged; no unpinning, account removal, or upload completion.", usage.protected_bytes, usage.reclaimable_bytes);
        state.snapshot.notice = Some(outcome.clone());
        state.persist()?;
        Ok(outcome)
    }

    pub(crate) fn enqueue_cache_trim(&self, account: String) {
        let Ok(work) = self.admit_account_work(&account) else { return; };
        let engine = self.clone();
        tokio::spawn(async move {
            let _work = work;
            let _storage = engine.0.storage.lock().await;
            let mut state = engine.0.state.lock().await;
            if let Some(target) = state.snapshot.accounts.iter().find(|known| known.identity.id == account).map(|known| known.cache_bytes) {
                if let Err(error) = engine.evict_locked(&mut state, &account, target, None) {
                    state.snapshot.notice = Some(format!("Cache cleanup blocked: {error:#}"));
                    let _ = state.persist();
                }
            }
        });
    }

    fn admit_volume(&self, path: &Path, bytes: u64) -> Result<Option<Reservation>> {
        let device = fs::metadata(path)?.dev();
        let total = self.0.reserved_bytes.lock().unwrap().entry(device).or_default().clone();
        let Some(required) = bytes.checked_add(COMMIT_RESERVE).and_then(|value| value.checked_add(total.load(Ordering::SeqCst))) else { return Ok(None); };
        if self.0.disk.available_bytes(path)? < required { return Ok(None); }
        total.fetch_add(bytes, Ordering::SeqCst);
        Ok(Some(Reservation { total, bytes }))
    }

    pub(super) async fn reserve_inspection(&self, path: &Path, bytes: u64) -> Result<Reservation> {
        let _storage = self.0.storage.lock().await;
        if let Some(reservation) = self.admit_volume(path, bytes)? { return Ok(reservation); }
        let mut state = self.0.state.lock().await;
        let reason = "Low disk space: inspection download blocked; free space and retry.";
        state.snapshot.notice = Some(reason.into());
        state.persist()?;
        Err(std::io::Error::from_raw_os_error(libc::ENOSPC)).context(reason)
    }

    pub(super) async fn reserve_space(&self, account: &str, entry: &str, bytes: u64, evictable: bool) -> Result<Reservation> {
        let _storage = self.0.storage.lock().await;
        let mut state = self.0.state.lock().await;
        let known = state.snapshot.accounts.iter().find(|known| known.identity.id == account).context("Unknown account")?;
        let budget = known.cache_bytes;
        if evictable && !pinned(known, entry) { self.evict_locked(&mut state, account, budget.saturating_sub(bytes), Some(entry))?; }
        if let Some(reservation) = self.admit_volume(&self.0.cache, bytes)? { return Ok(reservation); }
        self.evict_locked(&mut state, account, 0, Some(entry))?;
        if let Some(reservation) = self.admit_volume(&self.0.cache, bytes)? { return Ok(reservation); }
        let reason = "Low disk space: download/write blocked; protected data and acknowledged saves retained. Free disk space and retry.";
        state.snapshot.notice = Some(reason.into());
        state.persist()?;
        Err(std::io::Error::from_raw_os_error(libc::ENOSPC)).context(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn captured_cache_target_survives_descriptor_reuse_without_following_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("cache");
        fs::create_dir(&cache).unwrap();
        let cached = cache.join("contents");
        fs::write(&cached, b"cached").unwrap();
        let descriptor = fs::File::open(&cached).unwrap();
        let target = fs::read_link(format!("/proc/self/fd/{}", descriptor.as_raw_fd())).unwrap();
        let original = descriptor.metadata().unwrap();
        let unrelated = fs::File::open("/dev/null").unwrap();
        assert_eq!(unsafe { libc::dup2(unrelated.as_raw_fd(), descriptor.as_raw_fd()) }, descriptor.as_raw_fd());
        assert_eq!(cache_inode(&cache, &target), Some((original.dev(), original.ino())));
        fs::remove_file(&cached).unwrap();
        std::os::unix::fs::symlink("/dev/null", &cached).unwrap();
        assert_eq!(cache_inode(&cache, &target), None, "a replaced cache symlink must not be followed outside the cache");
    }
}
