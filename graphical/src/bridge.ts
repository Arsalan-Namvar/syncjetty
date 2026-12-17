export type MountState = 'Unmounted' | 'Mounting' | 'Mounted' | { Failed: string };
export type WorkspaceDestination = 'authentication' | 'pending' | 'account-settings';

export interface Identity {
  id: string;
  email: string;
  name: string;
  root_id: string;
}

export type CredentialHealth = 'unknown' | 'available' | 'locked' | 'unavailable' | 'missing' | 'cancelled' | 'other';

export function credentialStatus(health: CredentialHealth): string {
  switch (health) {
    case 'available': return 'Last credential-store access succeeded; this does not verify current Google authorization.';
    case 'locked': return 'Desktop keyring is locked. Unlock it in your desktop keyring, then open the file again or use Sync now to retry pins. Reconnecting is not required by this failure.';
    case 'unavailable': return 'Desktop Secret Service is unavailable. Start the service, then open the file again or use Sync now to retry pins. This is not evidence of revoked Google authorization.';
    case 'missing': return 'No saved credential for this account. Reconnect this same account; local work and account identity are retained.';
    case 'cancelled': return 'Desktop keyring access was cancelled. Retry the file or Sync now when ready.';
    case 'other': return 'Desktop keyring access failed for an unknown reason. Retry, then review the Secret Service if it persists. Missing credentials, a locked keyring and revoked Google authorization have not been established.';
    default: return 'Credential-store health is unknown. A saved report does not establish current keyring access or Google authorization.';
  }
}

export interface HealthAccount {
  identity: Identity;
  activated: boolean;
  mount: MountState;
  mount_path: string;
  needs_reconnect: boolean;
  credential_health: CredentialHealth;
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
  publisher_configured: boolean;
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

export interface PendingTarget { kind: string; id: string }
export interface PendingItem {
  target: PendingTarget; title: string; path: string; requested: string;
  state: string; retained: string; explanation: string; actions: string[];
  entry: Record<string, unknown> | null;
  exception_count: number;
  exception_affected_count: number;
  offline_available_bytes: string;
  exception_page: { offset: number; total: number; shown: number;
    groups: { cause: string; guidance: string; affected_count: number;
      items: { id: string; title: string; reasons: { text: string; provenance: string }[]; target: PendingTarget | null }[] }[] };
}
export interface PendingPage {
  identity: Identity; offline: boolean; paused: boolean; needs_reconnect: boolean;
  total: number; offset: number; rows: PendingItem[]; selected: PendingItem | null; notice: string | null;
}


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

export function workspaceError(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  if (/timed?\s*out|timeout|deadline has elapsed/i.test(message)) {
    return 'The daemon did not respond in time. Retry connection using the health retry control or Refresh pending work. Saved details remain read-only; current account state is unknown. No work was discarded.';
  }
  return message.replace(/^Error:\s*/, '').replace(/^Error invoking remote method '[^']+':\s*(?:Error:\s*)?/, '');
}

export function mountLabel(mount: MountState): string {
  return typeof mount === 'string' ? mount : 'Mount failed';
}

export function mountFailure(mount: MountState): string | null {
  return typeof mount === 'string' ? null : mount.Failed;
}

export function needsAttention(account: HealthAccount): boolean {
  return account.needs_reconnect || !['available', 'unknown'].includes(account.credential_health ?? 'unknown') || mountFailure(account.mount) !== null ||
    account.check_error !== null || account.errors.length > 0 ||
    account.pending_uploads > 0 || account.pending_conflicts > 0 || account.held_operations > 0;
}

export function syncSummary(account: HealthAccount): string {
  if (account.needs_reconnect) return 'Reconnect required';
  if (!['available', 'unknown'].includes(account.credential_health ?? 'unknown')) return 'Credential store needs attention';
  if (account.pending_conflicts > 0 || account.held_operations > 0 || account.check_error ||
    account.errors.length > 0 || mountFailure(account.mount) !== null) return 'Sync needs attention';
  if (account.paused) return 'Sync paused';
  if (account.work_offline) return 'Sync waiting · Work offline';
  if (account.pending_uploads > 0) return 'Not fully synced';
  if (!account.activated) return 'Not activated';
  if (account.checking) return 'Checking metadata';
  return 'No pending work reported';
}
