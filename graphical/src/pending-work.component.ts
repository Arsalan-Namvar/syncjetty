import { ChangeDetectionStrategy, Component, DestroyRef, ElementRef, effect, inject, input, output, signal, untracked } from '@angular/core';
import { DatePipe } from '@angular/common';
import { FormsModule } from '@angular/forms';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatFormFieldModule } from '@angular/material/form-field';
import { MatInputModule } from '@angular/material/input';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { Identity, PendingItem, PendingPage, PendingTarget, Recovery } from './bridge';

@Component({
  selector: 'sj-pending-work', standalone: true,
  imports: [DatePipe, FormsModule, MatButtonModule, MatCardModule, MatFormFieldModule, MatInputModule, MatProgressBarModule],
  templateUrl: './pending-work.component.html',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class PendingWorkComponent {
  readonly identity = input.required<Identity>();
  readonly initialTarget = input<PendingTarget | null>(null);
  readonly navigationId = input<number | null>(null);
  readonly openConflict = output<void>();
  readonly reviewReady = output<string | null>();
  readonly page = signal<PendingPage | null>(null);
  readonly selected = signal<PendingItem | null>(null);
  readonly target = signal<PendingTarget | null>(null);
  readonly loading = signal(false);
  readonly stale = signal<string | null>(null);
  readonly fetchedAt = signal<Date | null>(null);
  readonly error = signal<string | null>(null);
  readonly message = signal<string | null>(null);
  readonly busy = signal(false);
  readonly missing = signal(false);
  readonly offset = signal(0);
  readonly exceptionOffset = signal(0);
  readonly confirmation = signal<{ item: PendingItem; operation: Recovery; value: string | null } | null>(null);
  name = '';
  destination = '';
  private timer: ReturnType<typeof setTimeout> | undefined;
  private serial = 0;
  private disposed = false;
  private activeAccount = '';
  private activeTarget: PendingTarget | null = null;
  private activeNavigation: number | null = null;
  private readonly host = inject<ElementRef<HTMLElement>>(ElementRef);
  private recoveryOrigin: HTMLElement | null = null;

  readDetails(): void {
    const heading = this.host.nativeElement.querySelector<HTMLElement>('#pending-detail-heading');
    heading?.focus();
    heading?.scrollIntoView({ block: 'start' });
  }

  cancelRecovery(): void {
    const origin = this.recoveryOrigin;
    this.confirmation.set(null);
    requestAnimationFrame(() => { if (!this.disposed && origin?.isConnected) origin.focus(); });
  }

  constructor() {
    effect(() => {
      const id = this.identity().id;
      const target = this.initialTarget();
      const navigation = this.navigationId();
      if (id === this.activeAccount && target === this.activeTarget && navigation === this.activeNavigation) return;
      this.activeAccount = id; this.activeTarget = target; this.activeNavigation = navigation;
      untracked(() => {
        ++this.serial;
        this.page.set(null); this.selected.set(null); this.target.set(target);
        this.offset.set(0); this.exceptionOffset.set(0); this.confirmation.set(null);
        this.name = ''; this.destination = ''; this.error.set(null); this.message.set(null);
        void this.refresh();
      });
    });
    inject(DestroyRef).onDestroy(() => { this.disposed = true; ++this.serial; clearTimeout(this.timer); });
  }

  key(target: PendingTarget): string { return target.kind + ':' + target.id; }
  has(item: PendingItem, action: string): boolean { return item.actions.includes(action); }

  async refresh(): Promise<void> {
    clearTimeout(this.timer);
    const serial = ++this.serial;
    const id = this.identity().id;
    this.loading.set(true);
    try {
      const page = await window.syncjetty.pending(id, this.offset(), this.target(), this.exceptionOffset());
      if (this.disposed || serial !== this.serial) return;
      this.page.set(page); this.offset.set(page.offset); this.stale.set(null); this.fetchedAt.set(new Date());
      if (this.target()) {
        this.missing.set(page.selected === null);
        if (page.selected) this.selected.set(page.selected);
      }
      this.reviewReady.emit(this.target() && !page.selected ? 'Requested pending review changed; refresh Pending work. No resolution was executed.' : null);
    } catch (error: unknown) {
      if (!this.disposed && serial === this.serial) {
        this.stale.set(String(error));
        this.reviewReady.emit('Pending review unavailable: ' + String(error) + '. Refresh connection and retry; no resolution was executed.');
      }
    } finally {
      if (!this.disposed && serial === this.serial) {
        this.loading.set(false);
        this.timer = setTimeout(() => { if (!this.busy()) void this.refresh(); }, 5000);
      }
    }
  }

  select(item: PendingItem): void {
    if (this.busy()) return;
    this.target.set(item.target); this.selected.set(item); this.missing.set(false);
    this.exceptionOffset.set(0); this.confirmation.set(null); this.error.set(null); this.message.set(null);
    this.name = ''; this.destination = '';
    void this.refresh();
  }

  keyboard(event: KeyboardEvent, index: number): void {
    const rows = this.page()?.rows ?? [];
    const next = event.key === 'ArrowDown' ? Math.min(rows.length - 1, index + 1)
      : event.key === 'ArrowUp' ? Math.max(0, index - 1) : event.key === 'Home' ? 0 : event.key === 'End' ? rows.length - 1 : -1;
    if (next < 0 || !rows[next]) return;
    event.preventDefault(); this.select(rows[next]);
    const group = (event.currentTarget as HTMLElement).parentElement;
    group?.querySelectorAll<HTMLButtonElement>('[data-pending-row]')[next]?.focus();
  }

  changePage(delta: number): void { this.offset.set(Math.max(0, this.offset() + delta * 40)); void this.refresh(); }
  exceptions(delta: number): void { this.exceptionOffset.set(Math.max(0, this.exceptionOffset() + delta * 40)); void this.refresh(); }

  propose(item: PendingItem, operation: Recovery): void {
    this.recoveryOrigin = document.activeElement as HTMLElement | null;
    this.confirmation.set({ item, operation, value: operation === 'rename' ? this.name : operation === 'inspect' ? this.destination : null });
    requestAnimationFrame(() => document.getElementById('cancel-pending-review')?.focus());
  }

  async apply(item: PendingItem, operation: Recovery, value: string | null = null): Promise<void> {
    if (this.busy() || this.stale() || this.missing()) return;
    this.busy.set(true); this.error.set(null); this.message.set(null);
    const origin = document.activeElement;
    const rowsBefore = this.page()?.rows ?? [];
    const index = Math.max(0, rowsBefore.findIndex(row => this.key(row.target) === this.key(item.target)));
    let completed = false;
    const id = this.identity().id;
    try {
      const notice = await window.syncjetty.recover(id, item.target, operation, item.entry, value);
      if (this.disposed || this.identity().id !== id) return;
      this.confirmation.set(null);
      completed = true;
      this.message.set(operation === 'permissions' || operation === 'rename' || operation === 'inspect'
        ? notice || 'Engine action finished. Inspect the current state below.'
        : 'Request accepted by the engine. Inspect current state below; acceptance is not cloud completion.');
    } catch (error: unknown) {
      if (!this.disposed && this.identity().id === id) this.error.set('Recovery failed; retained work has not been discarded. ' + String(error));
    } finally {
      if (!this.disposed && this.identity().id === id) {
        this.busy.set(false); await this.refresh();
        if (completed && !this.stale()) requestAnimationFrame(() => {
          if (this.disposed || this.identity().id !== id) return;
          if (document.activeElement !== origin && document.activeElement !== document.body) return;
          const rows = this.host.nativeElement.querySelectorAll<HTMLButtonElement>('[data-pending-row]');
          const itemSurvives = this.page()?.rows.some(row => this.key(row.target) === this.key(item.target));
          const next = rows[Math.min(index + (itemSurvives ? 1 : 0), rows.length - 1)];
          (next ?? this.host.nativeElement.querySelector<HTMLElement>('#pending-empty-heading'))?.focus();
        });
      }
    }
  }
}
