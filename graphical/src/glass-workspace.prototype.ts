import { ChangeDetectionStrategy, Component, DestroyRef, computed, inject, input, signal } from '@angular/core';
import { JsonPipe, NgTemplateOutlet } from '@angular/common';
import { Health, HealthAccount, mountLabel } from './bridge';
import { glassVariant, PrototypeSwitcherComponent } from './prototype-switcher.component';

// THROWAWAY: three glassmorphism layouts on the existing workspace via ?variant=A|B|C.
// Question: which hierarchy best balances account health, pending work, and offline storage?
// Browser preview uses explicitly fictional, memory-only accounts. Engine data stays read-only.
const previewHealth: Health = {
  accounts: [
    { identity: { id: 'preview-studio', email: 'alex@northstar.studio', name: 'Northstar Studio', root_id: 'preview-root' }, activated: true, mount: 'Mounted', mount_path: '~/Drives/Northstar', needs_reconnect: false, paused: false, work_offline: false, checking: true, last_successful_check: 1796859000, check_error: null, pending_uploads: 3, pending_conflicts: 1, held_operations: 0, errors: [], cache_storage: { budget_bytes: '21474836480', protected_bytes: '5368709120', evictable_bytes: '3221225472', reclaimable_bytes: '3221225472', retained_in_use_bytes: '0' } },
    { identity: { id: 'preview-personal', email: 'alex.morgan@gmail.com', name: 'Personal', root_id: 'preview-root-personal' }, activated: true, mount: 'Mounted', mount_path: '~/Drives/Personal', needs_reconnect: false, paused: false, work_offline: false, checking: false, last_successful_check: 1796859000, check_error: null, pending_uploads: 0, pending_conflicts: 0, held_operations: 0, errors: [], cache_storage: { budget_bytes: '10737418240', protected_bytes: '2147483648', evictable_bytes: '1073741824', reclaimable_bytes: '1073741824', retained_in_use_bytes: '0' } },
    { identity: { id: 'preview-archive', email: 'archive@northstar.studio', name: 'Studio Archive', root_id: 'preview-root-archive' }, activated: true, mount: 'Mounted', mount_path: '~/Drives/Archive', needs_reconnect: false, paused: true, work_offline: true, checking: false, last_successful_check: 1796859000, check_error: null, pending_uploads: 0, pending_conflicts: 0, held_operations: 0, errors: [], cache_storage: { budget_bytes: '42949672960', protected_bytes: '12884901888', evictable_bytes: '0', reclaimable_bytes: '0', retained_in_use_bytes: '0' } },
  ], authorizing: false, authorization_operation: null, authorization_outcomes: [], notice: null, notification_status: 'Desktop notifications available',
};

@Component({
  selector: 'sj-glass-prototype',
  imports: [JsonPipe, NgTemplateOutlet, PrototypeSwitcherComponent],
  templateUrl: './glass-workspace.prototype.html',
  styleUrl: './glass-workspace.prototype.scss',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class GlassWorkspacePrototypeComponent {
  readonly health = input<Health | null>(previewHealth);
  readonly refreshing = input(false);
  readonly error = input<string | null>(null);
  readonly demo = input(true);
  readonly variant = signal(glassVariant());
  readonly dark = signal(new URL(location.href).searchParams.get('theme') === 'dark');
  readonly destination = signal('Overview');
  readonly selectedId = signal<string | null>(null);
  readonly stateOpen = signal(false);
  readonly accounts = computed(() => this.health()?.accounts ?? []);
  readonly selected = computed(() => this.accounts().find(account => account.identity.id === this.selectedId()) ?? this.accounts()[0] ?? null);
  readonly totals = computed(() => this.accounts().reduce((sum, account) => ({
    uploads: sum.uploads + account.pending_uploads,
    conflicts: sum.conflicts + account.pending_conflicts,
    held: sum.held + account.held_operations,
    protected: sum.protected + Number(account.cache_storage.protected_bytes),
    cached: sum.cached + Number(account.cache_storage.protected_bytes) + Number(account.cache_storage.evictable_bytes),
    budget: sum.budget + Number(account.cache_storage.budget_bytes),
  }), { uploads: 0, conflicts: 0, held: 0, protected: 0, cached: 0, budget: 0 }));
  readonly snapshot = computed(() => ({ variant: this.variant(), theme: this.dark() && this.variant() === 'C' ? 'dark' : 'light', source: this.demo() ? 'Fictional preview · memory only' : 'Read-only engine snapshot', destination: this.destination(), selectedAccount: this.selected()?.identity.id ?? null, refreshing: this.refreshing(), error: this.error(), health: this.health() }));
  readonly mountLabel = mountLabel;
  readonly destinations = ['Overview', 'Pending work', 'Offline storage'];
  readonly Number = Number;
  readonly Math = Math;
  constructor() {
    const update = () => {
      this.variant.set(glassVariant());
      this.dark.set(new URL(location.href).searchParams.get('theme') === 'dark');
    };
    window.addEventListener('popstate', update);
    inject(DestroyRef).onDestroy(() => window.removeEventListener('popstate', update));
  }
  toggleTheme(): void {
    const url = new URL(location.href);
    url.searchParams.set('theme', this.dark() ? 'light' : 'dark');
    history.replaceState(null, '', url);
    window.dispatchEvent(new PopStateEvent('popstate'));
  }
  select(account: HealthAccount): void {
    this.selectedId.set(account.identity.id);
    this.destination.set('Overview');
  }
  bytes(value: number | string): string {
    const gib = Number(value) / 1073741824;
    return `${gib.toLocaleString('en', { maximumFractionDigits: 1 })} GB`;
  }
}

@Component({
  selector: 'sj-workspace',
  imports: [GlassWorkspacePrototypeComponent],
  template: '<sj-glass-prototype />',
})
export class GlassPrototypePreviewComponent {}
