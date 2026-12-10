use crate::{Account, Command, ConflictChoice, ConflictReview, ContentState, DELETION_WARNING, DeletionChoice, DeletionReview, Discovery, MountState, PinState, SHARED_DRIVES_ROOT, SHARED_FOLDER_ID, Snapshot, UploadState, ipc::Client};
use anyhow::{Context, Result, bail};
use crossterm::{
    cursor::{Hide, MoveTo, Show}, event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute, queue, terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{collections::{HashMap, HashSet}, io::{self, IsTerminal, Write}, path::PathBuf, time::{Duration, Instant}};
use tokio::sync::mpsc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

struct Terminal;
impl Terminal {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        Ok(guard)
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Clone, Copy)]
enum Field { Mount, Cache }
struct Review {
    account_id: String,
    mount: String,
    cache_gib: String,
    editing: Option<Field>,
    submitting: bool,
}
struct Reply { activation: Option<String>, conflict: bool, shortcut: Option<(String, String)>, quitting: bool, result: Result<Snapshot> }

struct ConflictConfirmation {
    account_id: String,
    entry_id: String,
    review: ConflictReview,
    choice: ConflictChoice,
    submitting: bool,
}
struct DeletionConfirmation {
    account_id: String,
    entry_id: String,
    review: DeletionReview,
    choice: DeletionChoice,
    submitting: bool,
}
struct SearchView {
    query: String,
    editing: bool,
    results: crate::SearchResults,
    selected: usize,
    scroll: usize,
    follow_selection: bool,
}

impl SearchView {
    fn refresh(&mut self, snapshot: &Snapshot) {
        let results = snapshot.search_filenames(&self.query);
        let previous = self.selected;
        self.selected = self.results.entries.get(self.selected)
            .and_then(|entry| results.entries.iter().position(|candidate|
                candidate.account_id == entry.account_id && candidate.entry_id == entry.entry_id))
            .unwrap_or(self.selected).min(results.entries.len().saturating_sub(1));
        if self.selected != previous { self.follow_selection = true; }
        self.results = results;
    }
}

struct View {
    snapshot: Snapshot,
    account: usize,
    accounts_panel: bool,
    accounts_scroll: usize,
    selected: usize,
    folders: HashMap<String, Vec<(String, String)>>,
    requested: HashSet<(String, String)>,
    review: Option<Review>,
    cache_settings: Option<(String, Option<String>)>,
    resolution: Option<(String, String, crate::Entry, bool, String)>,
    resolution_panel: bool,
    error: Option<String>,
    review_visible: bool,
    conflicts_panel: bool,
    pending_panel: bool,
    pending_selected: usize,
    pending_scroll: usize,
    conflict_selected: usize,
    conflict_scroll: usize,
    conflict_confirmation: Option<ConflictConfirmation>,
    deletion_confirmation: Option<DeletionConfirmation>,
    namespace_confirmation: Option<(String, String, crate::Entry, crate::RemoteFile, bool)>,
    conflict_visible: bool,
    search: SearchView,
    search_panel: bool,
    disconnect_panel: bool,
    disconnect_path: Option<String>,
    disconnect_confirming: Option<(String, String)>,
    disconnect_visible: bool,
}

impl View {
    fn account(&self) -> Option<&Account> { self.snapshot.accounts.get(self.account) }
    fn folder(&self) -> Option<(&str, &str)> {
        let account = self.account()?;
        self.folders.get(&account.identity.id).and_then(|stack| stack.last())
            .map(|(id, name)| (id.as_str(), name.as_str()))
            .or(Some((account.identity.root_id.as_str(), "My Drive")))
    }
    fn select_account(&mut self, index: usize) {
        if index >= self.snapshot.accounts.len() || index == self.account { return; }
        self.account = index;
        self.accounts_scroll = 0;
        self.selected = 0;
        self.pending_selected = 0;
        self.pending_scroll = 0;
        self.disconnect_panel = false;
        self.disconnect_path = None;
        self.disconnect_confirming = None;
        self.conflict_selected = 0;
        self.conflict_scroll = 0;
        self.review = None;
        self.cache_settings = None;
        self.review_visible = false;
        self.resolution_panel = false;
        self.error = None;
        self.review();
    }
    fn cycle_account(&mut self, backwards: bool) {
        let count = self.snapshot.accounts.len();
        if count > 0 {
            self.select_account(if backwards { (self.account + count - 1) % count } else { (self.account + 1) % count });
        }
    }
    fn review(&mut self) {
        let Some(account) = self.account() else { self.review = None; return; };
        if matches!(account.mount, MountState::Mounted | MountState::Mounting) { self.review = None; return; }
        if self.review.as_ref().is_some_and(|review| review.account_id == account.identity.id) { return; }
        if account.activated && account.mount_identity.is_some() { return; }
        self.review = Some(Review { account_id: account.identity.id.clone(),
            mount: account.mount_path.to_string_lossy().into_owned(),
            cache_gib: (account.cache_bytes / (1024 * 1024 * 1024)).to_string(), editing: None, submitting: false });
    }
    fn send(&mut self, sender: &mpsc::Sender<Command>, command: Command) -> bool {
        match sender.try_send(command) {
            Ok(()) => { self.error = None; true }
            Err(_) => { self.error = Some("Control request queue is busy; try again shortly".into()); false }
        }
    }
    fn browse(&mut self, sender: &mpsc::Sender<Command>, more: bool) {
        let Some(account) = self.account().filter(|account| account.activated) else { return; };
        let account_id = account.identity.id.clone();
        let folder_id = self.folder().unwrap().0.to_owned();
        if more && !account.listings.iter().any(|listing| listing.folder_id == folder_id && (listing.next_page.is_some() || listing.replay_pending)) {
            self.error = Some("No next page or interrupted changes replay is available".into()); return;
        }
        if self.send(sender, Command::Browse { account_id: account_id.clone(), folder_id: folder_id.clone(), more }) {
            self.requested.insert((account_id, folder_id));
        }
    }
    fn review_conflict(&mut self, sender: &mpsc::Sender<Command>) {
        if let Some(account) = self.account() {
            if let Some(conflict) = account.conflicts.get(self.conflict_selected) {
                let command = if is_deletion_conflict(account, conflict) {
                    Command::ReviewDeletionConflict { account_id: account.identity.id.clone(), entry_id: conflict.entry_id.clone() }
                } else {
                    if account.namespace_changes.iter().any(|change| change.entry_id == conflict.entry_id) { return; }
                    Command::ReviewConflict { account_id: account.identity.id.clone(), entry_id: conflict.entry_id.clone() }
                };
                self.send(sender, command);
            }
        }
    }
    fn key(&mut self, key: KeyEvent, sender: &mpsc::Sender<Command>) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') { return false; }
        // Uppercase Q is application Quit; lowercase q only closes controls.
        // A Q typed into an editable field remains text, not an exit request.
        if self.disconnect_panel {
            if let Some(text) = &mut self.disconnect_path {
                match key.code {
                    KeyCode::Esc => self.disconnect_path = None,
                    KeyCode::Backspace => { text.pop(); },
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
                    KeyCode::Char(c) if !c.is_control() && text.len() < 4096 => text.push(c),
                    KeyCode::Enter => {
                        let destination = PathBuf::from(text.as_str());
                        if let Some(account) = self.account() {
                            if let Some(review) = self.snapshot.disconnect_reviews.iter().find(|review| review.identity.id == account.identity.id) {
                                let command = Command::ExportDisconnect { account_id: review.identity.id.clone(), review: review.revision.clone(), destination };
                                self.disconnect_path = None;
                                self.send(sender, command);
                            }
                        }
                    },
                    _ => {},
                }
            } else {
                match key.code {
                    KeyCode::Esc => { self.disconnect_panel = false; self.disconnect_confirming = None; },
                    KeyCode::Char('q') => return false,
                    KeyCode::Char('f') => {
                        if let Some(account) = self.account() { self.send(sender, Command::ReviewDisconnect { account_id: account.identity.id.clone() }); }
                        self.disconnect_confirming = None;
                    },
                    KeyCode::Char('e') if self.disconnect_visible => { self.disconnect_path = Some(String::new()); self.disconnect_confirming = None; },
                    KeyCode::Char('d') if self.disconnect_visible => {
                        self.disconnect_confirming = self.account().and_then(|account| self.snapshot.disconnect_reviews.iter()
                            .find(|review| review.identity.id == account.identity.id))
                            .map(|review| (review.identity.id.clone(), review.revision.clone()));
                    },
                    KeyCode::Char('y') if self.disconnect_visible => {
                        if let Some((account_id, revision)) = self.disconnect_confirming.take() {
                            if self.account().is_some_and(|account| account.identity.id == account_id)
                                && self.snapshot.disconnect_reviews.iter().any(|review| review.identity.id == account_id && review.revision == revision) {
                                self.send(sender, Command::Disconnect { account_id, review: revision });
                            }
                        }
                    },
                    _ => {},
                }
            }
            return true;
        }
        if key.code == KeyCode::Char('X') && !self.review.as_ref().is_some_and(|review| review.editing.is_some() || review.submitting) && self.resolution.is_none() && self.cache_settings.is_none() && !self.search_panel {
            if let Some(account) = self.account() {
                let id = account.identity.id.clone();
                self.disconnect_panel = true; self.disconnect_confirming = None;
                self.send(sender, Command::ReviewDisconnect { account_id: id });
            }
            return true;
        }
        let editing = (self.search_panel && self.search.editing) || self.resolution.is_some()
            || self.cache_settings.as_ref().is_some_and(|(_, edit)| edit.is_some())
            || self.review.as_ref().is_some_and(|review| review.editing.is_some());
        if key.code == KeyCode::Char('Q') && !editing {
            self.send(sender, Command::Quit);
            return true;
        }
        if !self.search_panel && key.code == KeyCode::Char('/') && self.cache_settings.is_none()
            && self.resolution.is_none() && self.conflict_confirmation.is_none()
            && self.deletion_confirmation.is_none() && self.namespace_confirmation.is_none()
            && !self.review.as_ref().is_some_and(|review| review.editing.is_some()) {
            self.search_panel = true;
            self.search.editing = true;
            self.search.refresh(&self.snapshot);
            self.error = None;
            return true;
        }
        if self.search_panel {
            if key.code == KeyCode::Esc { self.search_panel = false; return true; }
            if self.search.editing {
                match key.code {
                    KeyCode::Enter => self.search.editing = false,
                    KeyCode::Backspace => { self.search.query.pop(); }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => self.search.query.clear(),
                    KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => self.search.query.push(c),
                    _ => return true,
                }
                self.search.refresh(&self.snapshot);
                self.search.selected = 0;
                self.search.scroll = 0;
                self.search.follow_selection = true;
                self.error = None;
                return true;
            }
            let count = self.search.results.entries.len();
            match key.code {
                KeyCode::Char('q') => return false,
                KeyCode::Char('/') => self.search.editing = true,
                KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                    self.search.selected = match key.code {
                        KeyCode::Up => self.search.selected.saturating_sub(1),
                        KeyCode::Down => (self.search.selected + 1).min(count.saturating_sub(1)),
                        KeyCode::Home => 0,
                        _ => count.saturating_sub(1),
                    };
                    self.search.follow_selection = true;
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    self.search.scroll = if key.code == KeyCode::PageUp { self.search.scroll.saturating_sub(5) }
                        else { self.search.scroll.saturating_add(5) };
                    self.search.follow_selection = false;
                }
                KeyCode::Enter | KeyCode::Char('v' | 'p' | 'u') => {
                    if let Some(entry) = self.search.results.entries.get(self.search.selected) {
                        if key.code == KeyCode::Char('p') && entry.pinned {
                            self.error = Some("Already pinned; u unpins. Review pin exceptions in P pending work.".into());
                            return true;
                        }
                        let allowed = match key.code {
                            KeyCode::Enter => entry.can_open,
                            KeyCode::Char('v') => entry.can_reveal,
                            KeyCode::Char('u') => entry.pinned,
                            _ => entry.can_pin,
                        };
                        if !allowed {
                            self.error = Some(format!("Action unavailable: {}", entry.status));
                            return true;
                        }
                        let account_id = entry.account_id.clone();
                        let entry_id = entry.entry_id.clone();
                        let command = match key.code {
                            KeyCode::Enter => Command::Open { account_id, entry_id },
                            KeyCode::Char('v') => Command::Reveal { account_id, entry_id },
                            _ if entry.shortcut => Command::PinShortcut { account_id, entry_id, pinned: key.code == KeyCode::Char('p') },
                            _ => Command::PinFile { account_id, entry_id, pinned: key.code == KeyCode::Char('p') },
                        };
                        self.send(sender, command);
                    }
                }
                _ => {}
            }
            return true;
        }
        if let Some((account_id, editing)) = self.cache_settings.as_mut() {
            if let Some(text) = editing {
                match key.code {
                    KeyCode::Esc => *editing = None,
                    KeyCode::Backspace => { text.pop(); }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
                    KeyCode::Char(c) if c.is_ascii_digit() && text.len() < 20 => text.push(c),
                    KeyCode::Enter => {
                        let Some(cache_bytes) = cache_budget(text) else {
                            self.error = Some("Cache budget must be positive whole GiB, at most 8589934591 GiB".into());
                            return true;
                        };
                        let command = Command::SetCacheBudget { account_id: account_id.clone(), cache_bytes };
                        if self.send(sender, command) { self.cache_settings.as_mut().unwrap().1 = None; }
                    }
                    _ => {}
                }
            } else {
                match key.code {
                    KeyCode::Esc => self.cache_settings = None,
                    KeyCode::Char('q') => return false,
                    KeyCode::Char('b') => {
                        let text = self.account().map(|account| (account.cache_bytes / (1024 * 1024 * 1024)).to_string());
                        self.cache_settings.as_mut().unwrap().1 = text;
                    }
                    KeyCode::Char('E') => {
                        let command = Command::CleanCache { account_id: account_id.clone() };
                        self.send(sender, command);
                    }
                    _ => {}
                }
            }
            return true;
        }
        // Account controls are available in the overview and pending work, but
        // never steal keystrokes from editors or conflict confirmations.
        if !self.conflicts_panel && self.resolution.is_none()
            && !self.review.as_ref().is_some_and(|review| review.editing.is_some())
            && key.code == KeyCode::Char('b') && self.review.is_none() {
            if let Some(account) = self.account().filter(|account| account.activated) {
                self.send(sender, Command::SetPaused { account_id: account.identity.id.clone(), paused: !account.paused });
            }
            return true;
        }
        if self.pending_panel {
            match key.code {
                KeyCode::Char('q') => return false,
                KeyCode::Esc | KeyCode::Char('P') => self.pending_panel = false,
                KeyCode::Char('C') => {
                    self.pending_panel = false;
                    self.conflicts_panel = true;
                    self.conflict_selected = 0;
                    self.conflict_scroll = 0;
                    self.review_conflict(sender);
                }
                KeyCode::Up | KeyCode::Down => {
                    let count = self.account().map_or(0, pending_detail_count);
                    self.pending_selected = if key.code == KeyCode::Up { self.pending_selected.saturating_sub(1) }
                        else { (self.pending_selected + 1).min(count.saturating_sub(1)) };
                    self.pending_scroll = 0;
                }
                KeyCode::PageUp => self.pending_scroll = self.pending_scroll.saturating_sub(5),
                KeyCode::PageDown => self.pending_scroll = self.pending_scroll.saturating_add(5),
                KeyCode::Home => self.pending_scroll = 0,
                KeyCode::End => self.pending_scroll = usize::MAX,
                KeyCode::Tab | KeyCode::BackTab => self.cycle_account(key.code == KeyCode::BackTab),
                KeyCode::Char('s') => {
                    if let Some(account) = self.account().filter(|account| account.activated) {
                        self.send(sender, Command::SyncNow { account_id: account.identity.id.clone() });
                    }
                }
                KeyCode::Char('o') => {
                    if let Some(account) = self.account().filter(|account| account.activated) {
                        self.send(sender, Command::SetOffline { account_id: account.identity.id.clone(), offline: !account.work_offline });
                    }
                }
                KeyCode::Char('r') => {
                    if let Some(account) = self.account().filter(|account| account.needs_reconnect) {
                        self.send(sender, Command::Connect { reconnect: Some(account.identity.id.clone()) });
                    } else { self.error = Some("Reconnect is only for authorization; ask the owner to restore item permissions, then s revalidates and retries.".into()); }
                }
                _ => {},
            }
            return true;
        }
        if self.conflicts_panel {
            if key.code == KeyCode::Char('q') { return false; }
            if let Some(confirmation) = self.deletion_confirmation.as_ref() {
                match key.code {
                    KeyCode::Esc if !confirmation.submitting => self.deletion_confirmation = None,
                    KeyCode::Char('y') if !confirmation.submitting => {
                        if !self.conflict_visible {
                            self.error = Some("Enlarge terminal to read the complete deletion confirmation; nothing applied".into());
                        } else {
                            let command = Command::ResolveDeletionConflict { account_id: confirmation.account_id.clone(), entry_id: confirmation.entry_id.clone(), review: confirmation.review.clone(), choice: confirmation.choice };
                            if self.send(sender, command) { self.deletion_confirmation.as_mut().unwrap().submitting = true; }
                        }
                    }
                    _ => {},
                }
                return true;
            }
            if let Some((account_id, entry_id, local, remote, keep_local)) = self.namespace_confirmation.clone() {
                match key.code {
                    KeyCode::Esc => self.namespace_confirmation = None,
                    KeyCode::Char('y') if self.conflict_visible => {
                        if self.send(sender, Command::ResolveNamespace { account_id, entry_id, local, remote, keep_local }) { self.namespace_confirmation = None; }
                    }
                    _ => {},
                }
                return true;
            }
            if let Some(confirmation) = self.conflict_confirmation.as_ref() {
                match key.code {
                    KeyCode::Esc if !confirmation.submitting => self.conflict_confirmation = None,
                    KeyCode::Char('y') if !confirmation.submitting => {
                        if !self.conflict_visible {
                            self.error = Some("Enlarge terminal to read the complete conflict confirmation; nothing applied".into());
                        } else {
                            let command = Command::ResolveConflict { account_id: confirmation.account_id.clone(), entry_id: confirmation.entry_id.clone(), review: confirmation.review.clone(), choice: confirmation.choice };
                            if self.send(sender, command) { self.conflict_confirmation.as_mut().unwrap().submitting = true; }
                        }
                    }
                    _ => {},
                }
                return true;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('C') => self.conflicts_panel = false,
                KeyCode::Up | KeyCode::Down => {
                    let count = self.account().map_or(0, |account| account.conflicts.len());
                    self.conflict_selected = if key.code == KeyCode::Up { self.conflict_selected.saturating_sub(1) }
                        else { (self.conflict_selected + 1).min(count.saturating_sub(1)) };
                    self.conflict_scroll = 0;
                    self.review_conflict(sender);
                }
                KeyCode::PageUp => self.conflict_scroll = self.conflict_scroll.saturating_sub(5),
                KeyCode::PageDown => self.conflict_scroll = self.conflict_scroll.saturating_add(5),
                KeyCode::Char('f') => self.review_conflict(sender),
                KeyCode::Char('x' | 'k') => {
                    if let Some(account) = self.account() {
                        if let Some(conflict) = account.conflicts.get(self.conflict_selected).filter(|conflict| is_deletion_conflict(account, conflict)) {
                            if let Some(review) = &conflict.deletion_review {
                                self.deletion_confirmation = Some(DeletionConfirmation {
                                    account_id: account.identity.id.clone(), entry_id: conflict.entry_id.clone(), review: review.clone(),
                                    choice: if key.code == KeyCode::Char('x') { DeletionChoice::DeleteBoth } else { DeletionChoice::KeepEdited }, submitting: false,
                                });
                                self.conflict_visible = false;
                            } else { self.error = Some("Press f to review current deletion and surviving edited file before choosing".into()); }
                        }
                    }
                }
                KeyCode::Char('l' | 'd' | 'b') => {
                    if let Some(account) = self.account() {
                        if let Some(conflict) = account.conflicts.get(self.conflict_selected) {
                            if is_deletion_conflict(account, conflict) {
                                self.error = Some("Deletion versus edit requires x Delete both or k Keep edited file on both; neither choice applies before separate y confirmation".into());
                                return true;
                            }
                            if let Some(change) = account.namespace_changes.iter().find(|change| change.entry_id == conflict.entry_id) {
                                if matches!(key.code, KeyCode::Char('l' | 'd')) {
                                    if let (Some(local), Some(remote)) = (&change.desired, &change.observed) {
                                        self.namespace_confirmation = Some((account.identity.id.clone(), conflict.entry_id.clone(), local.clone(), remote.clone(), key.code == KeyCode::Char('l')));
                                        self.conflict_visible = false;
                                    } else { self.error = Some("Current Drive state is uncertain; namespace change remains held".into()); }
                                }
                                return true;
                            }
                            if let Some(review) = &conflict.review {
                                self.conflict_confirmation = Some(ConflictConfirmation {
                                    account_id: account.identity.id.clone(), entry_id: conflict.entry_id.clone(), review: review.clone(),
                                    choice: match key.code { KeyCode::Char('l') => ConflictChoice::KeepLocal, KeyCode::Char('d') => ConflictChoice::KeepDrive, _ => ConflictChoice::KeepBoth }, submitting: false,
                                });
                            } else { self.error = Some("Press f to review current local and Drive states before choosing".into()); }
                        }
                    }
                }
                _ => {},
            }
            return true;
        }
        if let Some((account, entry, reviewed, inspect, text)) = self.resolution.as_mut() {
            match key.code {
                KeyCode::Esc => self.resolution = None,
                KeyCode::Backspace => { text.pop(); },
                KeyCode::Char(c) if !c.is_control() => text.push(c),
                KeyCode::Enter => {
                    let command = if *inspect { Command::InspectName { account_id: account.clone(), entry_id: entry.clone(), reviewed: reviewed.clone(), destination: PathBuf::from(&*text) } }
                        else { Command::RenameRemote { account_id: account.clone(), entry_id: entry.clone(), reviewed: reviewed.clone(), name: text.clone() } };
                    self.resolution = None; self.send(sender, command);
                },
                _ => {},
            }
            return true;
        }
        if let Some(review) = self.review.as_mut().filter(|review| review.editing.is_some()) {
            let field = review.editing.unwrap();
            let text = match field { Field::Mount => &mut review.mount, Field::Cache => &mut review.cache_gib };
            match key.code {
                KeyCode::Esc | KeyCode::Enter => review.editing = None,
                KeyCode::Backspace => { text.pop(); }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
                KeyCode::Char(character) if !character.is_control() && text.len() < 4096 => {
                    if matches!(field, Field::Mount) || character.is_ascii_digit() { text.push(character); }
                }
                _ => {}
            }
            return true;
        }
        if self.accounts_panel && !matches!(key.code,
            KeyCode::Char('A' | 'b' | 'B' | 'E' | 'c' | 'q' | 's' | 'o' | 'r' | 'M' | 'U' | 'P' | 'C' | '1'..='4')
            | KeyCode::Tab | KeyCode::BackTab | KeyCode::Enter | KeyCode::Esc
            | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End) {
            return true;
        }
        match key.code {
            KeyCode::Char('A') => { self.accounts_panel = !self.accounts_panel; self.accounts_scroll = 0; }
            KeyCode::Char(number @ '1'..='4') if self.accounts_panel => self.select_account(number as usize - '1' as usize),
            KeyCode::Enter if self.accounts_panel => self.accounts_panel = false,
            KeyCode::Esc if self.accounts_panel => self.accounts_panel = false,
            KeyCode::PageUp if self.accounts_panel => self.accounts_scroll = self.accounts_scroll.saturating_sub(5),
            KeyCode::PageDown if self.accounts_panel => self.accounts_scroll = self.accounts_scroll.saturating_add(5),
            KeyCode::Home if self.accounts_panel => self.accounts_scroll = 0,
            KeyCode::End if self.accounts_panel => self.accounts_scroll = usize::MAX,
            KeyCode::Char('P') => {
                self.pending_panel = true;
                self.pending_selected = self.account().and_then(|account| {
                    let entry = self.folder().and_then(|(id, _)| account.listings.iter().find(|listing| listing.folder_id == id))?.entries.get(self.selected)?;
                    account.pins.iter().position(|pin| pin.entry_id == entry.id).map(|index| pending_count(account) + index)
                }).unwrap_or(0);
                self.pending_scroll = 0;
            }
            KeyCode::Char('C') => {
                self.conflicts_panel = true;
                self.conflict_selected = 0;
                self.conflict_scroll = 0;
                self.review_conflict(sender);
            }
            KeyCode::Char('q') => return false,
            KeyCode::Char('N') => {
                self.resolution_panel = !self.resolution_panel;
                if let Some(account) = self.account() {
                    if let Some(entry) = self.folder().and_then(|(id, _)| account.listings.iter().find(|l| l.folder_id == id)).and_then(|l| l.entries.get(self.selected)) {
                        self.send(sender, Command::ReviewName { account_id: account.identity.id.clone(), entry_id: entry.id.clone() });
                    }
                }
            },
            KeyCode::Char('R') | KeyCode::Char('D') => {
                if let Some(account) = self.account() {
                    if let Some(entry) = self.folder().and_then(|(id, _)| account.listings.iter().find(|l| l.folder_id == id)).and_then(|l| l.entries.get(self.selected)) {
                        self.resolution = Some((account.identity.id.clone(), entry.id.clone(), entry.clone(), key.code == KeyCode::Char('D'), String::new()));
                    }
                }
            },
            KeyCode::Char('c') => { self.send(sender, Command::Connect { reconnect: None }); }
            KeyCode::Esc => { self.send(sender, Command::Cancel); }
            KeyCode::Char('r') => {
                if let Some(account) = self.account() {
                    self.send(sender, Command::Connect { reconnect: Some(account.identity.id.clone()) });
                }
            }
            KeyCode::Char('o') => {
                if let Some(account) = self.account().filter(|account| account.activated) {
                    self.send(sender, Command::SetOffline { account_id: account.identity.id.clone(), offline: !account.work_offline });
                }
            }
            KeyCode::Tab | KeyCode::BackTab => self.cycle_account(key.code == KeyCode::BackTab),
            KeyCode::Char('h') => {
                if let Some(account) = self.account() {
                    let shared = self.folders.get(&account.identity.id).and_then(|stack| stack.first()).is_some_and(|(id, _)| id == SHARED_FOLDER_ID);
                    let root = if shared { (account.identity.root_id.clone(), "My Drive".into()) }
                        else { (SHARED_FOLDER_ID.to_owned(), "Shared with you".into()) };
                    self.folders.insert(account.identity.id.clone(), vec![root]);
                    self.selected = 0;
                    self.browse(sender, false);
                }
            }
            KeyCode::Char('m') => {
                if self.review.is_none() {
                    if let Some(account) = self.account().filter(|account| !matches!(account.mount, MountState::Mounted | MountState::Mounting)) {
                        self.review = Some(Review { account_id: account.identity.id.clone(), mount: account.mount_path.to_string_lossy().into_owned(), cache_gib: (account.cache_bytes / (1024 * 1024 * 1024)).to_string(), editing: None, submitting: false });
                    }
                }
                if let Some(review) = self.review.as_mut().filter(|review| !review.submitting) { review.editing = Some(Field::Mount); }
            }
            KeyCode::Char('b') if self.review.is_some() => {
                if let Some(review) = self.review.as_mut().filter(|review| !review.submitting) { review.editing = Some(Field::Cache); }
            }
            KeyCode::Char('B') => {
                if self.review.is_none() {
                    if let Some(account) = self.account().filter(|account| account.activated) {
                        self.cache_settings = Some((account.identity.id.clone(), Some((account.cache_bytes / (1024 * 1024 * 1024)).to_string())));
                    }
                }
            }
            KeyCode::Char('E') if self.review.is_none() => {
                if let Some(account) = self.account().filter(|account| account.activated) {
                    let account_id = account.identity.id.clone();
                    self.cache_settings = Some((account_id.clone(), None));
                    self.send(sender, Command::CleanCache { account_id });
                }
            }
            KeyCode::Char('M') => {
                if let Some(account) = self.account().filter(|account| account.activated) {
                    self.send(sender, Command::Mount { account_id: account.identity.id.clone() });
                }
            }
            KeyCode::Char('U') => {
                if let Some(account) = self.account().filter(|account| account.activated) {
                    self.send(sender, Command::Unmount { account_id: account.identity.id.clone() });
                }
            }
            KeyCode::Char('y') => {
                if let Some(review) = self.review.as_ref().filter(|review| !review.submitting) {
                    if !self.review_visible {
                        self.error = Some("Enlarge the terminal to read the complete activation review before approval".into());
                        return true;
                    }
                    let Some(cache_bytes) = cache_budget(&review.cache_gib) else {
                        self.error = Some("Cache budget must be positive whole GiB, at most 8589934591 GiB".into()); return true;
                    };
                    let command = Command::Activate { account_id: review.account_id.clone(), mount_path: PathBuf::from(&review.mount), cache_bytes, accept_deletion: true };
                    if self.send(sender, command) { self.review.as_mut().unwrap().submitting = true; }
                }
            }
            KeyCode::Char('g') => {
                if let Some(account) = self.account().filter(|account| account.activated) {
                    let id = account.identity.id.clone();
                    let root = account.identity.root_id.clone();
                    let stack = self.folders.entry(id).or_insert_with(|| vec![(root, "My Drive".into())]);
                    if stack.last().is_none_or(|(folder, _)| folder != SHARED_DRIVES_ROOT) {
                        stack.push((SHARED_DRIVES_ROOT.into(), "Shared Drives".into()));
                    }
                    self.selected = 0;
                    self.browse(sender, false);
                }
            }
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                if let Some(account) = self.account() {
                    let count = self.folder().and_then(|(id, _)| account.listings.iter().find(|listing| listing.folder_id == id)).map_or(0, |listing| listing.entries.len());
                    self.selected = (self.selected + 1).min(count.saturating_sub(1));
                }
            }
            KeyCode::Char('p' | 'u') => {
                if let Some(account) = self.account() {
                    if let Some(entry) = self.folder().and_then(|(id, _)| account.listings.iter().find(|listing| listing.folder_id == id)).and_then(|listing| listing.entries.get(self.selected)) {
                        let pin = account.pins.iter().find(|pin| pin.entry_id == entry.id);
                        if entry.is_shortcut() {
                            let pinned = key.code == KeyCode::Char('p') && (!account.pinned_shortcuts.contains(&entry.id) || pin.is_some_and(|pin| matches!(pin.state, PinState::Error(_))));
                            self.send(sender, Command::PinShortcut { account_id: account.identity.id.clone(), entry_id: entry.id.clone(), pinned });
                        } else if !entry.is_folder() && (entry.native_kind().is_some() || entry.mime_type.starts_with("application/vnd.google-apps.")) {
                            self.error = Some("Google-native documents are browser-only; offline file pinning is not supported".into());
                        } else {
                            let pinned = key.code == KeyCode::Char('p') && pin.is_none_or(|pin| matches!(pin.state, PinState::Error(_)));
                            self.send(sender, Command::PinFile { account_id: account.identity.id.clone(), entry_id: entry.id.clone(), pinned });
                        }
                    }
                }
            }
            KeyCode::Enter => {
                if let Some(account) = self.account().filter(|account| account.activated) {
                    let entry = self.folder().and_then(|(id, _)| account.listings.iter().find(|listing| listing.folder_id == id))
                        .and_then(|listing| listing.entries.get(self.selected));
                    if let Some(entry) = entry {
                        let account_id = account.identity.id.clone();
                        if entry.is_shortcut() {
                            self.send(sender, Command::ResolveShortcut { account_id, entry_id: entry.id.clone() });
                        } else if entry.is_folder() {
                            // Held names still remain navigable in the metadata browser.
                            let root = account.identity.root_id.clone();
                            let entry = (entry.id.clone(), entry.name.clone());
                            self.folders.entry(account_id).or_insert_with(|| vec![(root, "My Drive".into())]).push(entry);
                            self.selected = 0;
                            self.browse(sender, false);
                        } else {
                            self.send(sender, Command::Open { account_id, entry_id: entry.id.clone() });
                        }
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(account) = self.account() {
                    let id = account.identity.id.clone();
                    if let Some(stack) = self.folders.get_mut(&id).filter(|stack| stack.len() > 1) { stack.pop(); }
                    self.selected = 0;
                }
            }
            KeyCode::Char('n') => self.browse(sender, true),
            KeyCode::Char('f') => self.browse(sender, false),
            KeyCode::Char('s') => {
                if let Some(account) = self.account().filter(|account| account.activated) {
                    self.send(sender, Command::SyncNow { account_id: account.identity.id.clone() });
                }
            }
            _ => {}
        }
        true
    }
}

fn cache_budget(text: &str) -> Option<u64> {
    text.parse::<u64>().ok()?.checked_mul(1024 * 1024 * 1024)
        .filter(|bytes| *bytes > 0 && *bytes <= i64::MAX as u64)
}

fn safe(text: &str) -> String {
    text.chars().map(|character| {
        if character.is_control() || character.width().is_none() || matches!(character, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') { ' ' } else { character }
    }).collect()
}
fn wrap(lines: &mut Vec<String>, text: &str, width: usize) {
    let text = safe(text);
    let mut line = String::new();
    let mut count = 0;
    for character in text.chars() {
        let columns = character.width().unwrap_or(0);
        if columns > 0 && count + columns > width && !line.is_empty() {
            lines.push(std::mem::take(&mut line)); count = 0;
        }
        line.push(character); count += columns;
    }
    if !line.is_empty() { lines.push(line); }
}

fn clipped_end(text: &str, width: usize) -> usize {
    let mut columns = 0;
    let mut end = 0;
    for (offset, character) in text.char_indices() {
        columns += character.width().unwrap_or(0);
        if columns > width { break; }
        end = offset + character.len_utf8();
    }
    end
}

fn connection_status(account: &Account) -> &'static str {
    if account.work_offline { "Work offline - o reconnects network; cached files and pending saves retained" }
    else if account.needs_reconnect { "Authorization paused - r reconnects in browser; pending work retained" }
    else { "Online - o works offline" }
}

fn account_control_lines(lines: &mut Vec<String>, account: &Account, width: usize) {
    wrap(lines, connection_status(account), width);
    wrap(lines, if account.paused { "Paused - b Resume; automatic checks, uploads and pins suspended" }
        else { "Background active - b Pause" }, width);
    wrap(lines, &format!("{} | Last successful check (Unix seconds): {}", if account.checking { "Checking metadata" } else { "Not checking" }, checked(account.last_successful_check)), width);
    if let Some(error) = &account.check_error {
        wrap(lines, &format!("Check failed: {error} | o online if offline; r reconnect if authorization required; s retry"), width);
    }
}

fn mount_status(account: &Account) -> String {
    match &account.mount {
        MountState::Unmounted => "Unmounted - M mounts streamed drive".into(),
        MountState::Mounting => "Mounting streamed drive; please wait".into(),
        MountState::Mounted => "Mounted - U safely unmounts".into(),
        MountState::Failed(error) => format!("Mount failed: {error} - M retries; U safely unmounts"),
    }
}

fn aggregate_pin_status(pin: &crate::FilePin) -> Option<String> {
    let progress = pin.progress.as_ref()?;
    let available = progress.entries.iter().filter(|entry| matches!(entry.state, PinState::Available { .. })).count();
    let bytes: u64 = progress.entries.iter().map(|entry| match entry.state {
        PinState::Available { bytes } | PinState::Downloading { bytes, .. } => bytes,
        _ => 0,
    }).sum();
    let complete = progress.discovery_complete && progress.exceptions.is_empty() && available == progress.entries.len();
    let status = if complete { "available offline" } else if matches!(pin.state, PinState::Error(_)) { "error" } else { "in progress" };
    let text = format!("pinned: {status} | P details | {available}/{} ordinary files available | {bytes} bytes downloaded | discovery {} | p {} | u unpin", progress.entries.len(), if progress.discovery_complete { "complete" } else { "incomplete" }, if matches!(pin.state, PinState::Error(_)) { "retry" } else { "unpin" });
    Some(text)
}

fn content_status(account: &Account, entry: &crate::Entry) -> String {
    let local_status = if let Some(conflict) = account.conflicts.iter().find(|conflict| conflict.entry_id == entry.id) {
        Some(format!("Pending conflict: {}; local contents retained; upload held for review", conflict.reason))
    } else {
        account.uploads.iter().find(|upload| upload.entry_id == entry.id || upload.remote_id.as_deref() == Some(entry.id.as_str())).map(upload_status)
    };
    if entry.is_shortcut() || entry.is_folder() || entry.native_kind().is_some() {
        if let Some(status) = local_status { return status; }
    }
    if entry.is_shortcut() {
        let target = entry.shortcut.as_ref().map_or("missing target metadata", |details| details.target_id.as_str());
        let status = account.pins.iter().find(|pin| pin.entry_id == entry.id).and_then(aggregate_pin_status)
            .unwrap_or_else(|| account.shortcut_errors.get(&entry.id).cloned().unwrap_or_else(|| if account.pinned_shortcuts.contains(&entry.id) { "offline requested | p unpin | u unpin".into() } else { "Enter follows; p pins target".into() }));
        return format!("Drive shortcut -> {target} | account: {} | {status}", account.identity.email);
    }
    if entry.is_folder() {
        return account.pins.iter().find(|pin| pin.entry_id == entry.id).and_then(aggregate_pin_status).unwrap_or_else(|| "folder | p pin offline recursively".into());
    }
    if let Some((_, _, kind)) = entry.native_kind() { return format!("{kind} | browser: {} | original: {} | mounted: {} | browser only; no offline editing or file pin/download", entry.native_url().unwrap_or_default(), entry.name, entry.mount_name()); }
    if let Some(pin) = account.pins.iter().find(|pin| pin.entry_id == entry.id) {
        let status: String = match &pin.state {
            PinState::Queued => "pinned: queued for offline download | p unpin".into(),
            PinState::Downloading { bytes, total } => format!("pinned: downloading {bytes}/{total} bytes | p unpin"),
            PinState::Available { bytes } => format!("pinned: available offline ({bytes} bytes) | p unpin"),
            PinState::Error(error) => return format!("pinned: error | p retry | u unpin{} | {error}", local_status.map(|local| format!(" | {local}")).unwrap_or_default()),
        };
        return match local_status { Some(local) => format!("{status} | {local}"), None => status };
    }
    if let Some(status) = local_status { return status; }
    match account.downloads.iter().find(|download| download.entry_id == entry.id && download.version == entry.version).map(|download| &download.state) {
        Some(ContentState::Downloading) => "downloading".into(),
        Some(ContentState::Cached { bytes }) => format!("cached: {bytes} bytes | p pin offline"),
        Some(ContentState::Failed(error)) => format!("read failed: {error}; Enter retries"),
        Some(ContentState::Evicted) => "cloud-only (evicted); Enter downloads again".into(),
        None => "cloud-only | p pin offline".into(),
    }
}

fn upload_status(upload: &crate::PendingUpload) -> String {
    match &upload.state {
        UploadState::Pending => "Pending upload - local save retained; not cloud complete".into(),
        UploadState::Uploading => "Pending upload - uploading; not cloud complete".into(),
        UploadState::Uploaded if upload.committed_generation == upload.generation => "Uploaded - cloud confirmed".into(),
        UploadState::Uploaded => "Pending upload - newer local save not cloud complete".into(),
        UploadState::Failed(error) => format!("Pending upload - upload failed: {error}; local contents retained; s retries"),
    }
}

fn sync_status(account: &Account) -> Option<String> {
    if let Some(change) = account.namespace_changes.first() {
        return Some(format!("Pending namespace changes ({}): {} | {} | {}", account.namespace_changes.len(), change.entry_id,
            change.desired.as_ref().map(|entry| format!("rename/move to {} in {}", entry.name, entry.parents.join(", "))).unwrap_or_else(|| "PERMANENT deletion".into()),
            change.error.as_deref().unwrap_or("durable locally; awaiting Drive confirmation")));
    }
    if let Some(conflict) = account.conflicts.first() {
        let name = account.uploads.iter().find(|upload| upload.entry_id == conflict.entry_id)
            .map_or(conflict.entry_id.as_str(), |upload| upload.entry.name.as_str());
        return Some(format!("Pending conflict ({}): {name}: {}; local contents retained; upload held for review", account.conflicts.len(), conflict.reason));
    }
    account.uploads.iter().find(|upload| !matches!(upload.state, UploadState::Uploaded) || upload.committed_generation != upload.generation)
        .or_else(|| account.uploads.last())
        .map(|upload| format!("{}: {}", upload.entry.name, upload_status(upload)))
}

fn checked(time: Option<u64>) -> String {
    time.map_or_else(|| "never".into(), |time| time.to_string())
}

fn account_progress(account: &Account) -> String {
    let loading = account.listings.iter().filter(|listing| matches!(listing.state, Discovery::Loading)).count();
    let complete = account.listings.iter().filter(|listing| matches!(listing.state, Discovery::Complete)).count();
    let failed = account.listings.iter().filter(|listing| matches!(listing.state, Discovery::Failed(_))).count();
    let partial = account.listings.iter().filter(|listing| matches!(listing.state, Discovery::Partial)).count();
    let downloading = account.downloads.iter().filter(|download| matches!(download.state, ContentState::Downloading)).count();
    let uploading = account.uploads.iter().filter(|upload| matches!(upload.state, UploadState::Uploading)).count();
    format!("Progress: discovery {complete}/{} complete, {loading} loading, {partial} partial, {failed} failed | {downloading} downloads, {uploading} uploads active | {} pending, {} conflicts", account.listings.len(), pending_count(account), account.conflicts.len())
}

fn pin_summary(account: &Account) -> String {
    let (mut queued, mut downloading, mut available, mut errors) = (0, 0, 0, 0);
    for pin in &account.pins {
        match pin.state {
            PinState::Queued => queued += 1,
            PinState::Downloading { .. } => downloading += 1,
            PinState::Available { .. } => available += 1,
            PinState::Error(_) => errors += 1,
        }
    }
    format!("Pinned items: {} | queued: {queued} | downloading: {downloading} | available offline: {available} | errors: {errors}", account.pins.len())
}


fn accounts_lines(view: &mut View, width: usize, height: usize) -> Vec<String> {
    let mut lines = Vec::new();
    wrap(&mut lines, "ACCOUNTS OVERVIEW | 1-4 select | Tab/Shift-Tab account | A/Enter close | PgUp/PgDn/Home/End scroll | q close TUI | Q Quit app", width);
    if let Some(error) = &view.error { wrap(&mut lines, &format!("Error: {error}"), width); }
    if let Some(notice) = &view.snapshot.notice { wrap(&mut lines, &format!("Daemon notice: {notice}"), width); }
    wrap(&mut lines, &format!("Desktop notifications: {} ({} pending problems; dismissal never resolves work)", view.snapshot.notifications.status, view.snapshot.notifications.problems.len()), width);
    if let Some(error) = &view.snapshot.drive_presentation_error { wrap(&mut lines, &format!("Desktop devices: {error}"), width); }
    wrap(&mut lines, "Controls target selected account: b Pause/Resume | s Sync now (metadata even paused) | o Work offline/online | r browser reconnect | M mount | U safe unmount | B cache budget | E clean cache | c add account", width);
    if let Some(account) = view.account() {
        if let Some(error) = view.snapshot.drive_unmount_errors.get(&account.identity.id) { wrap(&mut lines, error, width); }
        wrap(&mut lines, &format!("Selected account {}/{}: {} | stable ID: {}", view.account + 1, view.snapshot.accounts.len(), account.identity.email, account.identity.id), width);
    }
    if view.snapshot.authorizing { wrap(&mut lines, "Authorizing: finish sign-in in your browser. Close overview, then Esc to cancel.", width); }
    let header = lines.len();
    let mut blocks = Vec::new();
    for (index, account) in view.snapshot.accounts.iter().enumerate() {
        let mut block = Vec::new();
        wrap(&mut block, &format!("{} {}. {} ({}) | ID: {}", if index == view.account { ">" } else { " " }, index + 1, account.identity.email, account.identity.name, account.identity.id), width);
        account_control_lines(&mut block, account, width);
        wrap(&mut block, &format!("Mount: {} | {}", if account.activated { mount_status(account) } else { "Pending activation review - Enter opens review".into() }, account.mount_path.display()), width);
        wrap(&mut block, &account_progress(account), width);
        wrap(&mut block, &pin_summary(account), width);
        if let Some(status) = sync_status(account) { wrap(&mut block, &status, width); }
        if let Some(error) = &account.shared_drive_error { wrap(&mut block, &format!("Shared Drives: {error}"), width); }
        for (identity, reason) in &account.discovery_holds { wrap(&mut block, &format!("Discovery paused | ID: {identity} | {reason}"), width); }
        for listing in &account.listings {
            if let Discovery::Failed(error) = &listing.state { wrap(&mut block, &format!("Discovery failed | ID: {} | {error}", listing.folder_id), width); }
        }
        blocks.push(block);
    }
    let all_fit = header + blocks.iter().map(Vec::len).sum::<usize>() <= height;
    if !all_fit {
        // Keep the selected account's state and controls visible on small terminals.
        // The full four-account overview returns when there is room for every block.
        if let Some(block) = blocks.get(view.account) { lines.extend(block.iter().cloned()); }
        wrap(&mut lines, "Other accounts: 1-4 or Tab/Shift-Tab; enlarge terminal for all accounts.", width);
    } else {
        for block in blocks { lines.extend(block); }
    }
    if view.snapshot.accounts.is_empty() { wrap(&mut lines, "No connected accounts. Press c to connect Google Drive.", width); }
    let visible = height.saturating_sub(1);
    view.accounts_scroll = view.accounts_scroll.min(lines.len().saturating_sub(visible));
    if lines.len() > height {
        let start = view.accounts_scroll;
        let end = (start + visible).min(lines.len());
        lines.drain(end..);
        lines.drain(..start);
        lines.insert(0, "ACCOUNTS OVERVIEW | PgUp/PgDn/Home/End scroll; 1-4 select; A closes".into());
    }
    lines
}

fn capabilities(account: &Account, entry: &crate::Entry) -> String {
    match account.remote_files.iter().find(|remote| remote.entry.id == entry.id) {
        Some(remote) => format!("Capabilities (inspected): can_edit={} | can_add_children={}", remote.can_edit, remote.can_add_children),
        None => "Capabilities: not inspected; no permission assumptions".into(),
    }
}

fn pending_upload(upload: &crate::PendingUpload) -> bool {
    !matches!(upload.state, UploadState::Uploaded) || upload.committed_generation != upload.generation
}

fn pending_count(account: &Account) -> usize {
    account.uploads.iter().filter(|upload| pending_upload(upload)).count() + account.namespace_changes.len()
}

fn pending_detail_count(account: &Account) -> usize {
    pending_count(account) + account.pins.len()
}

fn pending_lines(view: &mut View, width: usize, height: usize) -> Vec<String> {
    let mut details = Vec::new();
    let mut count = 0;
    if let Some(account) = view.account() {
        count = pending_detail_count(account);
        let index = view.pending_selected.min(count.saturating_sub(1));
        wrap(&mut details, &format!("Account: {} ({}) | stable account ID: {}", account.identity.email, account.identity.name, account.identity.id), width);
        let mut uploads = account.uploads.iter().filter(|upload| pending_upload(upload));
        let upload_count = uploads.clone().count();
        let entry_id = if let Some(upload) = uploads.nth(index) {
            wrap(&mut details, &format!("Item: {} | stable item ID: {} | remote ID: {}", upload.entry.name, upload.entry_id, upload.remote_id.as_deref().unwrap_or("not yet assigned")), width);
            wrap(&mut details, &format!("Requested action: {} | parent ID: {}", if upload.baseline.is_none() { "CREATE and upload contents" } else { "WRITE contents" }, upload.parent_id), width);
            wrap(&mut details, &upload_status(upload), width);
            if upload.write_denied { wrap(&mut details, "Write permission blocked. Accepted local bytes are retained; remote completion is NOT confirmed.", width); }
            Some(upload.entry_id.as_str())
        } else if let Some(change) = account.namespace_changes.get(index.saturating_sub(upload_count)) {
            wrap(&mut details, &format!("Item: {} | stable item ID: {}", change.original.name, change.entry_id), width);
            if let Some(desired) = &change.desired {
                let action = match (desired.name != change.original.name, desired.parents != change.original.parents) {
                    (true, true) => "RENAME and MOVE",
                    (true, false) => "RENAME",
                    (false, true) => "MOVE",
                    (false, false) => "CREATE",
                };
                wrap(&mut details, &format!("Requested action: {action} | from: {} in {} | to: {} in {}", change.original.name, change.original.parents.join(", "), desired.name, desired.parents.join(", ")), width);
            } else {
                wrap(&mut details, "Requested action: PERMANENT DELETE; locally hidden, NOT confirmed deleted remotely. No Trash or access-removal substitute.", width);
                if change.original.is_folder() { wrap(&mut details, "Remote folder deletion is held in this release; retry cannot bypass the safe-deletion hold.", width); }
            }
            wrap(&mut details, &format!("Pending namespace change: {}", change.error.as_deref().unwrap_or("Intent durable locally; awaiting Drive confirmation")), width);
            Some(change.entry_id.as_str())
        } else if let Some(pin) = account.pins.get(index.saturating_sub(pending_count(account))) {
            wrap(&mut details, &format!("Offline pin | stable item ID: {}", pin.entry_id), width);
            if let Some(status) = aggregate_pin_status(pin) { wrap(&mut details, &status, width); }
            else { wrap(&mut details, &format!("Pin state: {:?}", pin.state), width); }
            if let Some(progress) = &pin.progress {
                for exception in &progress.exceptions {
                    wrap(&mut details, &format!("Exception | entry ID: {}", exception.entry_id), width);
                    wrap(&mut details, &exception.reason, width);
                }
                for entry in &progress.entries {
                    if let PinState::Error(reason) = &entry.state {
                        wrap(&mut details, &format!("Exception | entry ID: {}", entry.entry_id), width);
                        wrap(&mut details, reason, width);
                    }
                }
            }
            if let PinState::Error(reason) = &pin.state { wrap(&mut details, reason, width); }
            None
        } else {
            wrap(&mut details, "No pending work. Completed uploads are not pending operations.", width);
            None
        };
        if let Some(conflict) = entry_id.and_then(|id| account.conflicts.iter().find(|conflict| conflict.entry_id == id)) {
            wrap(&mut details, &format!("Conflict: {} | C opens conflict review; retry does not choose a version.", conflict.reason), width);
        }
        account_control_lines(&mut details, account, width);
        if let Some(message) = view.error.as_ref().or(view.snapshot.notice.as_ref()) { wrap(&mut details, &format!("Status: {message}"), width); }
        if index < pending_count(account) {
            wrap(&mut details, "Remote completion is NOT confirmed. Accepted local bytes and requested intent remain pending until Drive confirms success.", width);
            wrap(&mut details, "Recovery: ask the owner to restore the requested item/parent permissions, then s revalidates current access and remote state before retrying this account's pending work. Changed remote content goes to C conflicts, not an overwrite.", width);
            wrap(&mut details, "r reconnect is only for account authorization, not item permissions. b resumes background uploads/pins; o goes online independently. s checks metadata even paused, but never uploads while paused or accesses Drive offline.", width);
        }
    } else { wrap(&mut details, "No connected accounts.", width); }
    let available = height.saturating_sub(2).max(1);
    let offset = view.pending_scroll.min(details.len().saturating_sub(available));
    view.pending_scroll = offset;
    let mut lines = vec![format!("PENDING WORK / OFFLINE PINS {}/{} | Up/Down select | Tab account | P/Esc close", if count == 0 { 0 } else { view.pending_selected.min(count - 1) + 1 }, count)];
    lines.extend(details.iter().skip(offset).take(available).cloned());
    lines.push(format!("PgUp/PgDn/Home/End details {}/{} | b Pause/Resume | o offline | s Sync now | r auth | C conflicts | q close", offset + 1, details.len()));
    lines
}

fn shared_status(view: &View, account: &Account, folder: &str, selected: Option<&crate::Entry>) -> Vec<String> {
    let stack = view.folders.get(&account.identity.id);
    let drive = selected.and_then(|entry| account.shared_drives.iter().find(|drive| drive.id == entry.id))
        .or_else(|| account.shared_drives.iter().find(|drive| drive.id == folder))
        .or_else(|| {
            if folder == SHARED_DRIVES_ROOT { return None; }
            stack.and_then(|stack| stack.iter().rev().find_map(|(id, _)| account.shared_drives.iter().find(|drive| drive.id == *id)))
        });
    if folder != SHARED_DRIVES_ROOT && drive.is_none() { return Vec::new(); }
    let mut lines = Vec::new();
    if let Some(drive) = drive {
        lines.push(format!("Shared Drive: {}", drive.name));
        lines.push(format!("Stable drive ID: {} | available: {}", drive.id, drive.available));
        lines.push(format!("Drive error: {}", drive.error.as_deref().unwrap_or("none")));
        lines.push(format!("Drive last successful check (Unix seconds): {}", checked(drive.last_success)));
        let root_check = account.listings.iter().find(|listing| listing.folder_id == drive.id).and_then(|listing| listing.last_success);
        lines.push(format!("Drive root listing last successful check (Unix seconds): {}", checked(root_check)));
    }
    lines.push(format!("Membership error: {}", account.shared_drive_error.as_deref().unwrap_or("none")));
    lines.push(format!("Membership last successful check (Unix seconds): {}", checked(account.shared_drive_check)));
    lines
}

fn entry_hold(account: &Account, _folder: &str, listing: &crate::Listing, entry: &crate::Entry) -> Option<String> {
    account.entry_hold(listing, entry)
}

fn entry_permissions(entry: &crate::Entry) -> &'static str {
    match &entry.access {
        None => "Permissions unknown; refresh or ask owner before writing",
        Some(access) if !access.can_edit && !access.can_add_children => "Read-only; pin later. Ask owner for edit/add permission",
        Some(access) if entry.is_folder() && !access.can_add_children => "Can edit; cannot add children. Ask owner for add permission",
        Some(access) if !access.can_edit => "Can add children; cannot edit. Ask owner for edit permission",
        Some(_) => "Can edit and add children",
    }
}

fn entry_owners(entry: &crate::Entry) -> String {
    format!("Owners: {}", entry.access.as_ref().filter(|access| !access.owners.is_empty())
        .map(|access| access.owners.join(", ")).unwrap_or_else(|| "unknown".into()))
}

fn conflict_choice(choice: ConflictChoice) -> &'static str {
    match choice {
        ConflictChoice::KeepLocal => "KEEP LOCAL: replace reviewed Drive contents with the local version",
        ConflictChoice::KeepDrive => "KEEP DRIVE: replace local contents with the reviewed Drive version",
        ConflictChoice::KeepBoth => "KEEP BOTH: local keeps its name; Drive copy gets a dated Drive-conflict suffix and collision counter",
    }
}

fn is_deletion_conflict(account: &Account, conflict: &crate::PendingConflict) -> bool {
    conflict.deletion_review.is_some()
        || account.namespace_changes.iter().any(|change| change.entry_id == conflict.entry_id && change.desired.is_none())
        || ["deletion versus", "move outside"].iter().any(|needle| conflict.reason.as_bytes().windows(needle.len()).any(|part| part.eq_ignore_ascii_case(needle.as_bytes())))
}

fn deletion_conflict_lines(view: &mut View, width: usize, height: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let Some(account) = view.account() else { return lines; };
    let confirming = view.deletion_confirmation.as_ref();
    let conflict = if let Some(confirmation) = confirming {
        account.conflicts.iter().find(|conflict| conflict.entry_id == confirmation.entry_id)
    } else { account.conflicts.get(view.conflict_selected) };
    wrap(&mut lines, "DELETION VERSUS EDIT | Up/Down select | f review | C/Esc close | q close TUI", width);
    wrap(&mut lines, &format!("Account: {} ({}) | stable ID: {}", account.identity.email, account.identity.name, account.identity.id), width);
    account_control_lines(&mut lines, account, width);
    wrap(&mut lines, &format!("Local mount: {}", account.mount_path.display()), width);
    if let Some(message) = view.error.as_ref().or(view.snapshot.notice.as_ref()) { wrap(&mut lines, message, width); }
    let entry_id = confirming.map(|confirmation| confirmation.entry_id.as_str()).or_else(|| conflict.map(|conflict| conflict.entry_id.as_str())).unwrap_or("unknown");
    wrap(&mut lines, &format!("Selected item ID: {entry_id} | x Delete both / k Keep edited file on both"), width);
    let mut details = Vec::new();
    if let Some(conflict) = conflict { wrap(&mut details, &format!("Pending: {}", conflict.reason), width); }
    let review = confirming.map(|confirmation| &confirmation.review).or_else(|| conflict.and_then(|conflict| conflict.deletion_review.as_ref()));
    if let Some(review) = review {
        wrap(&mut details, if review.local_deleted { "Direction: LOCAL deletion versus edited DRIVE file." }
            else if review.remote.trashed { "Direction: DRIVE deletion (trashed) versus edited LOCAL file." }
            else { "Direction: DRIVE move outside exposed storage versus edited LOCAL file." }, width);
        wrap(&mut details, &format!("LOCAL | name: {} | ID: {} | parents: {} | generation: {} | bytes: {} | state: {}",
            review.local.name, review.local.id, review.local.parents.join(", "), review.local_generation, review.local.size.as_deref().unwrap_or("unknown"),
            if review.local_deleted { "deleted" } else { "surviving edited file" }), width);
        if let Some(digest) = &review.local_digest { wrap(&mut details, &format!("LOCAL surviving SHA-256: {digest}"), width); }
        let remote = &review.remote.file;
        wrap(&mut details, &format!("DRIVE | name: {} | ID: {} | current parents: {} | version: {} | bytes: {} | modified: {} | validator: {} | trashed: {}",
            remote.entry.name, remote.entry.id, remote.entry.parents.join(", "), remote.entry.version.as_deref().unwrap_or("unknown"),
            remote.entry.size.as_deref().unwrap_or("unknown"), remote.entry.modified_time.as_deref().unwrap_or("unknown"), remote.revision, review.remote.trashed), width);
        if remote.entry.is_shortcut() {
            let local_target = review.local.shortcut.as_ref().map(|shortcut| shortcut.target_id.as_str()).unwrap_or("unavailable");
            let drive_target = remote.entry.shortcut.as_ref().map(|shortcut| shortcut.target_id.as_str()).unwrap_or("unavailable");
            wrap(&mut details, &format!("SHORTCUT TARGETS | local intent: {local_target} | reviewed Drive target: {drive_target} | account: {}", account.identity.email), width);
            wrap(&mut details, "Both choices affect only the shortcut identity. Target files and folders are never deleted or rewritten.", width);
        }
        if let Some(restored) = &review.restored {
            wrap(&mut details, &format!("INTERRUPTED RESTORATION | name: {} | ID: {} | parents: {} | version: {} | validator: {}", restored.entry.name, restored.entry.id, restored.entry.parents.join(", "), restored.entry.version.as_deref().unwrap_or("unknown"), restored.revision), width);
            wrap(&mut details, "Keep edited reapplies the reviewed LOCAL survivor to this restored identity conditionally, replacing its reviewed contents; newer restored edits reject this confirmation.", width);
        }
        wrap(&mut details, &format!("Keep edited destination on BOTH sides (original synchronized placement): name: {} | parents: {} | local mount: {}",
            review.local.name, review.local.parents.join(", "), account.mount_path.display()), width);
        if review.remote.trashed && review.restored.is_none() {
            wrap(&mut details, "Keep edited creates a fresh Drive identity at that destination; the local mounted identity is preserved.", width);
        }
        wrap(&mut details, &format!("Delete both targets: local item {} and reviewed Drive item {}; PERMANENT deletion, no Trash or recovery copy.", review.local.id, remote.entry.id), width);
        if let Some(confirmation) = confirming {
            wrap(&mut details, match confirmation.choice {
                DeletionChoice::DeleteBoth => "DELETE BOTH: permanently remove the surviving edited file on both sides; no recovery copy.",
                DeletionChoice::KeepEdited => "KEEP EDITED FILE ON BOTH: cancel the deletion and restore the surviving edited file to the destination above.",
            }, width);
            wrap(&mut details, if confirmation.submitting { "Applying confirmed choice; conflict stays pending until all work is durable." }
                else { "y explicitly confirms THESE states | Esc cancels without applying. Newer edits reject this choice." }, width);
        } else {
            wrap(&mut details, "x Delete both | k Keep edited file on both | choice opens a separate confirmation; l/d/b are not deletion choices", width);
        }
    } else {
        wrap(&mut details, "Current deletion review unavailable. f retries review of BOTH sides, including local deletions; no choice can be applied.", width);
    }
    if confirming.is_some() {
        lines.extend(details);
        view.conflict_visible = width > 0 && lines.len() <= height && lines.iter().all(|line| UnicodeWidthStr::width(line.as_str()) <= width);
        if !view.conflict_visible {
            lines.truncate(height.saturating_sub(1));
            lines.push("Enlarge terminal; approval disabled.".into());
        }
    } else {
        let available = height.saturating_sub(lines.len() + 1);
        let offset = view.conflict_scroll.min(details.len().saturating_sub(available));
        lines.extend(details.into_iter().skip(offset).take(available));
        lines.push("PgUp/PgDn details; choices require full confirmation".into());
    }
    lines
}

fn conflict_lines(view: &mut View, width: usize, height: usize) -> Vec<String> {
    view.conflict_visible = false;
    if view.deletion_confirmation.is_some() || view.account().is_some_and(|account| account.conflicts.get(view.conflict_selected).is_some_and(|conflict| is_deletion_conflict(account, conflict))) {
        return deletion_conflict_lines(view, width, height);
    }
    let mut lines = Vec::new();
    wrap(&mut lines, "CONFLICT RESOLUTION | C/Esc close | Up/Down conflicts | f refresh | PgUp/PgDn details | q close TUI", width);
    let Some(account) = view.account() else { return lines; };
    let confirming = view.conflict_confirmation.as_ref();
    wrap(&mut lines, &format!("Account: {} | stable ID: {}", account.identity.email, account.identity.id), width);
    account_control_lines(&mut lines, account, width);
    if let Some(message) = view.error.as_ref().or(view.snapshot.notice.as_ref()) { wrap(&mut lines, message, width); }
    let index = view.conflict_selected.min(account.conflicts.len().saturating_sub(1));
    let Some(conflict) = account.conflicts.get(index) else {
        wrap(&mut lines, "No pending conflicts. Unrelated synchronization continues.", width);
        return lines;
    };
    if let Some(change) = account.namespace_changes.iter().find(|change| change.entry_id == conflict.entry_id) {
        wrap(&mut lines, &format!("Namespace conflict | ID: {} | {}", change.entry_id, conflict.reason), width);
        wrap(&mut lines, &change.desired.as_ref().map(|entry| format!("LOCAL: rename/move to {} | parents: {}", entry.name, entry.parents.join(", "))).unwrap_or_else(|| "LOCAL: PERMANENT deletion; no Trash or recovery copy".into()), width);
        if let Some(remote) = view.namespace_confirmation.as_ref().map(|(_, _, _, remote, _)| remote).or(change.observed.as_ref()) {
            wrap(&mut lines, &format!("DRIVE: {} | parents: {} | validator: {}", remote.entry.name, remote.entry.parents.join(", "), remote.revision), width);
        }
        if let Some(error) = &change.error { wrap(&mut lines, error, width); }
        if let Some((_, _, _, _, keep_local)) = &view.namespace_confirmation {
            wrap(&mut lines, if *keep_local { "CONFIRM keep local: apply the rename/move or PERMANENT deletion against these exact Drive states." } else { "CONFIRM keep Drive: discard the local namespace intent and restore the current Drive entry." }, width);
            wrap(&mut lines, "y explicitly confirms | Esc cancels; newer Drive changes reject the choice", width);
            view.conflict_visible = width > 0 && lines.len() <= height;
            if !view.conflict_visible { lines.truncate(height.saturating_sub(1)); lines.push("Enlarge terminal; approval disabled.".into()); }
        } else {
            wrap(&mut lines, "l keep local | d keep Drive | choice requires confirmation; no keep-both for namespace changes", width);
        }
        return lines;
    }
    wrap(&mut lines, &format!("Conflict {}/{} | local entry ID: {}", index + 1, account.conflicts.len(), conflict.entry_id), width);
    let mut details = Vec::new();
    wrap(&mut details, &format!("Pending: {}", conflict.reason), width);
    let review = confirming.map(|confirmation| &confirmation.review).or(conflict.review.as_ref());
    if let Some(review) = review {
        wrap(&mut details, &format!("LOCAL | name: {} | ID: {} | parents: {} | generation: {} | bytes: {} | SHA-256: {}",
            review.local.name, review.local.id, review.local.parents.join(", "), review.local_generation, review.local.size.as_deref().unwrap_or("unknown"), review.local_digest), width);
        wrap(&mut details, &format!("DRIVE | name: {} | ID: {} | parents: {} | version: {} | bytes: {} | modified: {} | validator: {}",
            review.remote.entry.name, review.remote.entry.id, review.remote.entry.parents.join(", "), review.remote.entry.version.as_deref().unwrap_or("unknown"),
            review.remote.entry.size.as_deref().unwrap_or("unknown"), review.remote.entry.modified_time.as_deref().unwrap_or("unknown"), review.remote.revision), width);
        if let Some(confirmation) = confirming {
            wrap(&mut details, conflict_choice(confirmation.choice), width);
            wrap(&mut details, if confirmation.submitting { "Applying confirmed choice; conflict stays pending until all work is durable." }
                else { "y explicitly confirms THESE states | Esc cancels without applying. Newer edits reject this choice." }, width);
        } else {
            wrap(&mut details, "l keep local | d keep Drive | b keep both | choice opens a separate confirmation", width);
        }
    } else {
        wrap(&mut details, "Current review unavailable. f retries review; no choice can be applied. Deletion/access conflicts are held, not treated as two surviving versions.", width);
    }
    if confirming.is_some() {
        lines.extend(details);
        view.conflict_visible = width > 0 && lines.len() <= height && lines.iter().all(|line| UnicodeWidthStr::width(line.as_str()) <= width);
        if !view.conflict_visible {
            lines.truncate(height.saturating_sub(1));
            lines.push("Enlarge terminal to read complete confirmation; approval disabled.".into());
        }
    } else {
        lines = vec!["CONFLICT RESOLUTION | Up/Down select | f review | C/Esc close".into(),
            format!("Account: {} | ID: {}", account.identity.email, account.identity.id),
            format!("Selected {}/{} | ID: {} | l local / d Drive / b both", index + 1, account.conflicts.len(), conflict.entry_id)];
        if let Some(message) = view.error.as_ref().or(view.snapshot.notice.as_ref()) {
            lines.push(format!("Status: {message}"));
        }
        let available = height.saturating_sub(lines.len() + 1);
        let offset = view.conflict_scroll.min(details.len().saturating_sub(available));
        lines.extend(details.into_iter().skip(offset).take(available));
        lines.push("PgUp/PgDn details; choices require full confirmation".into());
    }
    lines
}

fn search_lines(view: &mut View, width: usize, height: usize) -> Vec<String> {
    let search = &mut view.search;
    let mut lines = Vec::new();
    wrap(&mut lines, "FILENAME SEARCH | all connected accounts | discovered names only; no content search or network discovery", width);
    wrap(&mut lines, &format!("Query: {}{}", search.query, if search.editing { "_" } else { "" }), width);
    wrap(&mut lines, if search.editing { "Type query | Backspace delete | Ctrl-U clear | Enter results | Esc back" }
        else { "/ edit query | Up/Down select | Home/End first/last | PageUp/PageDown scroll | Enter open | v reveal | p pin | u unpin | Esc back | q close" }, width);
    if let Some(notice) = &view.snapshot.notice { wrap(&mut lines, &format!("Status: {notice}"), width); }
    if let Some(error) = &view.error { wrap(&mut lines, &format!("Error: {error}"), width); }
    // Keep unbounded query/diagnostic text scrollable rather than allowing it
    // to consume the entire result viewport on constrained terminals.
    let header_budget = (height / 3).max(1);
    let mut body = if lines.len() > header_budget { lines.split_off(header_budget) } else { Vec::new() };
    let header = lines.len();
    for account in &search.results.accounts {
        wrap(&mut body, &format!("Account: {} | ID: {} | {}", account.email, account.account_id, account.status), width);
    }
    wrap(&mut body, &format!("{} matching filenames", search.results.entries.len()), width);
    if search.query.trim().is_empty() { wrap(&mut body, "Enter a filename fragment to search retained metadata across accounts.", width); }
    let mut selected_range = None;
    for (index, entry) in search.results.entries.iter().enumerate() {
        let start = body.len();
        wrap(&mut body, &format!("{} {} | {} | {}", if index == search.selected { ">" } else { " " }, entry.name, entry.account_email, entry.kind), width);
        wrap(&mut body, &format!("Location: {} | Account ID: {} | Entry ID: {}", entry.location, entry.account_id, entry.entry_id), width);
        wrap(&mut body, &format!("Status: {}", entry.status), width);
        wrap(&mut body, &format!("Enter open: {} | v reveal: {} | p pin: {} | u unpin: {}",
            if entry.can_open { "enabled" } else { "disabled (see status)" },
            if entry.can_reveal { "enabled" } else { "disabled (see status)" },
            if entry.pinned { "disabled (already pinned; u unpins)" } else if entry.can_pin { "enabled" } else { "disabled (see status)" },
            if entry.pinned { "enabled" } else { "disabled (not pinned)" }), width);
        if index == search.selected { selected_range = Some((start, body.len())); }
    }
    let available = height.saturating_sub(header + 1);
    search.scroll = search.scroll.min(body.len().saturating_sub(available));
    if search.follow_selection {
        if let Some((start, end)) = selected_range {
            if start < search.scroll { search.scroll = start; }
            if end > search.scroll + available { search.scroll = end.saturating_sub(available).min(start); }
        }
        search.follow_selection = false;
    }
    lines.extend(body.iter().skip(search.scroll).take(available).cloned());
    if body.len() > available {
        wrap(&mut lines, &format!("Lines {}-{}/{} | PageUp/PageDown scroll", search.scroll + 1, (search.scroll + available).min(body.len()), body.len()), width);
    }
    lines
}

fn draw(view: &mut View) -> Result<()> {
    let (width, height) = terminal::size()?;
    let width = usize::from(width.saturating_sub(1));
    let height = usize::from(height);
    let mut lines = Vec::new();
    for heading in ["Syncjetty | My Drive, Shared with you and Shared Drives | durable local saves and background uploads",
        "c connect | Esc cancel | b Pause/Resume | o Work offline/online | r reconnect | Tab account | A accounts overview | h My Drive/Shared with you | q close interface | Q Quit app",
        "/ search filenames | g Shared Drives | Up/Down select | Enter open/folder | p pin/unpin/retry offline | u unpin | Backspace parent | n next | f refresh | s Sync now | P pending work | C conflicts | M mount/retry | U safe unmount | m reapprove location | B cache budget | E clean cache | X disconnect review"] {
        // Keep each key and its action together across terminal widths.
        // Character wrapping can otherwise split labels such as C conflicts.
        let mut row = String::new();
        for action in heading.split(" | ") {
            let separator = if row.is_empty() { 0 } else { 3 };
            if !row.is_empty() && UnicodeWidthStr::width(row.as_str()) + separator + UnicodeWidthStr::width(action) > width {
                wrap(&mut lines, &row, width);
                row.clear();
            }
            if !row.is_empty() { row.push_str(" | "); }
            row.push_str(action);
        }
        wrap(&mut lines, &row, width);
    }
    view.review_visible = false;
    if view.snapshot.authorizing { wrap(&mut lines, "Authorizing: finish sign-in in your browser. Esc cancels.", width); }
    if let Some(notice) = &view.snapshot.notice { wrap(&mut lines, &format!("Status: {notice}"), width); }
    if let Some(error) = &view.error { wrap(&mut lines, &format!("Error: {error}"), width); }
    if let Some((_, id, _, inspect, text)) = &view.resolution {
        wrap(&mut lines, &format!("Name resolution | ID: {id} | {}: {text} | Enter confirms, Esc cancels", if *inspect { "Inspection destination (new file only)" } else { "Rename on Google Drive" }), width);
    }
    if let Some(account) = view.account() {
        wrap(&mut lines, &format!("Account {}/{}: {} ({})", view.account + 1, view.snapshot.accounts.len(), account.identity.email, account.identity.name), width);
        wrap(&mut lines, &format!("Stable account ID: {}", account.identity.id), width);
        for (identity, reason) in &account.discovery_holds {
            wrap(&mut lines, &format!("Discovery paused | ID: {identity} | {reason}"), width);
        }
        if let Some(error) = &account.shared_drive_error { wrap(&mut lines, &format!("Membership error: {error}"), width); }
        account_control_lines(&mut lines, account, width);
        wrap(&mut lines, &account_progress(account), width);
        wrap(&mut lines, &pin_summary(account), width);
        if let Some(review) = &view.review {
            wrap(&mut lines, "PENDING ACTIVATION - explicit approval required", width);
            wrap(&mut lines, "Exposed storage: My Drive plus Shared with you folders and Workspace Shared Drives streamed filesystem. My Drive paths are preserved. Reads download on demand; ordinary-file saves require actual capabilities, are retained locally and uploaded in the background. Pending upload is not cloud completion; conflicts hold uploads for explicit review. Permissions use inspected capabilities, not guessed membership roles.", width);
            wrap(&mut lines, DELETION_WARNING, width);
            wrap(&mut lines, &format!("Mount location (dedicated empty directory): {}", review.mount), width);
            wrap(&mut lines, &format!("Evictable cache budget: {} GiB (default 10 GiB); clean unpinned contents are reclaimed least-recently-used first. Pinned contents and pending work are protected separately.", review.cache_gib), width);
            wrap(&mut lines, "m edit mount path | b edit cache GiB | y explicitly approve warning and activate streamed drive", width);
            if review.submitting { wrap(&mut lines, "Submitting approval; activation is not accepted until the daemon succeeds.", width); }
            if let Some(field) = review.editing {
                wrap(&mut lines, match field { Field::Mount => "Editing mount path: Ctrl-U clears; Backspace deletes; type path; Enter/Esc finishes.", Field::Cache => "Editing cache GiB: Ctrl-U clears; Backspace deletes; type digits; Enter/Esc finishes." }, width);
            }
            view.review_visible = width > 0 && lines.len() <= height && lines.iter().all(|line|
                UnicodeWidthStr::width(line.as_str()) <= width && clipped_end(line, width) == line.len());
            if !view.review_visible && height > 0 {
                lines.truncate(height.saturating_sub(1));
                lines.push("Enlarge terminal to read complete review; approval is disabled.".into());
            }
        } else if let Some((folder, name)) = view.folder() {
            let mount = mount_status(account);
            wrap(&mut lines, &format!("Mount: {mount} | {}", account.mount_path.display()), width);
            wrap(&mut lines, &format!("Cache budget: {} bytes | evictable: {} bytes | protected: {} bytes | B settings | E clean cache", account.cache_bytes, account.cache_usage.evictable_bytes, account.cache_usage.protected_bytes), width);
            let sync = sync_status(account);
            if let Some(status) = &sync { wrap(&mut lines, status, width); }
            let hierarchy = view.folders.get(&account.identity.id)
                .map(|stack| stack.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(" / "))
                .unwrap_or_else(|| name.to_owned());
            wrap(&mut lines, &format!("Folder: {hierarchy} | stable ID: {folder}"), width);
            if view.folders.get(&account.identity.id).and_then(|stack| stack.first()).is_some_and(|(id, _)| id == SHARED_FOLDER_ID) {
                wrap(&mut lines, &format!("Shared mount location: {} / Shared with you", account.mount_path.display()), width);
            }
            let listing = account.listings.iter().find(|listing| listing.folder_id == folder);
            let selected_entry = listing.and_then(|listing| listing.entries.get(view.selected.min(listing.entries.len().saturating_sub(1))));
            let shared = shared_status(view, account, folder, selected_entry);
            for status in &shared { wrap(&mut lines, status, width); }
            match listing {
                None => {
                    wrap(&mut lines, "Not discovered yet; f starts discovery.", width);
                    if !shared.is_empty() && lines.len() > height {
                        lines = vec!["g Shared Drives | Backspace parent | f refresh".into()];
                        account_control_lines(&mut lines, account, width);
                        lines.extend(shared);
                        lines.push("Not discovered yet; f starts discovery.".into());
                    }
                }
                Some(listing) => {
                    let status = match &listing.state {
                        Discovery::NotStarted => "Not discovered; f starts discovery".to_owned(),
                        Discovery::Loading => "Loading metadata (previous entries may remain visible)".to_owned(),
                        Discovery::Partial if listing.next_page.is_none() => "Incomplete discovery - more entries may exist; f retries discovery".to_owned(),
                        Discovery::Partial => "Partial discovery - more entries may exist; n next page, f retry".to_owned(),
                        Discovery::Complete if listing.entries.is_empty() => "Complete - this folder is empty".to_owned(),
                        Discovery::Complete => "Complete discovery".to_owned(),
                        Discovery::Failed(error) => format!("Discovery failed: {error}. Previous entries are retained; f retries"),
                    };
                    wrap(&mut lines, &status, width);
                    lines.push(format!("{} entries | next page: {}", listing.entries.len(), if listing.replay_pending { "changes replay pending (n resumes)" } else if listing.next_page.is_some() { "available (n)" } else { "none" }));
                    let listing_check = format!("Listing last successful check (Unix seconds): {}", checked(listing.last_success));
                    wrap(&mut lines, &listing_check, width);
                    let selected_capabilities = selected_entry.map(|entry| capabilities(account, entry));
                    let selected_status = selected_entry.map(|entry| {
                        let hold = entry_hold(account, folder, listing, entry).map(|reason| format!(" | Held from mount: {reason}")).unwrap_or_default();
                        format!("Selected: {}{hold}", content_status(account, entry))
                    });
                    if let Some(entry) = selected_entry {
                        if view.resolution_panel {
                            wrap(&mut lines, "NAME RESOLUTION PANEL | N close | R rename remotely | D inspection copy", width);
                            wrap(&mut lines, &format!("Original remote name: {} | stable ID: {}", entry.name, entry.id), width);
                            wrap(&mut lines, &entry_hold(account, folder, listing, entry).unwrap_or_else(|| "Representable; no name hold".into()), width);
                            wrap(&mut lines, view.snapshot.notice.as_deref().unwrap_or("Checking remote permissions"), width);
                        }
                        wrap(&mut lines, &format!("Selected ID: {} | type: {} | size: {} | modified: {}", entry.id, entry.mime_type, entry.size.as_deref().unwrap_or("n/a"), entry.modified_time.as_deref().unwrap_or("unknown")), width);
                        if let Some(capabilities) = &selected_capabilities { wrap(&mut lines, capabilities, width); }
                        wrap(&mut lines, "Permissions are capability-based, not guessed membership roles; actions revalidate access.", width);
                        wrap(&mut lines, &entry_owners(entry), width);
                        wrap(&mut lines, entry_permissions(entry), width);
                        wrap(&mut lines, "Name resolution: R explicit remote rename | D inspection download to new local path. Permission is revalidated before action; owner restrictions never bypassed.", width);
                    }
                    if let Some(status) = &selected_status { wrap(&mut lines, status, width); }
                    // Browsing must keep the selected entry on screen even when
                    // paths or metadata wrap. Activation reviews deliberately do
                    // not use this compact layout: approval requires every line.
                    let reserved = listing.entries.len().clamp(1, 3).min(height.saturating_sub(4).max(1));
                    let header_budget = height.saturating_sub(reserved);
                    if lines.len() > header_budget {
                        lines = vec![format!("Account {}/{}: {} ({})", view.account + 1, view.snapshot.accounts.len(), account.identity.email, account.identity.name)];
                        // Selected-item permissions and actionable failures take
                        // precedence over optional account context on small screens.
                        if let Some(entry) = selected_entry.filter(|entry| entry.access.is_some()) {
                            lines.push(entry_permissions(entry).into());
                            lines.push(entry_owners(entry));
                        }
                        let notice = view.error.as_ref().or(view.snapshot.notice.as_ref()).map(|message| format!("Status: {message}"));
                        let discovery = account.discovery_holds.iter().next().map(|(identity, reason)| format!("Discovery paused | ID: {identity} | {reason}"));
                        if let Some(hold) = &discovery { lines.push(hold.clone()); }
                        if let Some(error) = &account.shared_drive_error { lines.push(format!("Membership error: {error}")); }
                        for context in &shared { lines.push(context.clone()); }
                        if let Some(error) = &view.error { lines.push(format!("Error: {error}")); }
                        lines.push("p pin/unpin/retry | u unpin | b Pause/Resume | o offline | s Sync now".into());
                        lines.push(connection_status(account).into());
                        lines.push(format!("{} | {}", if account.paused { "Paused - b Resume" } else { "Background active - b Pause" },
                            if account.checking { "Checking metadata" } else { "Not checking" }));
                        lines.push(format!("Last successful check (Unix seconds): {}", checked(account.last_successful_check)));
                        if let Some(error) = &account.check_error { lines.push(format!("Check failed: {error} | s retry; o online; r reconnect")); }
                        let listing_check = (!shared.is_empty()).then_some(listing_check);
                        for context in selected_capabilities.into_iter().chain(listing_check)
                            .chain(sync).chain(selected_status).chain(notice)
                            .chain([format!("Folder: {hierarchy} | stable ID: {folder}"), status,
                                "Permissions: inspected capabilities, not guessed roles".into(),
                                format!("{} entries | next page: {}", listing.entries.len(), if listing.replay_pending { "changes replay pending (n resumes)" } else if listing.next_page.is_some() { "available (n)" } else { "none" })]) {
                            if lines.len() >= header_budget { break; }
                            lines.push(context);
                        }
                        lines.truncate(header_budget);
                        if view.resolution_panel || view.resolution.is_some() {
                            lines = vec!["NAME RESOLUTION PANEL | N close | R rename | D inspection".into()];
                            // The mutation editor and its value must remain visible
                            // before optional account state and wrapped diagnostics.
                            if let Some((_, _, _, inspect, text)) = &view.resolution {
                                wrap(&mut lines, if *inspect { "Inspection destination:" } else { "Rename on Google Drive:" }, width);
                                wrap(&mut lines, text, width);
                                wrap(&mut lines, "Enter confirms | Esc cancels", width);
                            }
                            if let Some(entry) = selected_entry {
                                lines.push(format!("ID: {} | name: {}", entry.id, entry.name));
                                lines.push(entry_hold(account, folder, listing, entry).unwrap_or_else(|| "No name hold".into()));
                            }
                            if let Some(notice) = view.error.as_ref().or(view.snapshot.notice.as_ref()) { lines.push(notice.clone()); }
                            account_control_lines(&mut lines, account, width);
                            lines.truncate(header_budget);
                        }
                    }
                    let visible = height.saturating_sub(lines.len()).max(1);
                    let selected = view.selected.min(listing.entries.len().saturating_sub(1));
                    let start = selected.saturating_sub(visible.saturating_sub(1));
                    for (index, entry) in listing.entries.iter().enumerate().skip(start).take(visible) {
                        let hold = entry_hold(account, folder, listing, entry).map(|reason| format!(" | Held from mount: {reason}")).unwrap_or_default();
                        lines.push(format!("{} {} {} | {}{hold}", if index == selected { ">" } else { " " }, if entry.is_shortcut() { "[shortcut]" } else if entry.is_folder() { "[folder]" } else { "[file]" }, entry.name, content_status(account, entry)));
                    }
                    if listing.entries.len() > visible { lines.push(format!("Scroll with Up/Down ({}/{})", selected + 1, listing.entries.len())); }
                }
            }
        }
    } else {
        wrap(&mut lines, "No connected accounts. Press c to connect Google Drive (requires a provisioned Google OAuth client and desktop Secret Service).", width);
    }
    if view.accounts_panel {
        lines = accounts_lines(view, width, height);
        view.review_visible = false;
    }
    if view.pending_panel {
        lines = pending_lines(view, width, height);
    }
    if view.conflicts_panel {
        lines = conflict_lines(view, width, height);
    }
    if let Some((account_id, editing)) = &view.cache_settings {
        lines.clear();
        wrap(&mut lines, "CACHE SETTINGS | b edit GiB | E clean | Esc back", width);
        if let Some(account) = view.snapshot.accounts.iter().find(|account| &account.identity.id == account_id) {
            wrap(&mut lines, &format!("Budget: {} bytes", account.cache_bytes), width);
            wrap(&mut lines, &format!("Evictable: {} bytes", account.cache_usage.evictable_bytes), width);
            wrap(&mut lines, &format!("Protected: {} bytes", account.cache_usage.protected_bytes), width);
            wrap(&mut lines, &format!("Reclaimable now: {} bytes", account.cache_usage.reclaimable_bytes), width);
            wrap(&mut lines, &format!("Retained in use: {} bytes", account.cache_usage.evictable_bytes.saturating_sub(account.cache_usage.reclaimable_bytes)), width);
            if let Some(text) = editing {
                wrap(&mut lines, &format!("Cache GiB: {text}"), width);
                wrap(&mut lines, "Ctrl-U clear | Enter save | Esc cancel", width);
            }
            if let Some(error) = &view.error { wrap(&mut lines, &format!("Error: {error}"), width); }
            account_control_lines(&mut lines, account, width);
            wrap(&mut lines, &format!("Account: {} | ID: {}", account.identity.email, account.identity.id), width);
            wrap(&mut lines, "Clean removes only eligible clean, unpinned local copies; protected work and Drive contents stay intact. Open files may delay reclamation.", width);
        }
    }
    if view.search_panel { lines = search_lines(view, width, height); }
    view.disconnect_visible = false;
    if view.disconnect_panel {
        lines.clear();
        wrap(&mut lines, "DISCONNECT REVIEW | f refresh | e export to a NEW absolute directory | d review confirmation | Esc cancel", width);
        if let Some(error) = &view.error { wrap(&mut lines, &format!("Error: {error}"), width); }
        if let Some(notice) = &view.snapshot.notice { wrap(&mut lines, notice, width); }
        if let Some(account) = view.account() {
            if let Some(review) = view.snapshot.disconnect_reviews.iter().find(|review| review.identity.id == account.identity.id) {
                wrap(&mut lines, &format!("Selected identity: {} ({}) | Stable account ID: {}", review.identity.email, review.identity.name, review.identity.id), width);
                wrap(&mut lines, &format!("Mount: {} | {:?}", review.mount_path.display(), review.mount), width);
                wrap(&mut lines, &format!("Pending uploads: {} | Conflicts: {} | Namespace work: {}", review.pending_uploads, review.conflicts, review.namespace_changes), width);
                wrap(&mut lines, if review.removing { "Interrupted staged removal: account fenced. Confirm again to finish; other accounts remain usable." } else { "Resolve all pending work or explicitly export before disconnect. Export is a recovery copy, NOT successful upload. No remote contents will be deleted." }, width);
                if let Some(export) = &review.export { wrap(&mut lines, &format!("Durable recovery export: {}", export.destination.display()), width); }
                else { wrap(&mut lines, "No export of this reviewed work. Dirty disconnect will be refused.", width); }
                if let Some(path) = &view.disconnect_path { wrap(&mut lines, &format!("Export destination: {path} | Enter explicitly exports; Esc cancels"), width); }
                if view.disconnect_confirming.is_some() { wrap(&mut lines, "CONFIRM: y safely unmounts and removes ONLY this account's credentials/cache. Busy files or new work refuse removal. Esc cancels.", width); }
                view.disconnect_visible = width >= 60 && lines.len() <= height;
                if !view.disconnect_visible { wrap(&mut lines, "Enlarge terminal to review all identity and preservation details before confirming.", width); }
            } else { wrap(&mut lines, "Waiting for account review, or account disconnected. Esc returns to connected accounts.", width); }
        } else { wrap(&mut lines, "Account disconnected. Esc returns to accounts.", width); }
    }
    let mut stdout = io::stdout().lock();
    queue!(stdout, MoveTo(0, 0), Clear(ClearType::All))?;
    for (row, line) in lines.iter().take(height).enumerate() {
        queue!(stdout, MoveTo(0, row as u16))?;
        let line = safe(line);
        let end = clipped_end(&line, width);
        stdout.write_all(line[..end].as_bytes())?;
    }
    stdout.flush()?;
    Ok(())
}

/// Runs the actual keyboard terminal; dropping it leaves the daemon alive.
pub async fn run(client: Client) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() { bail!("The TUI requires a terminal; use `syncjetty status` for JSON output"); }
    let snapshot = client.ensure_running().await?;
    let _terminal = Terminal::enter().context("Enter terminal raw mode")?;
    let (commands, mut requests) = mpsc::channel::<Command>(16);
    let (replies, mut responses) = mpsc::channel::<Reply>(16);
    let worker = tokio::spawn(async move {
        let mut poll = tokio::time::interval(Duration::from_millis(250));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let command = tokio::select! {
                biased;
                command = requests.recv() => match command { Some(command) => command, None => break },
                _ = poll.tick() => Command::Snapshot,
            };
            let activation = match &command { Command::Activate { account_id, .. } => Some(account_id.clone()), _ => None };
            let conflict = matches!(command, Command::ResolveConflict { .. } | Command::ResolveDeletionConflict { .. });
            let shortcut = match &command { Command::ResolveShortcut { account_id, entry_id } => Some((account_id.clone(), entry_id.clone())), _ => None };
            let quitting = matches!(command, Command::Quit);
            let result = client.request(command).await;
            let stopped = quitting && result.is_ok();
            if replies.send(Reply { activation, conflict, shortcut, quitting, result }).await.is_err() { break; }
            if stopped { break; }
        }
    });
    let search = SearchView { query: String::new(), editing: false, results: snapshot.search_filenames(""), selected: 0, scroll: 0, follow_selection: false };
    let mut view = View { snapshot, account: 0, accounts_panel: false, accounts_scroll: 0, selected: 0, folders: HashMap::new(), requested: HashSet::new(), review: None, cache_settings: None, error: None, review_visible: false, resolution: None, resolution_panel: false, pending_panel: false, pending_selected: 0, pending_scroll: 0, conflicts_panel: false, conflict_selected: 0, conflict_scroll: 0, conflict_confirmation: None, deletion_confirmation: None, namespace_confirmation: None, conflict_visible: false, search, search_panel: false, disconnect_panel: false, disconnect_path: None, disconnect_confirming: None, disconnect_visible: false };
    let result = async {
        let mut last_draw = Instant::now() - Duration::from_secs(1);
        loop {
            while let Ok(reply) = responses.try_recv() {
                if reply.conflict { view.conflict_confirmation = None; view.deletion_confirmation = None; }
                if let Some(account_id) = &reply.activation {
                    if let Some(review) = view.review.as_mut().filter(|review| &review.account_id == account_id) { review.submitting = false; }
                }
                match reply.result {
                    Ok(snapshot) => {
                        if reply.quitting { return Ok(()); }
                        let selected_id = view.account().map(|account| account.identity.id.clone());
                        let selected_account = selected_id.as_ref().and_then(|id| snapshot.accounts.iter().position(|account| &account.identity.id == id));
                        view.snapshot = snapshot;
                        if view.disconnect_confirming.as_ref().is_some_and(|(id, revision)| {
                            !view.snapshot.accounts.iter().any(|account| &account.identity.id == id)
                                || !view.snapshot.disconnect_reviews.iter().any(|review| &review.identity.id == id && &review.revision == revision)
                        }) {
                            view.disconnect_confirming = None;
                            view.error = Some("Disconnect confirmation cancelled: reviewed identity or pending work changed. Review again before confirming.".into());
                        }
                        view.search.refresh(&view.snapshot);
                        if let Some((account_id, source)) = &reply.shortcut {
                            if let Some(account) = view.snapshot.accounts.iter().find(|account| &account.identity.id == account_id) {
                                let mut id = source.as_str();
                                let mut visited = HashSet::new();
                                while visited.insert(id) {
                                    let entry = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == id);
                                    let Some(entry) = entry else { break; };
                                    if let Some(details) = &entry.shortcut { id = &details.target_id; continue; }
                                    if entry.is_folder() {
                                        view.folders.entry(account_id.clone()).or_insert_with(|| vec![(account.identity.root_id.clone(), "My Drive".into())]).push((entry.id.clone(), entry.name.clone()));
                                        view.selected = 0;
                                    } else { view.send(&commands, Command::Open { account_id: account_id.clone(), entry_id: source.clone() }); }
                                    break;
                                }
                            }
                        }
                        let index = selected_account.unwrap_or(0);
                        view.select_account(index);
                        view.conflict_selected = view.conflict_selected.min(view.account().map_or(0, |account| account.conflicts.len().saturating_sub(1)));
                        view.pending_selected = view.pending_selected.min(view.account().map_or(0, |account| pending_detail_count(account).saturating_sub(1)));
                    }
                    Err(error) => view.error = Some(format!("{error:#}")),
                }
            }
            view.review();
            if let Some(account) = view.account().filter(|account| !view.search_panel && account.activated && !account.paused && !account.work_offline && !account.needs_reconnect) {
                let folder = view.folder().unwrap().0.to_owned();
                if !view.requested.contains(&(account.identity.id.clone(), folder.clone()))
                    && !account.listings.iter().any(|listing| listing.folder_id == folder && !matches!(listing.state, Discovery::NotStarted)) {
                    view.browse(&commands, false);
                }
            }
            if last_draw.elapsed() >= Duration::from_millis(75) { draw(&mut view)?; last_draw = Instant::now(); }
            // The level-triggered Unix backend needs a positive timeout; it
            // retains keyboard readiness when a resize is delivered first.
            while event::poll(Duration::from_millis(1))? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if !view.key(key, &commands) { return Ok(()); }
                        draw(&mut view)?; last_draw = Instant::now();
                    }
                    Event::Resize(_, _) => { draw(&mut view)?; last_draw = Instant::now(); }
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }.await;
    worker.abort();
    result
}
