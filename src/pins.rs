use super::*;

impl Engine {
    pub(super) async fn pin_file(&self, account_id: &str, entry_id: &str, pinned: bool) -> Result<()> {
        {
            let mut state = self.0.state.lock().await;
            anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
            let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id && account.activated).context("Unknown activated account")?;
            if pinned {
                let entry = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets)
                    .find(|entry| entry.id == entry_id && !namespace::hidden(account, entry_id)).context("File not discovered in this account")?;
                anyhow::ensure!(!entry.mime_type.starts_with("application/vnd.google-apps."), "Only ordinary files support this pin action. Google documents are browser-only, not offline-editable files; folders and shortcuts use their own offline controls.");
                if let Some(pin) = account.pins.iter_mut().find(|pin| pin.entry_id == entry_id) {
                    if !matches!(pin.state, PinState::Downloading { .. }) { pin.state = PinState::Queued; }
                } else { account.pins.push(FilePin { entry_id: entry_id.into(), state: PinState::Queued }); }
                self.refresh_file_pins(account)?;
            } else {
                account.pins.retain(|pin| pin.entry_id != entry_id);
            }
            state.persist()?;
        }
        if pinned {
            let engine = self.clone();
            let account_id = account_id.to_owned();
            tokio::spawn(async move { engine.sync_file_pins(&account_id).await; });
        } else {
            // Retention only: no namespace or provider mutation is involved.
            self.reclaim_cache(account_id, false).await?;
        }
        Ok(())
    }

    /// Derive availability from the exact complete version or durable local save,
    /// never from pin intent or a partial file. Progress is observed from the real
    /// provider destination without adding a provider-specific progress protocol.
    pub(super) fn refresh_file_pins(&self, account: &mut Account) -> Result<()> {
        for pin in &mut account.pins {
            let entry = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == pin.entry_id);
            let upload = account.uploads.iter().find(|upload| upload.entry_id == pin.entry_id);
            let local = upload.filter(|upload| !matches!(upload.state, UploadState::Uploaded)
                || entry.is_none_or(|entry| upload.baseline.as_ref().is_none_or(|baseline| discovery::same_content(&baseline.entry, entry))));
            let valid_length = |path: &Path| -> Result<Option<u64>> {
                match fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Ok(Some(metadata.len())),
                    Ok(_) => Ok(None),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error.into()),
                }
            };
            if let Some(upload) = local {
                if let Some(bytes) = valid_length(&self.working_path(&account.identity.id, &pin.entry_id))? {
                    if bytes == upload.entry.size.as_deref().and_then(|size| size.parse().ok()).unwrap_or(u64::MAX) {
                        pin.state = PinState::Available { bytes };
                        continue;
                    }
                }
            }
            let Some(entry) = entry else {
                pin.state = PinState::Error("Pinned file is no longer accessible in this account; retained contents do not authorize any cloud deletion.".into());
                continue;
            };
            let download = account.downloads.iter().find(|download| download.entry_id == pin.entry_id && download.version == entry.version);
            let total = entry.size.as_deref().and_then(|size| size.parse::<u64>().ok());
            let key = cache::content_key(&account.identity.id, entry);
            match download.map(|download| &download.state) {
                Some(ContentState::Cached { bytes }) if Some(*bytes) == total && valid_length(&self.0.cache.join(&key))? == total => {
                    pin.state = PinState::Available { bytes: *bytes };
                },
                Some(ContentState::Downloading) => {
                    let bytes = valid_length(&self.0.cache.join(format!("{key}.partial")))?.unwrap_or(0);
                    pin.state = PinState::Downloading { bytes, total: total.unwrap_or(0) };
                },
                Some(ContentState::Failed(_)) if account.work_offline && matches!(pin.state, PinState::Queued) => {},
                Some(ContentState::Failed(reason)) => { pin.state = PinState::Error(reason.clone()); },
                _ if matches!(pin.state, PinState::Available { .. } | PinState::Downloading { .. }) => { pin.state = PinState::Queued; },
                _ => {},
            }
        }
        Ok(())
    }

    pub(super) async fn sync_file_pins(&self, account_id: &str) {
        let locks = self.account_locks(account_id);
        let Ok(_pins) = locks.pins.try_lock() else { return; };
        let pins = {
            let mut state = self.0.state.lock().await;
            let Some(account) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id) else { return; };
            if self.refresh_file_pins(account).is_err() { return; }
            account.pins.iter().map(|pin| pin.entry_id.clone()).collect::<Vec<_>>()
        };
        for entry_id in pins {
            {
                let state = self.0.state.lock().await;
                let Some(account) = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id) else { return; };
                if self.0.stopping.load(std::sync::atomic::Ordering::SeqCst) || account.work_offline || account.needs_reconnect { return; }
                if !account.pins.iter().any(|pin| pin.entry_id == entry_id && !matches!(pin.state, PinState::Available { .. })) { continue; }
            }
            // Same content lock, validation, durable publication and failure path
            // as an explicit mounted read; concurrent readers share the transfer.
            let result = self.filesystem_content(account_id, &entry_id).await;
            drop(result);
            let mut state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id) {
                if let Err(error) = self.refresh_file_pins(account) {
                    if let Some(pin) = account.pins.iter_mut().find(|pin| pin.entry_id == entry_id) { pin.state = PinState::Error(format!("Cannot validate pinned contents: {error:#}")); }
                }
            }
            let _ = state.persist();
            drop(state);
            self.enqueue_cache_trim(account_id.to_owned());
        }
    }
}
