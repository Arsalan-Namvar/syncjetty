import { DatePipe } from '@angular/common';
import { afterNextRender, ChangeDetectionStrategy, Component, computed, DestroyRef, ElementRef, inject, Injector, signal, viewChild } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatDividerModule } from '@angular/material/divider';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { MatDialog, MatDialogModule } from '@angular/material/dialog';
import { SetupComponent } from './setup.component';
import { AccountCardComponent } from './account-card.component';
import { AccountHealthComponent, PendingCategory } from './account-health.component';
import { DisconnectComponent } from './disconnect.component';
import { AccountCacheComponent } from './account-cache.component';
import { AccountActivityComponent } from './account-activity.component';
import { Health, HealthAccount, Identity, WorkspaceDestination, NavigationTarget, PendingTarget, Startup, needsAttention } from './bridge';
import { PendingWorkComponent } from './pending-work.component';
import { AppearanceComponent, AppearancePreferences } from './appearance.component';

type Route = 'accounts' | 'overview' | 'pending' | 'preferences' | 'account-settings' | 'disconnect';

@Component({
  selector: 'sj-workspace',
  standalone: true,
  imports: [DatePipe, MatButtonModule, MatCardModule, MatDividerModule, MatProgressBarModule, MatDialogModule, AccountHealthComponent, AccountCardComponent, AccountCacheComponent, PendingWorkComponent, AppearanceComponent, AccountActivityComponent, DisconnectComponent],
  templateUrl: './workspace.component.html',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class WorkspaceComponent {
  private readonly destroyRef = inject(DestroyRef);
  private readonly injector = inject(Injector);
  private readonly dialogs = inject(MatDialog);
  readonly heading = viewChild<ElementRef<HTMLHeadingElement>>('workspaceHeading');
  readonly disconnectAction = viewChild('disconnectAction', { read: ElementRef<HTMLButtonElement> });
  readonly activity = viewChild(AccountActivityComponent);
  readonly health = signal<Health | null>(null);
  readonly refreshing = signal(false);
  readonly statusError = signal<string | null>(null);
  readonly fetchedAt = signal<Date | null>(null);
  readonly actionMessage = signal<string | null>(null);
  readonly actionError = signal<string | null>(null);
  readonly actionBusy = signal(false);
  readonly route = signal<Route>('accounts');
  readonly selection = signal<Identity | null>(null);
  readonly page = signal(0);
  readonly startup = signal<Startup | null>(null);
  readonly startupError = signal<string | null>(null);
  readonly startupBusy = signal(false);
  readonly startupMessage = signal<string | null>(null);
  readonly taskStatusOpen = signal(false);
  readonly pendingTarget = signal<PendingTarget | null>(null);
  readonly pendingCategory = signal<{ kind: PendingCategory; count: number } | null>(null);
  readonly recoveryContext = signal<{ kind: 'download' | 'shared-drives'; entryId: string | null } | null>(null);
  readonly navigationId = signal<number | null>(null);
  readonly preferences = inject(AppearancePreferences);
  readonly accounts = computed(() => this.health()?.accounts ?? []);
  readonly pendingTotal = computed(() => {
    const health = this.health();
    return health === null ? null : health.accounts.reduce((total, account) =>
      total + account.pending_uploads + account.pending_conflicts + account.held_operations, 0);
  });
  readonly selected = computed(() => this.accounts().find(account => account.identity.id === this.selection()?.id) ?? null);
  readonly selectedIdentity = computed(() => this.selected()?.identity ?? this.selection());
  readonly pageCount = computed(() => Math.max(1, Math.ceil(this.accounts().length / 4)));
  readonly visibleAccounts = computed(() => this.accounts().slice(this.page() * 4, this.page() * 4 + 4));
  readonly attentionAccounts = computed(() => this.visibleAccounts().filter(needsAttention));
  readonly routineAccounts = computed(() => this.visibleAccounts().filter(account => !needsAttention(account)));
  readonly groupedAccounts = computed(() => [...this.attentionAccounts(), ...this.routineAccounts()]);
  private refreshTimer: ReturnType<typeof setTimeout> | undefined;
  private focusFrame: number | undefined;
  private disposed = false;
  private navigationReview: number | null = null;
  private categoryRequest = 0;
  private disconnectReturnRoute: Route = 'overview';

  constructor() {
    this.destroyRef.onDestroy(() => {
      this.disposed = true;
      clearTimeout(this.refreshTimer);
      if (this.focusFrame !== undefined) cancelAnimationFrame(this.focusFrame);
    });
    const unsubscribe = window.syncjetty.onNavigation(target => { void this.openNavigation(target); });
    this.destroyRef.onDestroy(unsubscribe);
    void this.refresh();
  }

  async refresh(): Promise<void> {
    if (this.refreshing()) return;
    clearTimeout(this.refreshTimer);
    this.refreshing.set(true);
    try {
      const health = await window.syncjetty.status();
      if (this.disposed) return;
      const focused = document.activeElement;
      const card = focused instanceof HTMLElement ? focused.closest('[data-account-id]') : null;
      const accountId = card?.getAttribute('data-account-id');
      const action = focused?.getAttribute('data-focus-action');
      if (focused instanceof HTMLElement && accountId && action) {
        afterNextRender(() => {
          if (this.disposed) return;
          if (focused.isConnected && document.activeElement === focused) return;
          if (document.activeElement !== document.body) return;
          const currentCard = Array.from(document.querySelectorAll('[data-account-id]'))
            .find(node => node.getAttribute('data-account-id') === accountId);
          const control = currentCard?.querySelector<HTMLElement>('[data-focus-action="' + action + '"]')
            ?? currentCard?.querySelector<HTMLElement>('[data-focus-action="overview"]');
          control?.focus({ preventScroll: true });
        }, { injector: this.injector });
      }
      this.adoptHealth(health);
    } catch (error: unknown) {
      if (!this.disposed) this.statusError.set(this.errorMessage(error));
    } finally {
      if (!this.disposed) {
        this.refreshing.set(false);
        this.refreshTimer = setTimeout(() => { void this.refresh(); }, this.route() === 'overview' ? 1000 : 15000);
      }
    }
  }

  adoptHealth(health: Health): void {
    this.health.set(health);
    this.fetchedAt.set(new Date());
    this.statusError.set(null);
    if (this.page() >= this.pageCount()) this.page.set(this.pageCount() - 1);
  }

  navigate(route: Route, focusAction?: 'reconnect'): void {
    ++this.categoryRequest;
    this.recoveryContext.set(null);
    if (route === 'disconnect') this.disconnectReturnRoute = this.route();
    this.route.set(route);
    if (route === 'overview') void this.refresh();
    if (route === 'preferences') void this.refreshStartup();
    this.pendingCategory.set(null);
    if (route !== 'pending') this.pendingTarget.set(null);
    this.focusWorkspace(focusAction);
  }

  select(account: HealthAccount): void {
    this.selection.set({ ...account.identity });
    this.navigate('overview');
  }

  focusWorkspace(focusAction?: 'reconnect'): void {
    if (this.focusFrame !== undefined) cancelAnimationFrame(this.focusFrame);
    this.focusFrame = requestAnimationFrame(() => {
      if (focusAction === 'reconnect' && this.activity()?.focusReconnect()) return;
      this.heading()?.nativeElement.focus();
      this.heading()?.nativeElement.scrollIntoView({ block: 'start' });
    });
  }

  changePage(delta: number): void {
    this.page.update(page => Math.max(0, Math.min(this.pageCount() - 1, page + delta)));
    this.focusWorkspace();
  }

  disconnectClosed(removed: boolean): void {
    this.actionMessage.set(removed ? 'Selected account disconnected safely. Drive contents and unrelated accounts were not removed. Recovery export remains at its chosen destination.' : 'Disconnect cancelled. No account removal was requested.');
    if (removed) {
      this.navigate('accounts');
    } else {
      const accountId = this.selectedIdentity()?.id;
      if (this.focusFrame !== undefined) cancelAnimationFrame(this.focusFrame);
      const returnRoute = this.disconnectReturnRoute;
      this.route.set(returnRoute);
      afterNextRender(() => {
        if (this.disposed || this.route() !== returnRoute || this.selectedIdentity()?.id !== accountId) return;
        this.disconnectAction()?.nativeElement.focus();
      }, { injector: this.injector });
    }
    void this.refresh();
  }

  setup(account: HealthAccount | null = null): void {
    const dialog = this.dialogs.open(SetupComponent, { data: account, disableClose: true, width: '680px', maxWidth: 'calc(100vw - 24px)', autoFocus: 'first-heading', restoreFocus: true });
    dialog.afterClosed().subscribe(() => {
      void this.refresh().then(() => { if (document.activeElement === document.body) this.focusWorkspace(); });
    });
  }

  openDestination(identity: Identity, destination: WorkspaceDestination): void {
    this.selection.set(identity);
    this.actionError.set(null);
    this.actionMessage.set(null);
    if (destination === 'pending') this.pendingTarget.set(null);
    this.navigate(destination === 'authentication' ? 'overview' : destination, destination === 'authentication' ? 'reconnect' : undefined);
  }

  inspectPending(identity: Identity, category: PendingCategory): void {
    this.openDestination(identity, 'pending');
    const account = this.selected();
    const count = account ? category === 'upload' ? account.pending_uploads : category === 'conflict' ? account.pending_conflicts : account.held_operations : 0;
    this.pendingCategory.set({ kind: category, count });
    this.navigationId.set(-this.categoryRequest);
  }

  async openStorage(): Promise<void> {
    const identity = this.selectedIdentity();
    if (!identity || this.actionBusy()) return;
    this.actionBusy.set(true);
    this.actionError.set(null);
    try { this.adoptHealth(await window.syncjetty.openStorage(identity.id)); }
    catch (error) { this.actionError.set(this.errorMessage(error)); }
    finally { this.actionBusy.set(false); }
  }
  async refreshStartup(enabled?: boolean): Promise<void> {
    if (this.startupBusy()) return;
    this.startupBusy.set(true); this.startupError.set(null); this.startupMessage.set(null);
    try {
      const state = enabled === undefined ? await window.syncjetty.startup() : await window.syncjetty.setStartup(enabled);
      this.startup.set(state);
      if (enabled !== undefined) this.startupMessage.set('Login startup ' + (state.enabled ? 'enabled' : 'disabled') + '. No engine start or stop was requested.');
    } catch (error) {
      this.startup.set(null);
      this.startupError.set('Login startup could not be confirmed. ' + this.errorMessage(error));
    } finally { this.startupBusy.set(false); }
  }

  private async openNavigation(target: NavigationTarget): Promise<void> {
    this.navigationReview = null;
    try {
      if (this.dialogs.openDialogs.length) throw new Error('Finish or cancel the open dialog, then retry. Sign-in and local work are unchanged.');
      const health = await window.syncjetty.status();
      if (this.dialogs.openDialogs.length) throw new Error('Finish or cancel the open dialog, then retry. Sign-in and local work are unchanged.');
      this.actionError.set(null);
      this.actionMessage.set(null);
      this.adoptHealth(health);
      if (!target.accountId) {
        this.selection.set(null); this.navigate('accounts');
      } else {
        const account = health.accounts.find(account => account.identity.id === target.accountId);
        if (!account) {
          this.selection.set(null); this.navigate('accounts');
          throw new Error('Requested account ' + target.accountId + ' is disconnected. Open All accounts or reconnect it; no other account was selected.');
        }
        this.selection.set({ ...account.identity });
        const pending = ['pending', 'conflict', 'upload', 'namespace', 'scope', 'name', 'pin'].includes(target.problem);
        this.pendingTarget.set(null);
        if (pending && target.entryId) {
          const item = { kind: target.problem, id: target.entryId };
          const review = await window.syncjetty.pending(account.identity.id, 0, item, 0);
          if (this.dialogs.openDialogs.length) throw new Error('Finish or cancel the open dialog, then retry. No recovery was executed.');
          if (!review.selected) {
            this.navigate('pending');
            throw new Error('Requested pending review is no longer available for ' + account.identity.email + '. Refresh Pending work to inspect current work; no resolution was executed.');
          }
          this.pendingTarget.set(item);
        }
        if (pending) { this.navigationReview = target.id; this.navigationId.set(target.id); }
        this.navigate(pending ? 'pending' : target.problem === 'settings' ? 'account-settings' : 'overview', target.problem === 'authentication' ? 'reconnect' : undefined);
        if (target.problem === 'download' || target.problem === 'shared-drives') {
          this.recoveryContext.set({ kind: target.problem, entryId: target.entryId });
        }
      }
      if (this.navigationReview === null) afterNextRender(() => { void window.syncjetty.navigationDone(target.id, null); }, { injector: this.injector });
    } catch (error) {
      const message = 'Could not open requested review: ' + this.errorMessage(error);
      this.actionError.set(message); this.actionMessage.set(null);
      await window.syncjetty.navigationDone(target.id, message);
    }
  }

  pendingReviewReady(error: string | null): void {
    const id = this.navigationReview;
    if (id === null) return;
    this.navigationReview = null;
    if (error) this.actionError.set(error);
    afterNextRender(() => { void window.syncjetty.navigationDone(id, error); }, { injector: this.injector });
  }

  async cancelPendingAuthorization(): Promise<void> {
    const operation = this.health()?.authorization_operation;
    if (this.actionBusy() || !operation || operation.reconnect !== null) return;
    this.actionBusy.set(true); this.actionError.set(null);
    this.actionMessage.set('Cancelling Google sign-in… Waiting for credential publication.');
    try {
      this.adoptHealth(await window.syncjetty.cancelSetup(operation.id));
      this.actionMessage.set('Google sign-in cancellation acknowledged. Accounts and local work are unchanged.');
    } catch (error) {
      this.actionMessage.set(null);
      this.actionError.set('Google sign-in cancellation was not acknowledged. Refresh health and retry: ' + this.errorMessage(error));
    } finally { this.actionBusy.set(false); }
  }

  async closeWindow(): Promise<void> {
    try { await window.syncjetty.closeWindow(); }
    catch (error) { this.actionError.set('Could not close the window. Try Close window again; Quit Syncjetty requests safe shutdown instead. ' + this.errorMessage(error)); }
  }

  async quit(): Promise<void> {
    if (this.actionBusy()) return;
    this.actionBusy.set(true);
    this.actionError.set(null);
    this.actionMessage.set('Safely unmounting drives and stopping background work…');
    try {
      await window.syncjetty.quit();
      this.actionMessage.set('Safe shutdown acknowledged.');
    } catch (error: unknown) {
      this.actionMessage.set(null);
      this.actionError.set('Quit refused or failed. Close open files, directories and storage openers, then retry Quit Syncjetty. The window stays open; local work is retained. ' + this.errorMessage(error));
    } finally {
      this.actionBusy.set(false);
    }
  }

  private errorMessage(error: unknown): string {
    return error instanceof Error ? error.message : String(error);
  }
}
