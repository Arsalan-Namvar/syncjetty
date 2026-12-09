export type MountState = 'Unmounted' | 'Mounting' | 'Mounted' | { Failed: string };
export type LegacyProblem = 'account' | 'authentication' | 'conflict' | 'scope' | 'name';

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
  cache_usage?: {
    evictable_bytes: number;
    protected_bytes: number;
    reclaimable_bytes: number;
  } | null;
}

export interface Health {
  accounts: HealthAccount[];
  authorizing: boolean;
  notice: string | null;
}

export type FileOperation = 'open' | 'reveal' | 'resolve_shortcut' | 'pin' | 'unpin';
export interface FileItem {
  entry: { id: string; name: string; mime_type: string; parents: string[]; size: string | null;
    shortcut: { targetId: string; targetMimeType: string; targetResourceKey: string | null } | null };
  location: string;
  access: string;
  offline: string;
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

export interface WorkspaceBridge {
  status(): Promise<Health>;
  files(accountId: string, folderId: string, offset: number, browse: boolean, more: boolean): Promise<Files>;
  fileAction(accountId: string, entryId: string, operation: FileOperation): Promise<string | null>;
  legacy(accountId: string | null, problem: LegacyProblem): Promise<void>;
  quit(): Promise<void>;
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
