import { ChangeDetectionStrategy, Component, DestroyRef, ElementRef, computed, effect, inject, input, output, signal, untracked } from '@angular/core';
import { DatePipe } from '@angular/common';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { Identity, PendingItem, PendingPage, PendingTarget, WorkspaceDestination } from './bridge';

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
  readonly message = signal<string | null>(null);
  readonly missing = signal(false);
  readonly offset = signal(0);
  readonly exceptionOffset = signal(0);
  private readonly disclosures = signal<ReadonlySet<string>>(new Set());
  private readonly categorySelection = signal<{ kind: 'upload' | 'conflict' | 'held'; count: number } | null>(null);
  private readonly host = inject<ElementRef<HTMLElement>>(ElementRef);
  private readonly identityId = computed(() => this.identity().id);
  private timer: number | undefined;
  private serial = 0;
  private context = 0;
  private disposed = false;

  constructor() {
    effect(() => {
      const id = this.identityId();
      const target = this.initialTarget();
      const navigation = this.navigationId();
      const category = this.category();
      untracked(() => {
        void id; void navigation;
        ++this.context; ++this.serial;
        clearTimeout(this.timer);
        this.page.set(null); this.selected.set(null); this.target.set(target);
        this.disclosures.set(new Set()); this.missing.set(false);
        this.stale.set(null); this.fetchedAt.set(null); this.message.set(null);
        this.offset.set(0); this.exceptionOffset.set(0); this.categorySelection.set(category);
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
    const target = this.target();
    const onPage = target && this.page()?.rows.some(row => this.key(row.target) === this.key(target));
    const detailTarget = target && (!onPage || offset !== this.offset() || exceptionOffset > 0) ? target : null;
    this.loading.set(true);
    try {
      let page = await window.syncjetty.pending(this.identity().id, offset, detailTarget, exceptionOffset);
      if (!this.current(context) || serial !== this.serial) return;
      const category = this.categorySelection();
      let selected = target ? page.rows.find(row => this.key(row.target) === this.key(target)) ?? null : null;
      if (target && !category && !detailTarget && !selected) {
        page = await window.syncjetty.pending(this.identity().id, page.offset, target, exceptionOffset);
        if (!this.current(context) || serial !== this.serial) return;
      }
      if (target && (detailTarget || !selected)) selected = page.selected;
      if (selected) {
        const lastOffset = Math.floor(Math.max(0, selected.exception_count - 1) / 40) * 40;
        if (exceptionOffset > lastOffset) { await this.refresh(page.offset, lastOffset); return; }
      }
      this.page.set(page); this.offset.set(page.offset); this.exceptionOffset.set(exceptionOffset);
      this.stale.set(null); this.fetchedAt.set(new Date());
      if (category && !target) {
        const item = page.rows.find(row => category.kind === 'held'
          ? ['namespace', 'scope', 'name'].includes(row.target.kind)
          : row.target.kind === category.kind && (category.kind !== 'upload' || row.state !== 'Completed'));
        this.target.set(item?.target ?? null); this.selected.set(item ?? null); this.missing.set(false);
        const label = category.kind === 'upload' ? 'uploads waiting' : category.kind === 'conflict' ? 'conflicts' : 'held operations';
        this.message.set(item ? null : 'No ' + label + ' on this queue page. Use Next pending work to inspect another page when available. No recovery was requested.');
      } else if (target) {
        this.missing.set(selected === null);
        if (selected) this.selected.set(selected);
      }
      this.reviewReady.emit(target && !selected ? 'Requested pending item changed; refresh Pending work. Settings are read-only.' : null);
    } catch (error: unknown) {
      if (this.current(context) && serial === this.serial) {
        this.stale.set(String(error));
        this.reviewReady.emit('Pending inspection unavailable: ' + String(error) + '. Retained work is unchanged.');
      }
    } finally {
      if (this.current(context) && serial === this.serial) { this.loading.set(false); this.scheduleRefresh(); }
    }
  }
  select(item: PendingItem): void {
    if (this.loading()) return;
    this.categorySelection.set(null);
    if (this.target() && this.key(this.target()!) === this.key(item.target)) return;
    this.target.set(item.target); this.selected.set(item); this.missing.set(false);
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
    if (this.categorySelection()) { this.target.set(null); this.selected.set(null); this.missing.set(false); this.exceptionOffset.set(0); }
    void this.refresh(offset);
  }
  exceptions(delta: number): void {
    const item = this.selected();
    if (!item || this.loading()) return;
    const lastOffset = Math.floor(Math.max(0, item.exception_count - 1) / 40) * 40;
    const offset = Math.max(0, Math.min(lastOffset, this.exceptionOffset() + delta * 40));
    if (offset !== this.exceptionOffset()) void this.refresh(this.offset(), offset);
  }
}
