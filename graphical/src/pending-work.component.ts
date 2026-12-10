import { ChangeDetectionStrategy, Component, DestroyRef, ElementRef, computed, effect, inject, input, output, signal, untracked } from '@angular/core';
import { DatePipe } from '@angular/common';
import { FormsModule } from '@angular/forms';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatFormFieldModule } from '@angular/material/form-field';
import { MatInputModule } from '@angular/material/input';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { A11yModule } from '@angular/cdk/a11y';
import { MatDialog, MatDialogModule, MatDialogRef, MAT_DIALOG_DATA } from '@angular/material/dialog';
import { MatRadioModule } from '@angular/material/radio';
import { ConflictChoice, ConflictReview, Identity, PendingItem, PendingPage, PendingTarget, Recovery, WorkspaceDestination } from './bridge';

const conflictLabels: Record<ConflictChoice, string> = { KeepLocal: 'Keep local', KeepDrive: 'Keep Drive', KeepBoth: 'Keep both' };
const conflictConsequences: Record<ConflictChoice, string> = {
  KeepLocal: 'Preserve the reviewed local contents at the original file. Replace the reviewed Drive contents with these local contents. No separately named Drive copy is created.',
  KeepDrive: 'Preserve the reviewed Drive contents on Drive and install them locally, replacing the local file contents. No separately named local copy is created.',
  KeepBoth: 'Preserve the local contents at the original local name and upload them to the original Drive identity. First preserve the reviewed Drive contents as a separate file on Drive and locally, using the engine’s dated Drive conflict name and a numeric suffix if that name is occupied. No existing sibling is overwritten.',
};

@Component({
  selector: 'sj-conflict-metadata', standalone: true,
  template: `
    <div class="version-comparison">
      @for (side of sides(); track side.label) {
        <section [attr.aria-label]="side.label + ' version metadata'">
          <h3>{{ side.label }} version</h3>
          <dl>
            <dt>Name</dt><dd>{{ side.entry.name }}</dd>
            <dt>Type</dt><dd>{{ side.entry.mime_type }}</dd>
            <dt>Size in bytes</dt><dd>{{ side.entry.size ?? 'Unavailable' }}</dd>
            <dt>Modified time (saved metadata)</dt><dd>{{ side.entry.modified_time ?? 'Unavailable' }}</dd>
            <dt>Metadata version</dt><dd>{{ side.entry.version ?? 'Unavailable' }}</dd>
            @if (side.label === 'Drive') {
              <dt>Drive permits content replacement</dt><dd>{{ review().remote.can_edit ? 'Yes' : 'No' }}</dd>
              <dt>Drive permits adding children</dt><dd>{{ review().remote.can_add_children ? 'Yes' : 'No' }}</dd>
            }
            <dt>Owners (saved metadata)</dt><dd>{{ side.entry.access?.owners?.join(', ') || 'Unavailable' }}</dd>
            <dt>Shared with me</dt><dd>{{ side.entry.access ? (side.entry.access.shared_with_me ? 'Yes' : 'No') : 'Unavailable' }}</dd>
            <dt>Metadata permits editing / adding children</dt><dd>{{ side.entry.access ? (side.entry.access.can_edit ? 'Yes' : 'No') + ' / ' + (side.entry.access.can_add_children ? 'Yes' : 'No') : 'Unavailable' }}</dd>
          </dl>
          <details class="support-disclosure">
            <summary>Version support details</summary>
            <dl>
              <dt>Item identity</dt><dd>{{ side.entry.id }}</dd>
              <dt>Parent identities</dt><dd>{{ side.entry.parents.join(', ') || 'Unavailable' }}</dd>
              <dt>Content revision</dt><dd>{{ side.entry.content_revision ?? 'Unavailable' }}</dd>
              @if (side.label === 'Local') {
                <dt>Local generation</dt><dd>{{ review().local_generation }}</dd>
                <dt>Local SHA-256</dt><dd>{{ review().local_digest }}</dd>
              } @else {
                <dt>Drive conditional validator</dt><dd>{{ review().remote.revision }}</dd>
              }
            </dl>
          </details>
        </section>
      }
    </div>
    <p>Saved metadata only · no content preview. Modified time is provider metadata, not a local save time.</p>`,
  styles: [`:host { display:block; min-width:0; overflow-wrap:anywhere; } .version-comparison { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:16px; } section { min-width:0; } dt { font-weight:600; } dd { margin:4px 0 12px; white-space:pre-wrap; user-select:text; } @media(max-width:520px) { .version-comparison { grid-template-columns:minmax(0,1fr); } }`],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
class ConflictMetadataComponent {
  readonly review = input.required<ConflictReview>();
  readonly sides = computed(() => [{ label: 'Local', entry: this.review().local }, { label: 'Drive', entry: this.review().remote.entry }]);
}

interface ContentConfirmation { identity: Identity; item: PendingItem; review: ConflictReview; choice: ConflictChoice; consequence: string }

@Component({
  selector: 'sj-content-confirmation', standalone: true,
  imports: [A11yModule, MatButtonModule, MatDialogModule, ConflictMetadataComponent],
  template: `
    <h2 mat-dialog-title>Confirm reviewed conflict resolution</h2>
    <mat-dialog-content>
      <p>Account: {{ context.identity.name }} · {{ context.identity.email }} · {{ context.identity.id }}</p>
      <p>Path: {{ context.item.path }} · Item ID: {{ context.item.target.id }}</p>
      <p>Reason reviewed: {{ context.item.explanation }}</p>
      <p>Retained state: {{ context.item.retained }}</p>
      <sj-conflict-metadata [review]="context.review" />
      <h3>{{ label }}</h3><p>{{ context.consequence }}</p>
      <p>The engine will revalidate both versions and conditionally apply only this choice. Changed state requires refreshed review and a new choice. Cancel changes nothing.</p>
    </mat-dialog-content>
    <mat-dialog-actions>
      <button mat-button [mat-dialog-close]="false" cdkFocusInitial>Cancel conflict confirmation</button>
      <button mat-flat-button [mat-dialog-close]="true">Confirm {{ label }}</button>
    </mat-dialog-actions>`,
  changeDetection: ChangeDetectionStrategy.OnPush,
})
class ContentConfirmationComponent {
  readonly context = inject<ContentConfirmation>(MAT_DIALOG_DATA);
  readonly label = conflictLabels[this.context.choice];
}
import type { TypedConflictReview, ReviewedEntry } from './bridge';

@Component({
  selector: 'sj-typed-conflict-metadata', standalone: true,
  template: `
    <div class="version-comparison">
      @for (side of sides(); track side.label) {
        <section [attr.aria-label]="side.label + ' reviewed state'">
          <h3>{{ side.label }} reviewed state</h3>
          <dl>
            <dt>State</dt><dd>{{ side.state }}</dd>
            <dt>Name</dt><dd>{{ side.entry.name }}</dd>
            <dt>Type</dt><dd>{{ side.entry.mime_type }}</dd>
            <dt>Size in bytes</dt><dd>{{ side.entry.size ?? 'Unavailable' }}</dd>
            <dt>Metadata version</dt><dd>{{ side.entry.version ?? 'Unavailable' }}</dd>
            <dt>Content revision</dt><dd>{{ side.entry.content_revision ?? 'Unavailable' }}</dd>
            <dt>Modified time (saved metadata)</dt><dd>{{ side.entry.modified_time ?? 'Unavailable' }}</dd>
            <dt>Parent identities / placement</dt><dd>{{ side.entry.parents.join(', ') || 'Unavailable' }}</dd>
            @if (side.entry.shortcut) {
              <dt>Shortcut target identity (not the item being resolved)</dt><dd>{{ shortcutDetail(side.entry, 'targetId') }}</dd>
              <dt>Shortcut target type</dt><dd>{{ shortcutDetail(side.entry, 'targetMimeType') }}</dd>
            }
          </dl>
        </section>
      }
    </div>
    @if (review().kind === 'namespace') { <p>Only name and placement are being resolved. Contents remain unchanged.</p> }
    @if (restored(); as entry) {
      <p>Restoration already started · {{ entry.name }} · replacement Drive identity: {{ entry.id }} · metadata version: {{ entry.version ?? 'Unavailable' }}.</p>
    }
    <p>Saved metadata only · no content preview. Shortcut choices affect the shortcut, never its target or target contents.</p>`,
  styles: [`:host { display:block; min-width:0; overflow-wrap:anywhere; } .version-comparison { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:16px; } section { min-width:0; } dt { font-weight:600; } dd { margin:4px 0 12px; white-space:pre-wrap; user-select:text; } @media(max-width:520px) { .version-comparison { grid-template-columns:minmax(0,1fr); } }`],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
class TypedConflictMetadataComponent {
  readonly review = input.required<TypedConflictReview>();
  readonly sides = computed(() => {
    const review = this.review();
    return review.kind === 'namespace'
      ? [{ label: 'Local', entry: review.local, state: 'Requested name and placement' }, { label: 'Drive', entry: review.remote.entry, state: 'Current name and placement' }]
      : [{ label: 'Local', entry: review.review.local, state: review.review.local_deleted ? 'Deleted locally' : 'Surviving local edit' }, { label: 'Drive', entry: review.review.remote.file.entry, state: review.review.remote.trashed ? 'Deleted / trashed on Drive' : review.review.local_deleted ? 'Surviving Drive edit' : 'Present on Drive' }];
  });
  readonly restored = computed(() => { const review = this.review(); return review.kind === 'deletion' ? review.review.restored?.entry : null; });
  shortcutDetail(entry: ReviewedEntry, key: string): string { return String((entry.shortcut as Record<string, unknown>)[key] ?? 'Unavailable'); }
}

@Component({
  selector: 'sj-pending-work', standalone: true,
  imports: [DatePipe, FormsModule, MatButtonModule, MatCardModule, MatFormFieldModule, MatInputModule, MatProgressBarModule, MatRadioModule, MatDialogModule, ConflictMetadataComponent, TypedConflictMetadataComponent],
  templateUrl: './pending-work.component.html',
  styles: [`:host { display:block; min-width:0; } .pending-details-jump { display:none; } .typed-confirmation { box-sizing:border-box; width:calc(100vw - 24px); max-width:880px; max-height:85dvh; padding:24px; overflow:auto; overflow-wrap:anywhere; color:var(--mat-sys-on-surface); background:var(--mat-sys-surface-container-high); border:1px solid var(--mat-sys-outline); border-radius:20px; } .typed-confirmation::backdrop { background:rgb(0 0 0 / 45%); } .typed-confirmation-actions { display:flex; flex-wrap:wrap; gap:12px; margin-top:20px; } @media(max-width:849px) { .pending-details-jump { display:inline-flex; } }`],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class PendingWorkComponent {
  readonly identity = input.required<Identity>();
  readonly initialTarget = input<PendingTarget | null>(null);
  readonly navigationId = input<number | null>(null);
  readonly category = input<{ kind: 'upload' | 'conflict' | 'held'; count: number } | null>(null);
  private readonly categorySelection = signal<{ kind: 'upload' | 'conflict' | 'held'; count: number } | null>(null);
  private resolveCategoryPage = false;
  readonly openDestination = output<WorkspaceDestination>();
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
    this.busy.set(true); this.typedReview.set(null); this.conflictChoice.set(''); this.reviewExpired.set(false); this.error.set(null); this.message.set(null);
    const account = this.identity().id;
    try {
      const review = await window.syncjetty.reviewTypedConflict(account, item.target.id);
      if (!this.disposed && account === this.identity().id && this.target()?.id === item.target.id) this.typedReview.set(review);
    } catch (error) {
      if (!this.disposed && account === this.identity().id) {
        this.error.set(this.identity().email + ' · ' + item.path + ': Review unavailable; retained work remains protected. Refresh conflict review to try again. ' + String(error));
        requestAnimationFrame(() => { if (!this.disposed) this.host.nativeElement.querySelector<HTMLElement>('#pending-error')?.focus(); });
      }
    }
    finally { this.busy.set(false); }
  }
  showConflictConfirmation(): void {
    const review = this.typedReview();
    if (!review || !this.choices(review).includes(this.conflictChoice()) || this.busy() || this.stale() || this.missing()) return;
    this.conflictOrigin = document.activeElement as HTMLElement;
    this.host.nativeElement.querySelector<HTMLDialogElement>('#typed-conflict-dialog')?.showModal();
    this.host.nativeElement.querySelector<HTMLElement>('#cancel-typed-conflict')?.focus();
  }
  cancelConflict(): void {
    const dialog = this.host.nativeElement.querySelector<HTMLDialogElement>('#typed-conflict-dialog');
    if (!dialog?.open) return;
    dialog.close();
    if (this.conflictOrigin?.isConnected) this.conflictOrigin.focus();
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
      if (!this.disposed && this.identity().id === id) this.error.set(this.identity().email + ' · ' + item.path + ': Review expired or resolution failed. Refresh reviewed states and choose again. Acknowledged work remains retained; no automatic retry. ' + String(error));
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
  readonly contentReview = signal<ConflictReview | null>(null);
  readonly contentChoice = signal<ConflictChoice | null>(null);
  readonly reviewExpired = signal(false);
  readonly conflictLabels = conflictLabels;
  readonly conflictConsequences = conflictConsequences;
  private readonly dialog = inject(MatDialog);
  private contentDialog: MatDialogRef<ContentConfirmationComponent, boolean> | null = null;
  name = '';
  destination = '';
  private timer: ReturnType<typeof setTimeout> | undefined;
  private serial = 0;
  private disposed = false;
  private activeAccount = '';
  private activeTarget: PendingTarget | null = null;
  private activeNavigation: number | null = null;
  private activeCategory: { kind: 'upload' | 'conflict' | 'held'; count: number } | null = null;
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
      const category = this.category();
      if (id === this.activeAccount && target === this.activeTarget && navigation === this.activeNavigation && category === this.activeCategory) return;
      this.activeAccount = id; this.activeTarget = target; this.activeNavigation = navigation; this.activeCategory = category;
      untracked(() => {
        ++this.serial;
        this.page.set(null); this.selected.set(null); this.target.set(target);
        this.missing.set(false);
        this.stale.set(null); this.fetchedAt.set(null);
        this.offset.set(0); this.exceptionOffset.set(0); this.confirmation.set(null);
        this.typedReview.set(null); this.conflictChoice.set('');
        this.clearContentReview();
        this.name = ''; this.destination = ''; this.error.set(null); this.message.set(null);
        this.categorySelection.set(category);
        this.resolveCategoryPage = true;
        clearTimeout(this.timer);
        if (category?.count === 0) {
          const label = category.kind === 'upload' ? 'uploads waiting' : category.kind === 'conflict' ? 'conflicts' : 'held operations';
          this.message.set('No ' + label + ' reported for ' + this.identity().email + ' in the latest account status. No recovery was requested.');
          this.loading.set(false);
        } else {
          void this.refresh();
        }
      });
    });
    inject(DestroyRef).onDestroy(() => { this.disposed = true; ++this.serial; clearTimeout(this.timer); this.contentDialog?.close(false); });
  }

  key(target: PendingTarget): string { return target.kind + ':' + target.id; }
  has(item: PendingItem, action: string): boolean { return item.actions.includes(action); }

  title(item: PendingItem): string { return !item.entry && item.title === item.target.id ? 'Retained item' : item.title; }
  categoryLabel(item: PendingItem): string {
    return ({ upload: 'Upload', conflict: 'Conflict', namespace: 'Held operation', scope: 'Held discovery', name: 'Naming recovery', pin: 'Offline pin' } as Record<string, string>)[item.target.kind] ?? 'Pending work';
  }
  requested(item: PendingItem): string {
    const suffix = item.target.kind === 'namespace' ? item.requested.lastIndexOf('"; parents:') : -1;
    return suffix < 0 ? item.requested : item.requested.slice(0, suffix + 1);
  }
  retained(item: PendingItem): string {
    switch (item.target.kind) {
      case 'upload': return item.state === 'Completed' ? 'This upload completed · other work may still be pending' : 'Saved locally · not yet uploaded';
      case 'name': return 'Remote contents retained · naming repair required';
      case 'namespace': return 'Local rename, move or deletion intent retained until completion · not cache eviction';
      case 'scope': return 'Last-known metadata and local work retained · unavailable discovery is not deletion';
      case 'conflict': return 'Local work and any saved resolution remain protected until explicit resolution';
      default: return item.retained;
    }
  }
  actionNotice(notice: string): string { return notice.replace(/\s*\|\s*remote ID: [^|]+/g, ''); }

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
      const category = this.categorySelection();
      const resolveCategory = category !== null && this.resolveCategoryPage;
      if (category && resolveCategory) {
        this.resolveCategoryPage = false;
        const item = category.count === 0 ? undefined : page.rows.find(row => category.kind === 'held'
          ? ['namespace', 'scope', 'name'].includes(row.target.kind)
          : row.target.kind === category.kind && (category.kind !== 'upload' || row.state !== 'Completed'));
        this.target.set(item?.target ?? null); this.selected.set(item ?? null); this.missing.set(false);
        const label = category.kind === 'upload' ? 'uploads waiting' : category.kind === 'conflict' ? 'conflicts' : 'held operations';
        this.message.set(item ? null : category.count === 0
          ? 'No ' + label + ' reported in the latest account status. No recovery was requested.'
          : 'No ' + label + ' on this queue page. Use Next pending work to inspect another page when available. No recovery was requested.');
      }
      if (!resolveCategory && this.target()) {
        this.missing.set(page.selected === null);
        if (reviewed && this.typedReview() === reviewed && JSON.stringify(page.selected?.typed_review ?? null) !== JSON.stringify(reviewed)) {
          this.expireTypedReview('Review expired: pending identity or reviewed local/Drive states changed. Refresh conflict review and choose again.');
        }
        if (page.selected) this.selected.set(page.selected);
        const contentReviewed = this.contentReview();
        if (contentReviewed && JSON.stringify(page.selected?.conflict_review) !== JSON.stringify(contentReviewed)) this.expireContentReview();
      }
      this.reviewReady.emit(!resolveCategory && this.target() && !page.selected ? 'Requested pending review changed; refresh Pending work. No resolution was executed.' : null);
    } catch (error: unknown) {
      if (!this.disposed && serial === this.serial) {
        this.stale.set(String(error));
        this.reviewReady.emit('Pending review unavailable: ' + String(error) + '. Refresh connection and retry; no resolution was executed.');
        if (this.typedReview()) this.expireTypedReview('Review expired: connection unavailable. Refresh pending work, then refresh conflict review and choose again.');
        if (this.contentReview()) this.expireContentReview();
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
    this.categorySelection.set(null);
    this.target.set(item.target); this.selected.set(item); this.missing.set(false);
    this.exceptionOffset.set(0); this.confirmation.set(null); this.error.set(null); this.message.set(null);
    this.cancelConflict(); this.typedReview.set(null); this.conflictChoice.set('');
    this.clearContentReview();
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

  changePage(delta: number): void {
    if (this.categorySelection()) {
      this.resolveCategoryPage = true;
      this.target.set(null); this.selected.set(null); this.missing.set(false);
      this.cancelConflict(); this.typedReview.set(null); this.conflictChoice.set(''); this.clearContentReview();
      this.confirmation.set(null); this.exceptionOffset.set(0);
    }
    this.offset.set(Math.max(0, this.offset() + delta * 40)); void this.refresh();
  }
  exceptions(delta: number): void { this.exceptionOffset.set(Math.max(0, this.exceptionOffset() + delta * 40)); void this.refresh(); }

  private expireTypedReview(message: string): void {
    this.host.nativeElement.querySelector<HTMLDialogElement>('#typed-conflict-dialog')?.close();
    this.typedReview.set(null); this.conflictChoice.set(''); this.error.set(message);
    requestAnimationFrame(() => {
      if (!this.disposed) this.host.nativeElement.querySelector<HTMLElement>(this.stale() ? '#pending-stale-heading' : '#pending-error')?.focus();
    });
  }

  private clearContentReview(): void {
    this.contentDialog?.close(false); this.contentDialog = null;
    this.contentReview.set(null); this.contentChoice.set(null); this.reviewExpired.set(false);
  }

  private expireContentReview(): void {
    this.contentDialog?.close(false); this.contentDialog = null;
    this.contentReview.set(null); this.contentChoice.set(null); this.reviewExpired.set(true);
    requestAnimationFrame(() => { if (!this.disposed) this.host.nativeElement.querySelector<HTMLElement>('#content-review-expired')?.focus(); });
  }

  async reviewContent(item: PendingItem): Promise<void> {
    if (this.busy() || this.stale() || this.missing()) return;
    this.clearContentReview(); this.busy.set(true); this.error.set(null); this.message.set(null);
    const id = this.identity().id;
    try {
      const review = await window.syncjetty.reviewConflict(id, item.target.id);
      if (!this.disposed && this.identity().id === id && this.target()?.id === item.target.id) this.contentReview.set(review);
    } catch (error) {
      if (!this.disposed && this.identity().id === id) {
        this.error.set(this.identity().email + ' · ' + item.path + ': Could not review versions; pending contents remain retained. Refresh conflict versions to try again. ' + String(error));
        requestAnimationFrame(() => { if (!this.disposed) this.host.nativeElement.querySelector<HTMLElement>('#pending-error')?.focus(); });
      }
    } finally {
      if (!this.disposed && this.identity().id === id) { this.busy.set(false); await this.refresh(); }
    }
  }

  confirmContent(item: PendingItem): void {
    const review = this.contentReview(), choice = this.contentChoice();
    if (!review || !choice || this.contentDialog || this.busy() || this.stale() || this.missing() || this.reviewExpired() || !item.conflict_choices.includes(choice)) return;
    const origin = document.activeElement as HTMLElement | null;
    const context: ContentConfirmation = { identity: this.identity(), item, review, choice, consequence: conflictConsequences[choice] };
    const index = Math.max(0, (this.page()?.rows ?? []).findIndex(row => this.key(row.target) === this.key(item.target)));
    const ref = this.dialog.open(ContentConfirmationComponent, { data: context, autoFocus: 'first-tabbable', restoreFocus: false, maxWidth: 'min(94vw, 880px)', width: '880px' });
    this.contentDialog = ref;
    ref.afterClosed().subscribe(async accepted => {
      if (this.contentDialog === ref) this.contentDialog = null;
      if (!accepted || this.disposed || this.identity().id !== context.identity.id) {
        if (!this.disposed && !this.reviewExpired() && origin?.isConnected) requestAnimationFrame(() => origin.focus());
        return;
      }
      this.busy.set(true); this.error.set(null); this.message.set(null);
      try {
        const notice = await window.syncjetty.resolveConflict(context.identity.id, item.target.id, review, choice);
        if (this.disposed || this.identity().id !== context.identity.id) return;
        this.clearContentReview(); this.message.set(notice || 'Conflict resolution completed by the engine. Inspect the refreshed queue.');
        await this.refresh();
        requestAnimationFrame(() => {
          if (this.disposed || this.identity().id !== context.identity.id) return;
          const rows = this.host.nativeElement.querySelectorAll<HTMLButtonElement>('[data-pending-row]');
          const survives = this.page()?.rows.some(row => this.key(row.target) === this.key(item.target));
          (rows[Math.min(index + (survives ? 1 : 0), rows.length - 1)] ?? this.host.nativeElement.querySelector<HTMLElement>('#pending-empty-heading'))?.focus();
        });
      } catch (error) {
        if (!this.disposed && this.identity().id === context.identity.id) {
          if (/changed|stale|expired|refreshed/i.test(String(error))) this.expireContentReview();
          else this.clearContentReview();
          this.error.set('Resolution failed; pending work and protected versions remain retained. ' + this.identity().email + ' · ' + item.path + ': Refresh versions and make a new explicit choice; no automatic retry. ' + String(error));
          if (!this.reviewExpired()) requestAnimationFrame(() => { if (!this.disposed) this.host.nativeElement.querySelector<HTMLElement>('#pending-error')?.focus(); });
        }
      } finally {
        if (!this.disposed && this.identity().id === context.identity.id) { this.busy.set(false); await this.refresh(); }
      }
    });
  }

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
      this.message.set(operation !== 'retry' && notice ? this.actionNotice(notice) : 'Request accepted for ' + this.identity().email + ' · ' + this.title(item) + '. Check the current state below; completion is not yet confirmed.');
    } catch (error: unknown) {
      if (!this.disposed && this.identity().id === id) this.error.set('Recovery failed for ' + this.identity().email + ' · ' + item.path + '; retained work has not been discarded. Retry the supported action after correcting the cause. ' + String(error));
    } finally {
      if (!this.disposed && this.identity().id === id) {
        this.busy.set(false); await this.refresh();
        if (!completed) requestAnimationFrame(() => {
          if (!this.disposed && this.identity().id === id && (document.activeElement === origin || document.activeElement === document.body)) this.host.nativeElement.querySelector<HTMLElement>('#pending-error')?.focus();
        });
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
