import { DatePipe } from '@angular/common';
import { afterNextRender, ChangeDetectionStrategy, Component, computed, DestroyRef, ElementRef, inject, Injector, signal, viewChild } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatDividerModule } from '@angular/material/divider';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { AccountCardComponent } from './account-card.component';
import { AccountHealthComponent } from './account-health.component';
import { DisconnectComponent } from './disconnect.component';
import { Health, HealthAccount, Identity, LegacyProblem, needsAttention } from './bridge';

type Route = 'accounts' | 'overview' | 'preferences' | 'disconnect';

@Component({
  selector: 'sj-workspace',
  standalone: true,
  imports: [DatePipe, MatButtonModule, MatCardModule, MatDividerModule, MatProgressBarModule, AccountHealthComponent, AccountCardComponent, DisconnectComponent],
  templateUrl: './workspace.component.html',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class WorkspaceComponent {
  private readonly destroyRef = inject(DestroyRef);
  private readonly injector = inject(Injector);
  readonly heading = viewChild<ElementRef<HTMLHeadingElement>>('workspaceHeading');
  readonly disconnectAction = viewChild('disconnectAction', { read: ElementRef<HTMLButtonElement> });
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
  readonly appearance = signal('Light — app fallback; system appearance unavailable');
  readonly accounts = computed(() => this.health()?.accounts ?? []);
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

  constructor() {
    const dark = window.matchMedia('(prefers-color-scheme: dark)');
    const light = window.matchMedia('(prefers-color-scheme: light)');
    const updateAppearance = (): void => {
      this.appearance.set(dark.matches ? 'Dark — following system' : light.matches ? 'Light — following system' : 'Light — app fallback; system appearance unavailable');
    };
    updateAppearance();
    dark.addEventListener('change', updateAppearance);
    light.addEventListener('change', updateAppearance);
    this.destroyRef.onDestroy(() => {
      this.disposed = true;
      clearTimeout(this.refreshTimer);
      if (this.focusFrame !== undefined) cancelAnimationFrame(this.focusFrame);
      dark.removeEventListener('change', updateAppearance);
      light.removeEventListener('change', updateAppearance);
    });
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
      this.health.set(health);
      this.fetchedAt.set(new Date());
      this.statusError.set(null);
      if (this.page() >= this.pageCount()) this.page.set(this.pageCount() - 1);
    } catch (error: unknown) {
      if (!this.disposed) this.statusError.set(this.errorMessage(error));
    } finally {
      if (!this.disposed) {
        this.refreshing.set(false);
        this.refreshTimer = setTimeout(() => { void this.refresh(); }, 15000);
      }
    }
  }

  navigate(route: Route): void {
    this.route.set(route);
    this.focusWorkspace();
  }

  select(account: HealthAccount): void {
    this.selection.set({ ...account.identity });
    this.navigate('overview');
  }

  focusWorkspace(): void {
    if (this.focusFrame !== undefined) cancelAnimationFrame(this.focusFrame);
    this.focusFrame = requestAnimationFrame(() => {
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
      this.route.set('overview');
      afterNextRender(() => {
        if (this.disposed || this.route() !== 'overview' || this.selectedIdentity()?.id !== accountId) return;
        this.disconnectAction()?.nativeElement.focus();
      }, { injector: this.injector });
    }
    void this.refresh();
  }

  async legacy(accountId: string | null, problem: LegacyProblem): Promise<void> {
    if (this.actionBusy()) return;
    this.actionBusy.set(true);
    this.actionError.set(null);
    this.actionMessage.set(null);
    try {
      await window.syncjetty.legacy(accountId, problem);
      this.actionMessage.set('Opened legacy settings. Complete the selected task there; this workspace stays open.');
    } catch (error: unknown) {
      this.actionError.set('Could not open legacy settings: ' + this.errorMessage(error));
    } finally {
      this.actionBusy.set(false);
    }
  }

  async quit(): Promise<void> {
    if (this.actionBusy()) return;
    this.actionBusy.set(true);
    this.actionError.set(null);
    this.actionMessage.set('Requesting safe shutdown…');
    try {
      await window.syncjetty.quit();
      this.actionMessage.set('Safe shutdown acknowledged.');
    } catch (error: unknown) {
      this.actionMessage.set(null);
      this.actionError.set('Quit refused or failed. The window remains open: ' + this.errorMessage(error));
    } finally {
      this.actionBusy.set(false);
    }
  }

  private errorMessage(error: unknown): string {
    return error instanceof Error ? error.message : String(error);
  }
}
