import { ChangeDetectionStrategy, Component, DestroyRef, ElementRef, effect, inject, input, output, signal, untracked } from '@angular/core';
import { DatePipe } from '@angular/common';
import { FormsModule } from '@angular/forms';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatFormFieldModule } from '@angular/material/form-field';
import { MatInputModule } from '@angular/material/input';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import type { Identity, PendingItem, PendingPage, PendingTarget, Recovery, TypedConflictReview, ReviewedEntry } from './bridge';

@Component({
  selector: 'sj-pending-work', standalone: true,
  imports: [DatePipe, FormsModule, MatButtonModule, MatCardModule, MatFormFieldModule, MatInputModule, MatProgressBarModule],
  templateUrl: './pending-work.component.html',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class PendingWorkComponent {
  readonly identity = input.required<Identity>();
  readonly openConflict = output<void>();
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
  readonly typedReview = signal<TypedConflictReview | null>(null);
  readonly conflictChoice = signal('');
  private conflictOrigin: HTMLElement | null = null;
  reviewedText(review: TypedConflictReview): string {
    const describe = (entry: ReviewedEntry) => `${entry.name} · Item ID: ${entry.id} · parents: ${entry.parents.join(', ')} · version: ${entry.version ?? 'unavailable'} · content revision: ${entry.content_revision ?? 'unavailable'} · size: ${entry.size ?? 'unavailable'} · shortcut target identity: ${JSON.stringify(entry.shortcut ?? null)}`;
    if (review.kind === 'namespace') return `LOCAL namespace: ${describe(review.local)}\nDRIVE: ${describe(review.remote.entry)} · validator: ${review.remote.revision}`;
    const r = review.review;
    const direction = r.local_deleted ? 'LOCAL deletion versus DRIVE edit' : r.remote.trashed ? 'DRIVE deletion versus LOCAL edit' : 'DRIVE move outside streamed scope versus LOCAL edit';
    return `${direction}\nLOCAL: ${r.local_deleted ? 'Deleted' : 'Surviving edited identity'} · ${describe(r.local)} · generation: ${r.local_generation} · digest: ${r.local_digest ?? 'unavailable'}\nDRIVE: ${r.remote.trashed ? 'Deleted / trashed' : 'Present reviewed identity'} · ${describe(r.remote.file.entry)} · validator: ${r.remote.file.revision}${r.restored ? '\nAlready restored replacement identity: ' + describe(r.restored.entry) + ' · validator: ' + r.restored.revision : ''}`;
  }
  choices(review: TypedConflictReview): string[] { return review.kind === 'namespace' ? ['KeepLocal', 'KeepDrive'] : review.choice ? [review.choice] : ['KeepEdited', 'DeleteBoth']; }
  choiceLabel(choice: string): string {
    return ({ KeepLocal: 'Keep local placement', KeepDrive: 'Keep Drive placement', KeepEdited: 'Preserve the edited file on both sides', DeleteBoth: 'Permanently delete on both sides' } as Record<string, string>)[choice] ?? '';
  }
  consequence(review: TypedConflictReview, choice: string): string {
    if (!choice) return 'No choice selected. Nothing will change until separate confirmation.';
    const scope = ' Only this account and this reviewed item resolution are affected. Shortcut targets and target contents are never modified; access is never borrowed from another account.';
    if (review.kind === 'namespace') return (choice === 'KeepLocal' ? 'Apply the reviewed local name and parent placement to the reviewed Drive identity; contents remain unchanged.' : 'Discard the reviewed local rename/move intent and restore the reviewed Drive name and placement locally; contents remain unchanged.') + scope;
    const r = review.review;
    if (choice === 'DeleteBoth') return `Permanently remove local and Drive identity ${r.local.id} / ${r.remote.file.entry.id}, including surviving contents. No Trash or recovery copy. Remote folders remain held: deletion is unsupported even for empty folders.` + scope;
    if (r.local_deleted) return `Preserve edited Drive survivor ${r.remote.file.entry.id} (${r.remote.file.entry.name}), content revision ${r.remote.file.entry.content_revision ?? 'unavailable'}, and restore the reviewed synchronized name and placement on both sides. The surviving Drive identity is retained; shortcut target details are preserved.` + scope;
    const destination = r.restored
      ? `Continue the interrupted restoration using already restored Drive identity ${r.restored.entry.id} (${r.restored.entry.name}), validator ${r.restored.revision}; the engine revalidates it before retrying.`
      : r.remote.trashed
        ? `Create a replacement with a fresh Drive identity at the reviewed synchronized location. Deleted Drive identity ${r.remote.file.entry.id} is not restored or reused.`
        : `Bring moved-out Drive identity ${r.remote.file.entry.id} back to the reviewed synchronized location, then apply the reviewed local contents.`;
    return `Preserve edited local survivor ${r.local.id} (${r.local.name}) on both sides. ${destination} Local digest: ${r.local_digest ?? 'unavailable'}.` + scope;
  }
  async reviewTyped(item: PendingItem): Promise<void> {
    if (this.busy() || this.stale() || this.missing()) return;
    this.busy.set(true); this.typedReview.set(null); this.conflictChoice.set(''); this.error.set(null);
    const account = this.identity().id;
    try {
      const review = await window.syncjetty.reviewTypedConflict(account, item.target.id);
      if (!this.disposed && account === this.identity().id && this.target()?.id === item.target.id) this.typedReview.set(review);
    } catch (error) { this.error.set('Review unavailable; retained work remains protected. ' + String(error)); }
    finally { this.busy.set(false); }
  }
  showConflictConfirmation(): void {
    if (!this.typedReview() || !this.conflictChoice()) return;
    this.conflictOrigin = document.activeElement as HTMLElement;
    this.host.nativeElement.querySelector<HTMLDialogElement>('#typed-conflict-dialog')?.showModal();
    this.host.nativeElement.querySelector<HTMLElement>('#cancel-typed-conflict')?.focus();
  }
  cancelConflict(): void {
    this.host.nativeElement.querySelector<HTMLDialogElement>('#typed-conflict-dialog')?.close();
    this.conflictOrigin?.focus();
  }
  async resolveTyped(): Promise<void> {
    const review = this.typedReview(); const item = this.selected(); const choice = this.conflictChoice();
    if (!review || !item || !choice || this.busy() || this.stale() || this.missing()) return;
    const id = this.identity().id;
    const origin = this.conflictOrigin;
    const index = Math.max(0, (this.page()?.rows ?? []).findIndex(row => this.key(row.target) === this.key(item.target)));
    let completed = false;
    this.busy.set(true); this.error.set(null);
    try {
      const notice = await window.syncjetty.resolveTypedConflict(id, item.target.id, review, choice);
      if (this.disposed || this.identity().id !== id) return;
      completed = true;
      this.message.set(notice || 'Engine request finished. Inspect current pending work; held operations are not completed deletions.');
    } catch (error) {
      if (!this.disposed && this.identity().id === id) this.error.set('Review expired or resolution failed. Refresh reviewed states and choose again. Acknowledged work remains retained; no automatic retry. ' + String(error));
    } finally {
      if (!this.disposed && this.identity().id === id) {
        this.host.nativeElement.querySelector<HTMLDialogElement>('#typed-conflict-dialog')?.close();
        this.typedReview.set(null); this.conflictChoice.set(''); this.busy.set(false);
        await this.refresh();
        requestAnimationFrame(() => {
          if (this.disposed || this.identity().id !== id) return;
          if (document.activeElement !== origin && document.activeElement !== document.body) return;
          if (!completed || this.stale()) {
            this.host.nativeElement.querySelector<HTMLElement>(this.stale() ? '#pending-stale-heading' : '#pending-error')?.focus();
            return;
          }
          const rows = this.host.nativeElement.querySelectorAll<HTMLButtonElement>('[data-pending-row]');
          const itemSurvives = this.page()?.rows.some(row => this.key(row.target) === this.key(item.target));
          const next = rows[Math.min(index + (itemSurvives ? 1 : 0), rows.length - 1)];
          (next ?? this.host.nativeElement.querySelector<HTMLElement>('#pending-empty-heading'))?.focus();
        });
      }
    }
  }
  name = '';
  destination = '';
  private timer: ReturnType<typeof setTimeout> | undefined;
  private serial = 0;
  private disposed = false;
  private activeAccount = '';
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
      if (id === this.activeAccount) return;
      this.activeAccount = id;
      untracked(() => {
        ++this.serial;
        this.page.set(null); this.selected.set(null); this.target.set(null);
        this.offset.set(0); this.exceptionOffset.set(0); this.confirmation.set(null);
        this.typedReview.set(null); this.conflictChoice.set('');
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
    const reviewed = this.typedReview();
    this.loading.set(true);
    try {
      const page = await window.syncjetty.pending(id, this.offset(), this.target(), this.exceptionOffset());
      if (this.disposed || serial !== this.serial) return;
      this.page.set(page); this.offset.set(page.offset); this.stale.set(null); this.fetchedAt.set(new Date());
      if (this.target()) {
        this.missing.set(page.selected === null);
        if (reviewed && this.typedReview() === reviewed && JSON.stringify(page.selected?.typed_review ?? null) !== JSON.stringify(reviewed)) {
          this.cancelConflict(); this.typedReview.set(null); this.conflictChoice.set('');
          this.error.set('Review expired: pending identity or reviewed local/Drive states changed. Refresh conflict review and choose again.');
        }
        if (page.selected) this.selected.set(page.selected);
      }
    } catch (error: unknown) {
      if (!this.disposed && serial === this.serial) {
        this.stale.set(String(error));
        if (this.typedReview()) { this.cancelConflict(); this.typedReview.set(null); this.conflictChoice.set(''); }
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
    this.cancelConflict(); this.typedReview.set(null); this.conflictChoice.set('');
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
