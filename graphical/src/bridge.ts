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

export interface WorkspaceBridge {
  status(): Promise<Health>;
  legacy(accountId: string | null, problem: LegacyProblem): Promise<void>;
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
