use super::*;

fn known_entry<'a>(account: &'a Account, id: &str) -> Option<&'a Entry> {
    account
        .listings
        .iter()
        .flat_map(|listing| &listing.entries)
        .chain(&account.shortcut_targets)
        .find(|entry| entry.id == id && !namespace::hidden(account, id))
}

// One inventory per refresh, not one full-account graph and metadata scan per leaf.
struct PinInventory<'a> {
    account: &'a Account,
    entries: HashMap<&'a str, (&'a Entry, Option<&'a Listing>)>,
    listings: HashMap<&'a str, &'a Listing>,
    downloads: HashMap<(&'a str, Option<&'a str>), &'a Download>,
    uploads: HashMap<&'a str, &'a PendingUpload>,
    previous: HashMap<&'a str, &'a PinState>,
    held: HashSet<&'a str>,
}

impl<'a> PinInventory<'a> {
    fn new(account: &'a Account) -> Self {
        let hidden = account.namespace_changes.iter().filter(|change| change.desired.is_none())
            .map(|change| change.entry_id.as_str()).collect::<HashSet<_>>();
        let mut entries = HashMap::new();
        for listing in &account.listings {
            for entry in &listing.entries {
                if !hidden.contains(entry.id.as_str()) {
                    entries.entry(entry.id.as_str()).or_insert((entry, Some(listing)));
                }
            }
        }
        for entry in &account.shortcut_targets {
            if !hidden.contains(entry.id.as_str()) {
                entries.entry(entry.id.as_str()).or_insert((entry, None));
            }
        }
        let mut held = account.discovery_holds.keys().map(|id| mount_entry_id(account, id))
            .chain(account.listings.iter().filter(|listing| listing.incomplete).map(|listing| listing.folder_id.as_str()))
            .collect::<HashSet<_>>();
        if !held.is_empty() {
            // Match discovery::scope_held membership and explicit-parent edges.
            let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
            for listing in &account.listings {
                for entry in &listing.entries {
                    children.entry(&listing.folder_id).or_default().push(&entry.id);
                    for parent in &entry.parents {
                        if parent != &listing.folder_id { children.entry(parent).or_default().push(&entry.id); }
                    }
                }
            }
            let mut pending = held.iter().copied().collect::<Vec<_>>();
            while let Some(id) = pending.pop() {
                if let Some(descendants) = children.get(id) {
                    for &child in descendants {
                        if held.insert(child) { pending.push(child); }
                    }
                }
            }
        }
        Self {
            account, entries, held,
            listings: account.listings.iter().map(|listing| (listing.folder_id.as_str(), listing)).collect(),
            downloads: account.downloads.iter().rev().map(|download| ((download.entry_id.as_str(), download.version.as_deref()), download)).collect(),
            uploads: account.uploads.iter().rev().map(|upload| (upload.entry_id.as_str(), upload)).collect(),
            previous: account.pins.iter().rev().filter_map(|pin| pin.progress.as_ref())
                .flat_map(|progress| progress.entries.iter().rev().map(|entry| (entry.entry_id.as_str(), &entry.state))).collect(),
        }
    }
}

impl Engine {
    pub(super) async fn pin_file(
        &self,
        account_id: &str,
        entry_id: &str,
        pinned: bool,
    ) -> Result<()> {
        let work = self.admit_account_work(account_id)?;
        {
            let mut state = self.0.state.lock().await;
            anyhow::ensure!(
                !self.0.stopping.load(std::sync::atomic::Ordering::SeqCst),
                "Engine shutdown in progress"
            );
            let account = state
                .snapshot
                .accounts
                .iter_mut()
                .find(|account| account.identity.id == account_id && account.activated)
                .context("Unknown activated account")?;
            if pinned {
                let entry = known_entry(account, entry_id)
                    .context("Entry not discovered in this account")?;
                anyhow::ensure!(
                    entry.is_folder()
                        || entry.is_shortcut()
                        || !entry.mime_type.starts_with("application/vnd.google-apps."),
                    "Google documents are browser-only, not offline-editable files"
                );
                if entry.is_shortcut() && !account.pinned_shortcuts.iter().any(|id| id == entry_id)
                {
                    account.pinned_shortcuts.push(entry_id.into());
                }
                if let Some(pin) = account.pins.iter_mut().find(|pin| pin.entry_id == entry_id) {
                    if !matches!(pin.state, PinState::Downloading { .. }) {
                        pin.state = PinState::Queued;
                    }
                } else {
                    account.pins.push(FilePin {
                        entry_id: entry_id.into(),
                        state: PinState::Queued,
                        progress: None,
                    });
                }
                self.refresh_file_pins(account)?;
            } else {
                account.pins.retain(|pin| pin.entry_id != entry_id);
                account.pinned_shortcuts.retain(|id| id != entry_id);
                account.shortcut_errors.remove(entry_id);
            }
            state.persist()?;
        }
        if pinned {
            let engine = self.clone();
            let work = work.clone();
            let account_id = account_id.to_owned();
            tokio::spawn(async move {
                let _work = work;
                engine.sync_file_pins(&account_id).await;
            });
        } else {
            // Retention only: no namespace or provider mutation is involved.
            self.reclaim_cache(account_id, false).await?;
        }
        Ok(())
    }

    fn file_pin_state(&self, inventory: &PinInventory<'_>, id: &str, previous: &PinState) -> Result<PinState> {
        let account = inventory.account;
        let entry = inventory.entries.get(id).map(|(entry, _)| *entry);
        let upload = inventory.uploads.get(id).copied();
        let local = upload.filter(|upload| {
            !matches!(upload.state, UploadState::Uploaded)
                || entry.is_none_or(|entry| {
                    upload
                        .baseline
                        .as_ref()
                        .is_none_or(|baseline| discovery::same_content(&baseline.entry, entry))
                })
        });
        let valid_length = |path: &Path| -> Result<Option<u64>> {
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    Ok(Some(metadata.len()))
                }
                Ok(_) => Ok(None),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        };
        if let Some(upload) = local {
            if let Some(bytes) = valid_length(&self.working_path(&account.identity.id, id))? {
                if Some(bytes)
                    == upload
                        .entry
                        .size
                        .as_deref()
                        .and_then(|size| size.parse().ok())
                {
                    return Ok(PinState::Available { bytes });
                }
            }
        }
        let Some(entry) = entry else {
            return Ok(PinState::Error("Pinned entry is no longer accessible in this account; retained contents do not authorize any cloud deletion.".into()));
        };
        if let Some((_, Some(listing))) = inventory.entries.get(id)
        {
            if let Some(reason) = account.entry_hold(listing, entry) {
                return Ok(PinState::Error(reason));
            }
        }
        if inventory.held.contains(id) {
            return Ok(PinState::Error("Storage or access is uncertain; retained contents do not prove current offline availability".into()));
        }
        let download = inventory.downloads.get(&(id, entry.version.as_deref()));
        let total = entry
            .size
            .as_deref()
            .and_then(|size| size.parse::<u64>().ok());
        let key = cache::content_key(&account.identity.id, entry);
        Ok(match download.map(|download| &download.state) {
            Some(ContentState::Cached { bytes })
                if Some(*bytes) == total && valid_length(&self.0.cache.join(&key))? == total =>
            {
                PinState::Available { bytes: *bytes }
            }
            Some(ContentState::Downloading) => PinState::Downloading {
                bytes: valid_length(&self.0.cache.join(format!("{key}.partial")))?.unwrap_or(0),
                total: total.unwrap_or(0),
            },
            Some(ContentState::Failed(_))
                if account.work_offline && matches!(previous, PinState::Queued) =>
            {
                PinState::Queued
            }
            Some(ContentState::Failed(reason)) => PinState::Error(reason.clone()),
            _ => PinState::Queued,
        })
    }

    fn tree_pin_progress(&self, inventory: &PinInventory<'_>, root: &str) -> Result<PinProgress> {
        let account = inventory.account;
        let mut progress = PinProgress {
            discovery_complete: true,
            ..Default::default()
        };
        let mut pending = vec![(root, false)];
        let mut completed = HashSet::new();
        let mut ancestors = HashSet::new();
        while let Some((id, leaving)) = pending.pop() {
            if leaving {
                ancestors.remove(id);
                continue;
            }
            if ancestors.contains(id) {
                progress.exceptions.push(PinException {
                    entry_id: id.into(),
                    reason: "Shortcut/folder traversal cycle; only the originating account is used"
                        .into(),
                });
                continue;
            }
            if !completed.insert(id) {
                continue;
            }
            ancestors.insert(id);
            pending.push((id, true));
            let Some(&(entry, listing)) = inventory.entries.get(id) else {
                progress.discovery_complete = false;
                progress.exceptions.push(PinException {
                    entry_id: id.into(),
                    reason: "Entry inaccessible in the originating account".into(),
                });
                continue;
            };
            if let Some(reason) = listing.and_then(|listing| account.entry_hold(listing, entry))
            {
                if listing.is_some_and(|listing| listing.state != Discovery::Complete || listing.incomplete || listing.replay_pending) {
                    progress.discovery_complete = false;
                }
                if !entry.mime_type.starts_with("application/vnd.google-apps.") {
                    progress.entries.push(PinEntry { entry_id: id.into(), state: PinState::Error(reason.clone()) });
                }
                progress.exceptions.push(PinException {
                    entry_id: id.into(),
                    reason,
                });
                continue;
            }
            if inventory.held.contains(id) {
                progress.discovery_complete = false;
                if !entry.mime_type.starts_with("application/vnd.google-apps.") {
                    progress.entries.push(PinEntry { entry_id: id.into(), state: PinState::Error("Storage or access is uncertain; offline availability incomplete".into()) });
                }
                progress.exceptions.push(PinException {
                    entry_id: id.into(),
                    reason: "Storage or access is uncertain; offline availability incomplete"
                        .into(),
                });
                continue;
            }
            if entry.is_shortcut() {
                if let Some(reason) = account.shortcut_errors.get(id) {
                    progress.exceptions.push(PinException {
                        entry_id: id.into(),
                        reason: reason.clone(),
                    });
                }
                if let Some(target) = entry
                    .shortcut
                    .as_ref()
                    .and_then(|details| inventory.entries.get(details.target_id.as_str()).map(|(entry, _)| *entry))
                {
                    pending.push((&target.id, false));
                } else {
                    progress.discovery_complete = false;
                }
            } else if entry.is_folder() {
                if let Some(listing) = inventory.listings.get(id)
                {
                    if listing.state != Discovery::Complete || listing.incomplete || listing.replay_pending {
                        progress.discovery_complete = false;
                    }
                    if let Discovery::Failed(reason) = &listing.state {
                        progress.exceptions.push(PinException {
                            entry_id: id.into(),
                            reason: reason.clone(),
                        });
                    }
                    for child in &listing.entries {
                        pending.push((&child.id, false));
                    }
                } else {
                    progress.discovery_complete = false;
                }
            } else if entry.mime_type.starts_with("application/vnd.google-apps.") {
                progress.exceptions.push(PinException {
                    entry_id: id.into(),
                    reason: "Native Google document: browser only, not available offline".into(),
                });
            } else {
                let previous = inventory.previous.get(id).copied().unwrap_or(&PinState::Queued);
                let state = self.file_pin_state(inventory, id, previous)?;
                if let PinState::Error(reason) = &state {
                    progress.exceptions.push(PinException {
                        entry_id: id.into(),
                        reason: reason.clone(),
                    });
                }
                progress.entries.push(PinEntry {
                    entry_id: id.into(),
                    state,
                });
            }
        }
        Ok(progress)
    }

    /// Recompute from current metadata and exact durable contents. Intent and
    /// partially written downloads are never proof of offline completion.
    pub(super) fn refresh_file_pins(&self, account: &mut Account) -> Result<()> {
        // Upgrade existing shortcut intent without losing restart recovery.
        for id in &account.pinned_shortcuts {
            if !account.pins.iter().any(|pin| pin.entry_id == *id) {
                account.pins.push(FilePin {
                    entry_id: id.clone(),
                    state: PinState::Queued,
                    progress: None,
                });
            }
        }
        if account.pins.is_empty() { return Ok(()); }
        let inventory = PinInventory::new(account);
        let mut refreshed = Vec::with_capacity(account.pins.len());
        for pin in &account.pins {
            if inventory.entries.get(pin.entry_id.as_str())
                .is_some_and(|(entry, _)| entry.is_folder() || entry.is_shortcut())
            {
                let progress = self.tree_pin_progress(&inventory, &pin.entry_id)?;
                let mut bytes = 0u64;
                let mut total = 0u64;
                let mut available = true;
                for leaf in &progress.entries {
                    match leaf.state {
                        PinState::Available { bytes: size } => {
                            bytes = bytes.saturating_add(size);
                            total = total.saturating_add(size);
                        }
                        PinState::Downloading {
                            bytes: size,
                            total: expected,
                        } => {
                            bytes = bytes.saturating_add(size);
                            total = total.saturating_add(expected);
                            available = false;
                        }
                        _ => {
                            available = false;
                            total = total.saturating_add(
                                inventory.entries.get(leaf.entry_id.as_str())
                                    .and_then(|(entry, _)| entry.size.as_deref()?.parse::<u64>().ok())
                                    .unwrap_or(0),
                            );
                        }
                    }
                }
                let state = if !progress.exceptions.is_empty() {
                    PinState::Error(format!(
                        "Offline availability incomplete: {} affected item(s)",
                        progress.exceptions.iter().map(|exception| &exception.entry_id).collect::<HashSet<_>>().len()
                    ))
                } else if available && progress.discovery_complete {
                    PinState::Available { bytes }
                } else if bytes > 0 {
                    PinState::Downloading { bytes, total }
                } else {
                    PinState::Queued
                };
                refreshed.push((state, Some(progress)));
            } else {
                let state = self.file_pin_state(&inventory, &pin.entry_id, &pin.state)?;
                let id = pin.entry_id.clone();
                let mut progress = pin.progress.clone();
                if let Some(progress) = &mut progress {
                    progress.discovery_complete = false;
                    let reason = "Pinned root inaccessible in the originating account; last-known descendants do not prove current offline availability. Pin intent and pending local work remain retained";
                    // Keep descendant identities for cache protection, not their
                    // old availability claims after scope/metadata disappears.
                    for entry in &mut progress.entries {
                        entry.state = PinState::Queued;
                    }
                    progress.exceptions = vec![PinException {
                        entry_id: id,
                        reason: reason.into(),
                    }];
                }
                refreshed.push((state, progress));
            }
        }
        drop(inventory);
        for (pin, (state, progress)) in account.pins.iter_mut().zip(refreshed) {
            pin.state = state;
            pin.progress = progress;
        }
        Ok(())
    }

    async fn pin_active(&self, account_id: &str, root: &str) -> bool {
        let state = self.0.state.lock().await;
        !self.0.stopping.load(std::sync::atomic::Ordering::SeqCst)
            && state.snapshot.accounts.iter().any(|account| {
                account.identity.id == account_id
                    && !account.work_offline
                    && !account.paused
                    && !account.needs_reconnect
                    && account.pins.iter().any(|pin| pin.entry_id == root)
            })
    }

    // Mounted reads may use a retained namespace. A pin needs current, complete
    // discovery before it can prove availability or release discovery holds.
    async fn pin_listing(&self, account_id: &str, folder_id: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        let mut restarted = false;
        let mut requested = false;
        loop {
            anyhow::ensure!(tokio::time::Instant::now() < deadline, "Pin directory discovery timed out; retry when online");
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
            anyhow::ensure!(!account.work_offline && !account.paused && !account.needs_reconnect, "Pin discovery is paused; retry when online");
            let listing = account.listings.iter().find(|listing| listing.folder_id == folder_id);
            let held = account.discovery_holds.keys().any(|id| {
                let id = mount_entry_id(account, id);
                id == folder_id || listing.is_some_and(|listing| listing.entries.iter().any(|entry| entry.id == id))
            });
            if listing.is_some_and(|listing| listing.state == Discovery::Complete && !listing.incomplete && !listing.replay_pending) && !held {
                return Ok(());
            }
            if account.listings.iter().any(|listing| listing.state == Discovery::Loading) {
                drop(state);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                continue;
            }
            anyhow::ensure!(!requested || !listing.is_some_and(|listing| matches!(listing.state, Discovery::Failed(_))), "Pin directory discovery failed; retry when access is restored");
            let more = listing.is_some_and(|listing| listing.next_page.is_some() || listing.replay_pending);
            if !more {
                anyhow::ensure!(!restarted, "Incomplete or failed pin discovery; retry when access is restored");
                restarted = true;
            }
            drop(state);
            self.command(Command::Browse { account_id: account_id.into(), folder_id: folder_id.into(), more }).await?;
            requested = true;
        }
    }

    pub(super) fn sync_file_pins<'a>(
        &'a self,
        account_id: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(BACKGROUND_WORK.scope(true, async move {
            let locks = self.account_locks(account_id);
            let _pins = locks.pins.lock().await;
            let roots = {
                let mut state = self.0.state.lock().await;
                let Some(account) = state
                    .snapshot
                    .accounts
                    .iter_mut()
                    .find(|account| account.identity.id == account_id)
                else {
                    return;
                };
                if self.refresh_file_pins(account).is_err() {
                    return;
                }
                account
                    .pins
                    .iter()
                    .map(|pin| pin.entry_id.clone())
                    .collect::<Vec<_>>()
            };
            let mut attempted = HashSet::new();
            for root in roots {
                let mut pending = vec![root.clone()];
                let mut visited = HashSet::new();
                while let Some(id) = pending.pop() {
                    if !self.pin_active(account_id, &root).await {
                        break;
                    }
                    if !visited.insert(id.clone()) {
                        continue;
                    }
                    // Repair containing directories from the outside in before
                    // provisional name/scope holds can prune a recoverable tree.
                    let directories = {
                        let state = self.0.state.lock().await;
                        let Some(account) = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id) else { break; };
                        let mut directories = Vec::new();
                        let mut ancestors = HashSet::new();
                        let mut current = id.as_str();
                        while ancestors.insert(current) {
                            let Some(listing) = account.listings.iter().find(|listing| listing.entries.iter().any(|entry| entry.id == current)) else { break; };
                            directories.push(listing.folder_id.clone());
                            current = &listing.folder_id;
                        }
                        directories.reverse();
                        if known_entry(account, &id).is_some_and(Entry::is_folder) {
                            directories.push(id.clone());
                        }
                        directories
                    };
                    for directory in directories {
                        if attempted.insert(directory.clone()) {
                            let _ = self.pin_listing(account_id, &directory).await;
                        }
                    }
                    let entry = {
                        let state = self.0.state.lock().await;
                        let Some(account) = state
                            .snapshot
                            .accounts
                            .iter()
                            .find(|account| account.identity.id == account_id)
                        else {
                            break;
                        };
                        if discovery::scope_held(account, &id) {
                            continue;
                        }
                        let entry = known_entry(account, &id);
                        if let Some(entry) = entry {
                            if account
                                .listings
                                .iter()
                                .find(|listing| listing.entries.iter().any(|entry| entry.id == id))
                                .and_then(|listing| account.entry_hold(listing, entry))
                                .is_some()
                            {
                                continue;
                            }
                        }
                        entry.cloned()
                    };
                    let Some(entry) = entry else {
                        continue;
                    };
                    if entry.is_shortcut() {
                        if let Ok(target) = self.resolve_shortcut(account_id, &id).await {
                            pending.push(target.id);
                        }
                    } else if entry.is_folder() {
                        // Use the unfiltered inventory so real held names remain
                        // visible as exceptions rather than disappearing from pins.
                        let state = self.0.state.lock().await;
                        if let Some(listing) = state
                            .snapshot
                            .accounts
                            .iter()
                            .find(|account| account.identity.id == account_id)
                            .and_then(|account| {
                                account
                                    .listings
                                    .iter()
                                    .find(|listing| listing.folder_id == id)
                            })
                        {
                            pending.extend(listing.entries.iter().map(|entry| entry.id.clone()));
                        }
                    } else if !entry.mime_type.starts_with("application/vnd.google-apps.") {
                        // Same transfer lock, validation, durable publication and
                        // failure path as explicit mounted reads.
                        drop(self.filesystem_content(account_id, &id).await);
                    }
                    let mut state = self.0.state.lock().await;
                    if let Some(account) = state
                        .snapshot
                        .accounts
                        .iter_mut()
                        .find(|account| account.identity.id == account_id)
                    {
                        let _ = self.refresh_file_pins(account);
                    }
                    let _ = state.persist();
                    drop(state);
                    self.enqueue_cache_trim(account_id.to_owned());
                }
            }
        }))
    }
}
