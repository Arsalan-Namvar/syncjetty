use super::*;

fn known_entry<'a>(account: &'a Account, id: &str) -> Option<&'a Entry> {
    let id = mount_entry_id(account, id);
    account
        .listings
        .iter()
        .flat_map(|listing| &listing.entries)
        .chain(&account.shortcut_targets)
        .find(|entry| entry.id == id && !namespace::hidden(account, id))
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

    fn file_pin_state(&self, account: &Account, id: &str, previous: &PinState) -> Result<PinState> {
        let entry = known_entry(account, id);
        let upload = account.uploads.iter().find(|upload| upload.entry_id == id);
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
        if let Some(listing) = account
            .listings
            .iter()
            .find(|listing| listing.entries.iter().any(|entry| entry.id == id))
        {
            if let Some(reason) = account.entry_hold(listing, entry) {
                return Ok(PinState::Error(reason));
            }
        }
        if discovery::scope_held(account, id) {
            return Ok(PinState::Error("Storage or access is uncertain; retained contents do not prove current offline availability".into()));
        }
        let download = account
            .downloads
            .iter()
            .find(|download| download.entry_id == id && download.version == entry.version);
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

    fn tree_pin_progress(&self, account: &Account, root: &str) -> Result<PinProgress> {
        let mut progress = PinProgress {
            discovery_complete: true,
            ..Default::default()
        };
        let mut pending = vec![(root.to_owned(), HashSet::new())];
        let mut completed = HashSet::new();
        while let Some((id, mut ancestors)) = pending.pop() {
            if !ancestors.insert(id.clone()) {
                progress.exceptions.push(PinException {
                    entry_id: id,
                    reason: "Shortcut/folder traversal cycle; only the originating account is used"
                        .into(),
                });
                continue;
            }
            if !completed.insert(id.clone()) {
                continue;
            }
            let Some(entry) = known_entry(account, &id) else {
                progress.discovery_complete = false;
                progress.exceptions.push(PinException {
                    entry_id: id,
                    reason: "Entry inaccessible in the originating account".into(),
                });
                continue;
            };
            if let Some(reason) = account
                .listings
                .iter()
                .find(|listing| listing.entries.iter().any(|entry| entry.id == id))
                .and_then(|listing| account.entry_hold(listing, entry))
            {
                if !entry.mime_type.starts_with("application/vnd.google-apps.") {
                    progress.entries.push(PinEntry { entry_id: id.clone(), state: PinState::Error(reason.clone()) });
                }
                progress.exceptions.push(PinException {
                    entry_id: id,
                    reason,
                });
                continue;
            }
            if discovery::scope_held(account, &id) {
                progress.discovery_complete = false;
                if !entry.mime_type.starts_with("application/vnd.google-apps.") {
                    progress.entries.push(PinEntry { entry_id: id.clone(), state: PinState::Error("Storage or access is uncertain; offline availability incomplete".into()) });
                }
                progress.exceptions.push(PinException {
                    entry_id: id,
                    reason: "Storage or access is uncertain; offline availability incomplete"
                        .into(),
                });
                continue;
            }
            if entry.is_shortcut() {
                if let Some(reason) = account.shortcut_errors.get(&id) {
                    progress.exceptions.push(PinException {
                        entry_id: id.clone(),
                        reason: reason.clone(),
                    });
                }
                if let Some(target) = entry
                    .shortcut
                    .as_ref()
                    .and_then(|details| known_entry(account, &details.target_id))
                {
                    pending.push((target.id.clone(), ancestors));
                } else {
                    progress.discovery_complete = false;
                }
            } else if entry.is_folder() {
                if let Some(listing) = account
                    .listings
                    .iter()
                    .find(|listing| listing.folder_id == id)
                {
                    if listing.state != Discovery::Complete {
                        progress.discovery_complete = false;
                    }
                    if let Discovery::Failed(reason) = &listing.state {
                        progress.exceptions.push(PinException {
                            entry_id: id.clone(),
                            reason: reason.clone(),
                        });
                    }
                    for child in &listing.entries {
                        pending.push((child.id.clone(), ancestors.clone()));
                    }
                } else {
                    progress.discovery_complete = false;
                }
            } else if entry.mime_type.starts_with("application/vnd.google-apps.") {
                progress.exceptions.push(PinException {
                    entry_id: id,
                    reason: "Native Google document: browser only, not available offline".into(),
                });
            } else {
                let previous = account
                    .pins
                    .iter()
                    .find_map(|pin| {
                        pin.progress.as_ref().and_then(|progress| {
                            progress.entries.iter().find(|entry| entry.entry_id == id)
                        })
                    })
                    .map(|entry| &entry.state)
                    .unwrap_or(&PinState::Queued);
                let state = self.file_pin_state(account, &id, previous)?;
                if let PinState::Error(reason) = &state {
                    progress.exceptions.push(PinException {
                        entry_id: id.clone(),
                        reason: reason.clone(),
                    });
                }
                progress.entries.push(PinEntry {
                    entry_id: id,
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
        for index in 0..account.pins.len() {
            let pin = &account.pins[index];
            if known_entry(account, &pin.entry_id)
                .is_some_and(|entry| entry.is_folder() || entry.is_shortcut())
            {
                let progress = self.tree_pin_progress(account, &pin.entry_id)?;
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
                                known_entry(account, &leaf.entry_id)
                                    .and_then(|entry| entry.size.as_deref()?.parse::<u64>().ok())
                                    .unwrap_or(0),
                            );
                        }
                    }
                }
                let state = if !progress.exceptions.is_empty() {
                    PinState::Error(format!(
                        "Offline availability incomplete: {} exception(s)",
                        progress.exceptions.len()
                    ))
                } else if available && progress.discovery_complete {
                    PinState::Available { bytes }
                } else if bytes > 0 {
                    PinState::Downloading { bytes, total }
                } else {
                    PinState::Queued
                };
                account.pins[index].state = state;
                account.pins[index].progress = Some(progress);
            } else {
                let state = self.file_pin_state(account, &pin.entry_id, &pin.state)?;
                let id = account.pins[index].entry_id.clone();
                if let Some(progress) = &mut account.pins[index].progress {
                    progress.discovery_complete = false;
                    progress.exceptions = vec![PinException {
                        entry_id: id,
                        reason: "Pinned root inaccessible in the originating account".into(),
                    }];
                }
                account.pins[index].state = state;
            }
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
                        // Complete discovery is shared with mounted reads, but its
                        // filtered result is not used: held names must be exceptions.
                        let retry = {
                            let state = self.0.state.lock().await;
                            state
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
                                .is_some_and(|listing| {
                                    matches!(listing.state, Discovery::Failed(_))
                                })
                        };
                        if retry {
                            let _ = self
                                .command(Command::Browse {
                                    account_id: account_id.into(),
                                    folder_id: id.clone(),
                                    more: false,
                                })
                                .await;
                        }
                        let _ = self.filesystem_listing(account_id, &id).await;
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
