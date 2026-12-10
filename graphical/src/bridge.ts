export type MountState = 'Unmounted' | 'Mounting' | 'Mounted' | { Failed: string };
export type WorkspaceDestination = 'authentication' | 'pending' | 'account-settings';

export interface Identity {
  id: string;
  email: string;
  name: string;
  root_id: string;
}

export interface HealthAccount {
  identity: Identity;
  activated: boolean;
  mount: MountState;
  mount_path: string;
  needs_reconnect: boolean;
  paused: boolean;
  work_offline: boolean;
  checking: boolean;
  last_successful_check: number | null;
  check_error: string | null;
  pending_uploads: number;
  pending_conflicts: number;
  held_operations: number;
  errors: string[];
  cache_storage: {
    budget_bytes: string;
    evictable_bytes: string;
    protected_bytes: string;
    reclaimable_bytes: string;
    retained_in_use_bytes: string;
  };
  cache_usage?: {
    evictable_bytes: number;
    protected_bytes: number;
    reclaimable_bytes: number;
  } | null;
}

export interface AuthorizationOperation {
  id: string;
  reconnect: string | null;
}

export interface AuthorizationOutcome {
  operation_id: string;
  account_id: string | null;
  notice: string | null;
}

export interface Health {
  accounts: HealthAccount[];
  authorizing: boolean;
  authorization_operation: AuthorizationOperation | null;
  authorization_outcomes: AuthorizationOutcome[];
  notice: string | null;
  notification_status: string;
}

export interface DisconnectReview {
  identity: Identity;
  mount_path: string;
  mount: MountState;
  pending_uploads: number;
  conflicts: number;
  namespace_changes: number;
  revision: string;
  export: { destination: string; manifest_digest: string } | null;
  removing: boolean;
}

export interface ConflictEntry {
  id: string; name: string; mime_type: string; parents: string[];
  size: string | null; modified_time: string | null; version: string | null; content_revision: string | null;
  access: { shared_with_me: boolean; owners: string[]; can_edit: boolean; can_add_children: boolean } | null;
  shortcut: null;
}
export type ConflictChoice = 'KeepLocal' | 'KeepDrive' | 'KeepBoth';
export interface ConflictReview {
  local: ConflictEntry; local_generation: number; local_digest: string;
  remote: { entry: ConflictEntry; revision: string; can_edit: boolean; can_add_children: boolean };
}

export interface PendingTarget { kind: string; id: string }
export interface PendingItem {
  target: PendingTarget; title: string; path: string; requested: string;
  state: string; retained: string; explanation: string; actions: string[];
  entry: Record<string, unknown> | null;
  conflict_review: ConflictReview | null; conflict_choices: ConflictChoice[];
  exceptions: { entry_id: string; reason: string }[]; exception_count: number;
  typed_review: TypedConflictReview | null;
}
export interface PendingPage {
  identity: Identity; offline: boolean; paused: boolean; needs_reconnect: boolean;
  total: number; offset: number; rows: PendingItem[]; selected: PendingItem | null; notice: string | null;
}
export type Recovery = 'retry' | 'permissions' | 'refresh_folder' | 'rename' | 'inspect' | 'retry_pin' | 'unpin';
export interface ReviewedEntry { id: string; name: string; parents: string[]; version: string | null; content_revision: string | null; size: string | null; modified_time: string | null; mime_type: string; shortcut?: unknown }
export interface ReviewedRemote { entry: ReviewedEntry; revision: string }
export type TypedConflictReview = { kind: 'namespace'; local: ReviewedEntry; remote: ReviewedRemote } | { kind: 'deletion'; review: { account_id: string; local: ReviewedEntry; local_generation: number; local_digest: string | null; remote: { file: ReviewedRemote; trashed: boolean }; restored?: ReviewedRemote | null; local_deleted: boolean }; choice: 'KeepEdited' | 'DeleteBoth' | null };

export type FileOperation = 'open' | 'reveal' | 'resolve_shortcut' | 'pin' | 'unpin';
export interface OfflinePin {
  state: 'queued' | 'downloading' | 'available' | 'failed';
  reason: string | null;
  available_files: number;
  total_files: number;
  downloaded_bytes: number;
  discovery_complete: boolean;
  exception_count: number;
}
export interface FileItem {
  entry: { id: string; name: string; mime_type: string; parents: string[]; size: string | null;
    shortcut: { targetId: string; targetMimeType: string; targetResourceKey: string | null } | null };
  location: string;
  access: string;
  offline: string;
  pin: OfflinePin | null;
  hold: string | null;
  shortcut_error: string | null;
  membership_available: boolean | null;
}
export interface Files {
  identity: Identity;
  folder_id: string;
  location: string;
  state: 'NotStarted' | 'Loading' | 'Partial' | 'Complete' | { Failed: string };
  incomplete: boolean;
  has_provider_page: boolean;
  replay_pending: boolean;
  last_success: number | null;
  offset: number;
  total_discovered: number;
  entries: FileItem[];
  work_offline: boolean;
  needs_reconnect: boolean;
  mounted: boolean;
  hold: string | null;
  notice: string | null;
}

export interface SearchAccount {
  account_id: string; email: string; status: string;
  discovery_scopes: { location: string; state: Files['state']; incomplete: boolean; last_success: number | null }[];
  total_scopes: number;
}
export interface SearchItem {
  account_id: string; account_email: string; entry_id: string; name: string;
  location: string; kind: string; status: string;
  can_open: boolean; can_reveal: boolean; can_pin: boolean; pinned: boolean; shortcut: boolean;
}
export interface SearchPage { accounts: SearchAccount[]; entries: SearchItem[]; offset: number; total: number; notice: string | null }

export type Appearance = 'system' | 'light' | 'dark';
export type Accent = 'indigo' | 'blue' | 'teal' | 'green' | 'rose' | 'amber';
export interface PreferenceChoices {
  appearance: Appearance;
  accent: 'system' | 'manual';
  last_manual_accent: Accent;
}
export interface Preferences {
  choices: PreferenceChoices;
  dark: boolean;
  effective_accent: Accent;
  appearance_label: string;
  accent_label: string;
  load_error: string | null;
}

export interface Startup { enabled: boolean; unit_state: string; active_state: string }
export interface NavigationTarget { id: number; accountId: string | null; problem: string; entryId: string | null }

export interface WorkspaceBridge {
  status(): Promise<Health>;
  startup(): Promise<Startup>;
  setStartup(enabled: boolean): Promise<Startup>;
  onNavigation(callback: (target: NavigationTarget) => void): () => void;
  navigationDone(id: number, error: string | null): Promise<void>;
  setCacheBudget(accountId: string, cacheBytes: string): Promise<void>;
  cleanCache(accountId: string): Promise<string>;
  pending(accountId: string, offset: number, selected: PendingTarget | null, exceptionOffset: number): Promise<PendingPage>;
  recover(accountId: string, target: PendingTarget, operation: Recovery, reviewed: Record<string, unknown> | null, value: string | null): Promise<string | null>;
  reviewTypedConflict(accountId: string, entryId: string): Promise<TypedConflictReview>;
  resolveTypedConflict(accountId: string, entryId: string, review: TypedConflictReview, choice: string): Promise<string | null>;
  reviewConflict(accountId: string, entryId: string): Promise<ConflictReview>;
  resolveConflict(accountId: string, entryId: string, review: ConflictReview, choice: ConflictChoice): Promise<string | null>;
  files(accountId: string, folderId: string, offset: number, browse: boolean, more: boolean): Promise<Files>;
  search(accountId: string | null, query: string, offset: number): Promise<SearchPage>;
  fileAction(accountId: string, entryId: string, operation: FileOperation): Promise<string | null>;
  connect(): Promise<{ operation_id: string; health: Health }>;
  cancelSetup(operationId?: string): Promise<Health>;
  activate(accountId: string, mountPath: string, cacheValue: string, cacheUnit: string, acceptDeletion: boolean): Promise<Health>;
  preferences(): Promise<Preferences>;
  savePreferences(choices: PreferenceChoices): Promise<Preferences>;
  onPreferences(callback: (value: Preferences) => void): () => void;
  onPreferenceError(callback: (message: string) => void): () => void;
  setPaused(accountId: string, paused: boolean): Promise<Health>;
  setOffline(accountId: string, offline: boolean): Promise<Health>;
  syncNow(accountId: string): Promise<Health>;
  reconnect(accountId: string): Promise<Health>;
  cancelReconnect(accountId: string, operationId: string): Promise<Health>;
  mount(accountId: string): Promise<Health>;
  unmount(accountId: string): Promise<Health>;
  openStorage(accountId: string): Promise<Health>;
  closeWindow(): Promise<void>;
  quit(): Promise<void>;
  reviewDisconnect(accountId: string): Promise<DisconnectReview>;
  exportDisconnect(accountId: string, review: string, destination: string): Promise<DisconnectReview>;
  disconnect(accountId: string, review: string): Promise<void>;
}

declare global {
  interface Window {
    readonly syncjetty: WorkspaceBridge;
  }
}

export function mountLabel(mount: MountState): string {
  return typeof mount === 'string' ? mount : 'Mount failed';
}

export function mountFailure(mount: MountState): string | null {
  return typeof mount === 'string' ? null : mount.Failed;
}

export function needsAttention(account: HealthAccount): boolean {
  return account.needs_reconnect || mountFailure(account.mount) !== null ||
    account.check_error !== null || account.errors.length > 0 ||
    account.pending_uploads > 0 || account.pending_conflicts > 0 || account.held_operations > 0;
}

export function syncSummary(account: HealthAccount): string {
  if (account.needs_reconnect) return 'Reconnect required';
  if (account.pending_conflicts > 0 || account.held_operations > 0 || account.check_error ||
    account.errors.length > 0 || mountFailure(account.mount) !== null) return 'Sync needs attention';
  if (account.paused) return 'Sync paused';
  if (account.work_offline) return 'Sync waiting · Work offline';
  if (account.pending_uploads > 0) return 'Not fully synced';
  if (!account.activated) return 'Not activated';
  if (account.checking) return 'Checking metadata';
  return 'No pending work reported';
}
