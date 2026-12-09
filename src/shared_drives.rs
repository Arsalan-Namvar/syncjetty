use super::*;

pub(super) fn folder_entry(id: &str, name: &str, parent: &str) -> Entry {
    Entry { shortcut: None, id: id.into(), name: name.into(), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![parent.into()], modified_time: None, size: None, version: None, content_revision: None, access: None }
}

pub(super) fn shared_drives_basename(account: &Account) -> String {
    let names: HashSet<_> = account.listings.iter().filter(|listing| listing.folder_id == account.identity.root_id)
        .flat_map(|listing| &listing.entries)
        .chain(account.uploads.iter().filter(|upload| upload.parent_id == account.identity.root_id).map(|upload| &upload.entry))
        .map(Entry::mount_name).collect();
    let occupied = |name: &str| names.contains(name);
    if !occupied("Shared Drives") { return "Shared Drives".into(); }
    if !occupied("Shared Drives [Syncjetty]") { return "Shared Drives [Syncjetty]".into(); }
    for suffix in 2u64.. {
        let name = format!("Shared Drives [Syncjetty {suffix}]");
        if !occupied(&name) { return name; }
    }
    unreachable!("A finite root inventory cannot occupy every synthetic basename")
}

fn drive_basename(drive: &SharedDrive) -> String {
    let suffix = format!(" [{}]", drive.id);
    let limit = 255usize.saturating_sub(suffix.len());
    let mut name = String::with_capacity(limit.min(drive.name.len()) + suffix.len());
    for ch in drive.name.chars() {
        if ch == '/' || ch == '%' || ch.is_control() {
            let mut buffer = [0; 4];
            let bytes = ch.encode_utf8(&mut buffer).as_bytes();
            if name.len() + bytes.len() * 3 > limit { break; }
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            for byte in bytes {
                name.push('%');
                name.push(HEX[(byte >> 4) as usize] as char);
                name.push(HEX[(byte & 15) as usize] as char);
            }
        } else {
            if name.len() + ch.len_utf8() > limit { break; }
            name.push(ch);
        }
    }
    name.push_str(&suffix);
    name
}

const MEMBERSHIP_UNAVAILABLE: &str = "Membership unavailable; last-known files and pending saves retained";

pub(crate) fn containing_drive<'a>(account: &'a Account, id: &str) -> Option<&'a SharedDrive> {
    let mut pending = vec![id];
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) { continue; }
        if let Some(drive) = account.shared_drives.iter().find(|drive| drive.id == id) { return Some(drive); }
        if let Some(upload) = account.uploads.iter().find(|upload| upload.entry_id == id) { pending.push(&upload.parent_id); }
        if let Some(entry) = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == id) {
            pending.extend(entry.parents.iter().map(String::as_str));
        }
    }
    None
}

impl Engine {
    pub(super) async fn refresh_shared_drives(&self, account_id: &str) {
        let result = async {
            let credentials = self.write_credentials(account_id).await.map_err(|error| {
                error.downcast_ref::<ProviderError>().cloned().unwrap_or(ProviderError::Unavailable)
            })?;
            let mut drives = Vec::new();
            let mut page = None;
            let mut seen = HashSet::new();
            loop {
                let response = self.provider_call(account_id, self.0.dependencies.drive.shared_drives(&credentials, page.as_deref())).await?;
                for drive in response.drives {
                    if drive.id.is_empty() || drive.id == SHARED_DRIVES_ROOT || drive.name.is_empty() || drives.iter().any(|known: &SharedDrive| known.id == drive.id) {
                        return Err(ProviderError::InvalidResponse);
                    }
                    drives.push(drive);
                }
                match response.next_page {
                    Some(next) if !next.is_empty() && seen.insert(next.clone()) => page = Some(next),
                    Some(_) => return Err(ProviderError::InvalidResponse),
                    None => return Ok(drives),
                }
            }
        }.await;
        let mut state = self.0.state.lock().await;
        let Some(account) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id) else { return; };
        if !account.listings.iter().any(|listing| listing.folder_id == SHARED_DRIVES_ROOT) {
            account.listings.push(Listing { folder_id: SHARED_DRIVES_ROOT.into(), entries: vec![], state: Discovery::NotStarted, next_page: None, last_success: None, incomplete: false, change_cursor: None, retry_cursor: None, replay_pending: false, namespace_verified: false, duplicate_names: Default::default(), verified_names: Default::default(), represented_collisions: Default::default() });
        }
        match result {
            Ok(drives) => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                account.shared_drive_check = Some(now);
                account.shared_drive_error = None;
                account.discovery_holds.remove(SHARED_DRIVES_ROOT);
                for known in &mut account.shared_drives {
                    if !drives.iter().any(|drive| drive.id == known.id) {
                        known.available = false;
                        if known.error.is_none() { known.error = Some(MEMBERSHIP_UNAVAILABLE.into()); }
                        account.discovery_holds.entry(known.id.clone()).or_insert_with(|| MEMBERSHIP_UNAVAILABLE.into());
                    }
                }
                for mut drive in drives {
                    if drive.id == account.identity.root_id { continue; }
                    if let Some(known) = account.shared_drives.iter_mut().find(|known| known.id == drive.id) {
                        drive.last_success = known.last_success;
                        if known.available || known.error.as_deref().is_some_and(|error| error != MEMBERSHIP_UNAVAILABLE) {
                            drive.error = known.error.clone();
                        }
                        if !known.available && account.discovery_holds.get(&known.id).is_some_and(|reason| reason == MEMBERSHIP_UNAVAILABLE) {
                            account.discovery_holds.remove(&known.id);
                        }
                        *known = drive;
                    } else { account.shared_drives.push(drive); }
                }
                let listing = account.listings.iter_mut().find(|listing| listing.folder_id == SHARED_DRIVES_ROOT).unwrap();
                listing.entries = account.shared_drives.iter().map(|drive| folder_entry(&drive.id, &drive_basename(drive), SHARED_DRIVES_ROOT)).collect();
                listing.state = Discovery::Complete;
                listing.last_success = Some(now);
                listing.refresh_namespace();
            }
            Err(error) => {
                if matches!(error, ProviderError::Unauthorized) { account.needs_reconnect = true; }
                let reason = format!("Shared Drive discovery paused: {error}; last-known files and pending saves retained");
                account.shared_drive_error = Some(error.to_string());
                account.discovery_holds.insert(SHARED_DRIVES_ROOT.into(), reason.clone());
                account.listings.iter_mut().find(|listing| listing.folder_id == SHARED_DRIVES_ROOT).unwrap().state = Discovery::Failed(reason);
            }
        }
        if state.persist().is_err() { state.snapshot.notice = Some("Cannot persist Shared Drive discovery; retry after fixing storage".into()); }
        drop(state);
        let _ = self.invalidate_namespace(account_id).await;
    }
}
