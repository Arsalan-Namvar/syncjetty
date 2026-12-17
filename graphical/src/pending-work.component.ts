import { ChangeDetectionStrategy, Component, DestroyRef, ElementRef, computed, effect, inject, input, output, signal, untracked } from '@angular/core';
import { DatePipe } from '@angular/common';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { Identity, PendingItem, PendingPage, PendingTarget, WorkspaceDestination, workspaceError } from './bridge';
import { PendingViews } from './pending-views';

@Component({
  selector: 'sj-pending-work', standalone: true,
  imports: [DatePipe, MatButtonModule, MatCardModule, MatProgressBarModule],
  templateUrl: './pending-work.component.html',
  styles: [':host { display:block; min-width:0; } .pending-details-jump { display:none; } @media(max-width:849px) { .pending-details-jump { display:inline-flex; } }'],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class PendingWorkComponent {
  readonly identity = input.required<Identity>();
  readonly initialTarget = input<PendingTarget | null>(null);
  readonly navigationId = input<number | null>(null);
  readonly category = input<{ kind: 'upload' | 'conflict' | 'held'; count: number } | null>(null);
  readonly openDestination = output<WorkspaceDestination>();
  readonly reviewReady = output<string | null>();
  readonly page = signal<PendingPage | null>(null);
  readonly selected = signal<PendingItem | null>(null);
  readonly selectedItems = computed(() => { const item = this.selected(); return item ? [item] : []; });
  readonly target = signal<PendingTarget | null>(null);
  readonly loading = signal(false);
  readonly transitioning = this.loading;
  readonly stale = signal<string | null>(null);
  readonly fetchedAt = signal<Date | null>(null);
  readonly detailFetchedAt = signal<Date | null>(null);
  private readonly saved = inject(PendingViews);
  readonly message = signal<string | null>(null);
  readonly missing = signal(false);
  readonly offset = signal(0);
  readonly exceptionOffset = signal(0);
  private readonly disclosures = signal<ReadonlySet<string>>(new Set());
  private readonly categorySelection = signal<{ kind: 'upload' | 'conflict' | 'held'; count: number } | null>(null);
  private readonly host = inject<ElementRef<HTMLElement>>(ElementRef);
  private timer: number | undefined;
  private serial = 0;
  private context = 0;
  private disposed = false;

  constructor() {
    effect(() => {
      const id = this.identity().id;
      const target = this.initialTarget();
      const navigation = this.navigationId();
      const category = this.category();
      untracked(() => {
        void id; void navigation;
        ++this.context; ++this.serial;
        clearTimeout(this.timer);
        const retained = this.saved.read(id, target);
        this.page.set(retained?.page ?? null);
        const selected = target && retained ? (retained.page.selected && this.key(retained.page.selected.target) === this.key(target) ? retained.page.selected : null)
          ?? retained.page.rows.find(row => this.key(row.target) === this.key(target)) ?? null
          : category && retained ? retained.page.rows.find(row => category.kind === 'held'
            ? ['namespace', 'scope', 'name'].includes(row.target.kind)
            : row.target.kind === category.kind && (category.kind !== 'upload' || row.state !== 'Completed')) ?? null : null;
        this.target.set(target ?? selected?.target ?? null);
        this.selected.set(selected); this.detailFetchedAt.set(selected ? retained!.readAt : null);
        this.disclosures.set(new Set()); this.missing.set(false);
        this.stale.set(retained ? 'Saved view is stale while refreshing. Current account state is unknown; inspection applies no recovery.' : null);
        this.fetchedAt.set(retained?.readAt ?? null); this.message.set(null);
        this.offset.set(retained?.page.offset ?? 0); this.exceptionOffset.set(selected && selected === retained?.page.selected ? retained.exceptionOffset : 0); this.categorySelection.set(category);
        if (target) {
          this.message.set(selected ? null : 'Requested detail has not been read for this account. Retained queue summary is shown while the connection is refreshed; no recovery was requested.');
        }
        this.reviewReady.emit(null);
        void this.refresh();
      });
    });
    inject(DestroyRef).onDestroy(() => { this.disposed = true; ++this.serial; clearTimeout(this.timer); });
  }

  private current(context: number): boolean { return !this.disposed && context === this.context; }
  private scheduleRefresh(): void {
    clearTimeout(this.timer);
    this.timer = window.setTimeout(() => { void this.refresh(); }, 15000);
  }
  key(target: PendingTarget): string { return target.kind + ':' + target.id; }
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
  disclosureOpen(name: string): boolean {
    const target = this.target();
    return !!target && this.disclosures().has(this.key(target) + '/' + name);
  }
  toggleDisclosure(name: string, event: Event): void {
    const target = this.target();
    if (!target) return;
    const key = this.key(target) + '/' + name;
    const open = (event.target as HTMLDetailsElement).open;
    if (this.disclosures().has(key) === open) return;
    const disclosures = new Set(this.disclosures());
    if (open) disclosures.add(key); else disclosures.delete(key);
    this.disclosures.set(disclosures);
  }
  readDetails(): void {
    const heading = this.host.nativeElement.querySelector<HTMLElement>('#pending-detail-heading');
    heading?.focus(); heading?.scrollIntoView({ block: 'start' });
  }
  async refresh(offset = this.offset(), exceptionOffset = this.exceptionOffset()): Promise<void> {
    clearTimeout(this.timer);
    const serial = ++this.serial;
    const context = this.context;
    let target = this.target();
    const pageTargetKey = target && this.key(target);
    const onPage = pageTargetKey && this.page()?.rows.some(row => this.key(row.target) === pageTargetKey);
    const detailTarget = target && (!onPage || offset !== this.offset() || exceptionOffset > 0) ? target : null;
    let requestedTarget = detailTarget;
    this.loading.set(true);
    try {
      let page = await window.syncjetty.pending(this.identity().id, offset, detailTarget, exceptionOffset);
      if (!this.current(context) || serial !== this.serial) return;
      // A user may inspect another retained row while this request is in flight.
      target = this.target();
      const category = this.categorySelection();
      const selectedTargetKey = target && this.key(target);
      let selected = selectedTargetKey ? page.rows.find(row => this.key(row.target) === selectedTargetKey) ?? null : null;
      if (target && !category && !selected && (!requestedTarget || this.key(requestedTarget) !== this.key(target))) {
        requestedTarget = target;
        exceptionOffset = 0;
        page = await window.syncjetty.pending(this.identity().id, page.offset, target, exceptionOffset);
        if (!this.current(context) || serial !== this.serial) return;
        target = this.target();
        const refreshedTargetKey = target && this.key(target);
        selected = refreshedTargetKey ? page.rows.find(row => this.key(row.target) === refreshedTargetKey) ?? null : null;
      }
      if (target && page.selected && this.key(page.selected.target) === this.key(target)
        && (!selected || requestedTarget && this.key(requestedTarget) === this.key(target))) selected = page.selected;
      const selectedExceptionOffset = selected && selected === page.selected ? exceptionOffset : 0;
      if (selected) {
        const lastOffset = Math.floor(Math.max(0, selected.exception_count - 1) / 40) * 40;
        if (selectedExceptionOffset > lastOffset) { await this.refresh(page.offset, lastOffset); return; }
      }
      const readAt = new Date();
      const missing = !!target && !selected && !!requestedTarget && this.key(requestedTarget) === this.key(target);
      this.saved.save(page, readAt, !category && missing, exceptionOffset);
      this.page.set(page); this.offset.set(page.offset); this.exceptionOffset.set(selectedExceptionOffset);
      this.stale.set(null); this.fetchedAt.set(readAt); this.message.set(null);
      if (category) {
        const item = page.rows.find(row => category.kind === 'held'
          ? ['namespace', 'scope', 'name'].includes(row.target.kind)
          : row.target.kind === category.kind && (category.kind !== 'upload' || row.state !== 'Completed'));
        this.target.set(item?.target ?? null); this.selected.set(item ?? null); this.missing.set(false);
        this.detailFetchedAt.set(item ? readAt : null);
        const label = category.kind === 'upload' ? 'uploads waiting' : category.kind === 'conflict' ? 'conflicts' : 'held operations';
        this.message.set(item ? null : 'No ' + label + ' on this queue page. Use Next pending work to inspect another page when available. No recovery was requested.');
      } else if (target) {
        this.missing.set(missing);
        if (selected) { this.selected.set(selected); this.detailFetchedAt.set(readAt); }
      }
      this.reviewReady.emit(null);
    } catch (error: unknown) {
      if (this.current(context) && serial === this.serial) {
        this.stale.set(workspaceError(error));
        this.reviewReady.emit(this.selected() ? null : 'Pending inspection unavailable: ' + workspaceError(error) + ' Retained work is unchanged.');
      }
    } finally {
      if (this.current(context) && serial === this.serial) { this.loading.set(false); this.scheduleRefresh(); }
    }
  }
  inspectException(target: PendingTarget): void {
    if (this.loading()) return;
    this.categorySelection.set(null); this.target.set(target); this.exceptionOffset.set(0);
    this.disclosures.set(new Set());
    void this.refresh(this.offset(), 0);
  }
  select(item: PendingItem): void {
    // Selection is local inspection even while an IPC refresh is outstanding.
    this.categorySelection.set(null);
    if (this.target() && this.key(this.target()!) === this.key(item.target)) return;
    this.target.set(item.target); this.selected.set(item); this.missing.set(false);
    this.detailFetchedAt.set(this.fetchedAt());
    this.exceptionOffset.set(0); this.message.set(null); this.scheduleRefresh();
  }
  keyboard(event: KeyboardEvent, index: number): void {
    const rows = this.page()?.rows ?? [];
    const next = event.key === 'ArrowDown' ? Math.min(rows.length - 1, index + 1)
      : event.key === 'ArrowUp' ? Math.max(0, index - 1) : event.key === 'Home' ? 0 : event.key === 'End' ? rows.length - 1 : -1;
    if (next < 0 || !rows[next]) return;
    event.preventDefault(); this.select(rows[next]);
    (event.currentTarget as HTMLElement).parentElement?.querySelectorAll<HTMLButtonElement>('[data-pending-row]')[next]?.focus();
  }
  changePage(delta: number): void {
    if (this.loading()) return;
    const lastOffset = Math.floor(Math.max(0, (this.page()?.total ?? 0) - 1) / 40) * 40;
    const offset = Math.max(0, Math.min(lastOffset, this.offset() + delta * 40));
    if (offset === this.offset()) return;
    const category = this.categorySelection();
    if (category) { this.target.set(null); this.selected.set(null); this.missing.set(false); this.exceptionOffset.set(0); }
    const retained = this.saved.readPage(this.identity().id, offset);
    if (retained) {
      this.page.set(retained.page); this.offset.set(offset); this.fetchedAt.set(retained.readAt);
      this.stale.set('Saved view is stale while refreshing. Current account state is unknown; inspection applies no recovery.');
      if (category) {
        const selected = retained.page.rows.find(row => category.kind === 'held'
          ? ['namespace', 'scope', 'name'].includes(row.target.kind)
          : row.target.kind === category.kind && (category.kind !== 'upload' || row.state !== 'Completed'));
        this.target.set(selected?.target ?? null); this.selected.set(selected ?? null);
        this.detailFetchedAt.set(selected ? retained.readAt : null);
      }
    }
    void this.refresh(offset);
  }
  exceptions(delta: number): void {
    const item = this.selected();
    if (!item || this.loading()) return;
    const lastOffset = Math.floor(Math.max(0, item.exception_page.total - 1) / 40) * 40;
    const offset = Math.max(0, Math.min(lastOffset, item.exception_page.offset + delta * 40));
    if (offset !== this.exceptionOffset()) void this.refresh(this.offset(), offset);
  }
}
