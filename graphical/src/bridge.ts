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

export interface PendingTarget { kind: string; id: string }
export interface PendingItem {
  target: PendingTarget; title: string; path: string; requested: string;
  state: string; retained: string; explanation: string; actions: string[];
  entry: Record<string, unknown> | null;
  exceptions: { entry_id: string; reason: string }[]; exception_count: number;
}
export interface PendingPage {
  identity: Identity; offline: boolean; paused: boolean; needs_reconnect: boolean;
  total: number; offset: number; rows: PendingItem[]; selected: PendingItem | null; notice: string | null;
}
export type Recovery = 'retry' | 'permissions' | 'refresh_folder' | 'rename' | 'inspect' | 'retry_pin' | 'unpin';

export interface WorkspaceBridge {
  status(): Promise<Health>;
  pending(accountId: string, offset: number, selected: PendingTarget | null, exceptionOffset: number): Promise<PendingPage>;
  recover(accountId: string, target: PendingTarget, operation: Recovery, reviewed: Record<string, unknown> | null, value: string | null): Promise<string | null>;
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
