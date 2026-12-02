use super::*;

impl Snapshot {
    /// Case-insensitive filename substring search over discovered metadata only.
    /// Coverage and freshness are reported per account, never inferred from a match.
    pub fn search_filenames(&self, query: &str) -> SearchResults {
        let query = query.trim().to_lowercase();
        let mut results = SearchResults { entries: Vec::new(), accounts: Vec::new() };
        for account in &self.accounts {
            results.accounts.push(SearchAccount {
                account_id: account.identity.id.clone(), email: account.identity.email.clone(),
                status: inventory_status(account),
            });
            if query.is_empty() { continue; }
            // Stable remote identity, not a filename or path, deduplicates entries
            // exposed in more than one discovered listing of the same account.
            let mut known = HashMap::new();
            for listing in &account.listings {
                for entry in &listing.entries {
                    let current = known.entry(entry.id.as_str()).or_insert((Some(listing), entry));
                    if listing.folder_id == SHARED_FOLDER_ID { *current = (Some(listing), entry); }
                }
            }
            for entry in &account.shortcut_targets {
                known.entry(entry.id.as_str()).or_insert((None, entry));
            }
            for (&id, &(listing, entry)) in &known {
                if namespace::hidden(account, id) || !entry.name.to_lowercase().contains(&query) { continue; }
                let (location, path_hold) = location(account, id, &known);
                let hold = listing.and_then(|listing| account.entry_hold(listing, entry)).or(path_hold)
                    .or_else(|| discovery::scope_held(account, id).then(|| "Storage/access uncertain; refresh or reconnect this account".into()));
                let native = entry.native_kind();
                let supported = entry.is_folder() || entry.is_shortcut() || !entry.mime_type.starts_with("application/vnd.google-apps.");
                let pin = account.pins.iter().find(|pin| pin.entry_id == id);
                let pinned = pin.is_some() || account.pinned_shortcuts.iter().any(|source| source == id);
                let cached = account.downloads.iter().any(|download| download.entry_id == id && download.version == entry.version && matches!(download.state, ContentState::Cached { .. }));
                let pending = account.uploads.iter().any(|upload| upload.entry_id == id && upload.state != UploadState::Uploaded);
                let mut status = Vec::new();
                if let Some(reason) = &hold { status.push(reason.clone()); }
                if entry.access.as_ref().is_some_and(|access| !access.can_edit) { status.push("Read-only".into()); }
                if native.is_some() { status.push("Browser-only; no Syncjetty offline editing or file pinning".into()); }
                else if !supported { status.push("Unsupported Google-native type; ordinary-content actions unavailable".into()); }
                else if pending { status.push("Durable local save; pending upload".into()); }
                else if cached { status.push("Downloaded".into()); }
                else if !entry.is_folder() && !entry.is_shortcut() { status.push("Cloud-only".into()); }
                if let Some(download) = account.downloads.iter().find(|download| download.entry_id == id && download.version == entry.version) {
                    match &download.state {
                        ContentState::Failed(reason) => status.push(format!("Download failed: {reason}")),
                        ContentState::Downloading => status.push("Downloading".into()),
                        _ => {}
                    }
                }
                if let Some(pin) = pin {
                    status.push(match &pin.state {
                        PinState::Available { .. } => "Pinned: available offline".into(),
                        PinState::Queued => "Pin queued".into(),
                        PinState::Downloading { .. } => "Pin downloading".into(),
                        PinState::Error(reason) => format!("Pin exception: {reason}"),
                    });
                }
                if account.work_offline { status.push("Work offline; last-known metadata".into()); }
                if account.needs_reconnect { status.push("Reconnect required".into()); }
                if !matches!(account.mount, MountState::Mounted) { status.push("Mount account for open/reveal".into()); }
                let available = account.activated && hold.is_none();
                results.entries.push(SearchResult {
                    account_id: account.identity.id.clone(), account_email: account.identity.email.clone(),
                    entry_id: id.into(), name: entry.name.clone(), location,
                    kind: if let Some((_, _, kind)) = native { kind.into() }
                        else if entry.is_folder() { "Folder".into() }
                        else if entry.is_shortcut() { "Drive shortcut".into() }
                        else { entry.mime_type.clone() },
                    status: status.join("; "),
                    can_open: available && matches!(account.mount, MountState::Mounted) && (supported || native.is_some()),
                    can_reveal: available && matches!(account.mount, MountState::Mounted),
                    can_pin: (available && supported) || pinned,
                    pinned, shortcut: entry.is_shortcut(),
                });
            }
        }
        results.entries.sort_by_cached_key(|entry| (entry.name.to_lowercase(), entry.account_email.clone(), entry.account_id.clone(), entry.entry_id.clone()));
        results
    }
}

fn inventory_status(account: &Account) -> String {
    let mut status = vec!["Discovered filenames only; not a complete cloud inventory".to_owned()];
    if !account.activated { status.push("Activation required; inventory not started".into()); }
    if account.work_offline { status.push("Work offline; last-known metadata".into()); }
    if account.paused { status.push("Paused; metadata may be stale".into()); }
    if account.needs_reconnect { status.push("Reconnect required; metadata may be stale".into()); }
    if account.checking { status.push("Checking metadata".into()); }
    if let Some(error) = &account.check_error { status.push(format!("Last check failed: {error}")); }
    if let Some(error) = &account.shared_drive_error { status.push(format!("Shared Drives unavailable: {error}")); }
    let incomplete = account.listings.iter().filter(|listing| listing.state != Discovery::Complete || listing.incomplete || listing.replay_pending).count();
    status.push(format!("{} discovered directories; {incomplete} incomplete/failed", account.listings.len()));
    for listing in &account.listings {
        if let Discovery::Failed(reason) = &listing.state { status.push(format!("Metadata unavailable: {reason}")); }
    }
    status.push(match account.last_successful_check {
        Some(time) => format!("Last successful account check: {time} (Unix seconds); not a freshness guarantee"),
        None => "No successful account-wide check yet; browse/sync to discover metadata".into(),
    });
    status.join("; ")
}

fn location<'a>(account: &Account, id: &'a str, known: &HashMap<&str, (Option<&'a Listing>, &'a Entry)>) -> (String, Option<String>) {
    let mut folder = id;
    let mut parts = Vec::new();
    let mut visited = HashSet::new();
    let mut hold = None;
    loop {
        if folder == account.identity.root_id { parts.push("My Drive".into()); break; }
        if account.shortcut_targets.iter().any(|target| target.id == folder) {
            if let Some(source) = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets)
                .find(|entry| entry.is_shortcut() && !namespace::hidden(account, &entry.id) && entry.shortcut.as_ref().is_some_and(|details| details.target_id == folder)) {
                parts.push(format!("Shortcut target: {} [{}]", source.name, source.id));
                if let Some(reason) = account.shortcut_errors.get(&source.id) { hold = Some(reason.clone()); }
                break;
            }
        }
        if folder == SHARED_FOLDER_ID { parts.push("Shared with you".into()); break; }
        if folder == SHARED_DRIVES_ROOT { parts.push("Shared Drives".into()); break; }
        if let Some(drive) = account.shared_drives.iter().find(|drive| drive.id == folder) {
            parts.push(drive.name.clone()); parts.push("Shared Drives".into());
            if !drive.available { hold = Some("Shared Drive unavailable; last-known metadata".into()); }
            break;
        }
        if !visited.insert(folder) { hold = Some("Metadata path cycle; refresh before acting".into()); parts.push("Unknown location".into()); break; }
        let Some(&(parent_listing, parent)) = known.get(folder) else {
            hold = Some("Ancestor metadata not discovered; browse or refresh before acting".into());
            parts.push(format!("Undiscovered folder [{folder}]")); break;
        };
        if namespace::hidden(account, folder) { hold = Some("Ancestor has pending local removal".into()); }
        let Some(parent_listing) = parent_listing else {
            hold = Some("Shortcut target no longer has a discovered source".into()); break;
        };
        if let Some(reason) = account.entry_hold(parent_listing, parent) { hold = Some(reason); }
        if folder != id { parts.push(parent.name.clone()); }
        folder = &parent_listing.folder_id;
    }
    parts.reverse();
    (parts.join("/"), hold)
}
