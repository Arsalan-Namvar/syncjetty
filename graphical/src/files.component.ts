import { DatePipe } from '@angular/common';
import { afterNextRender, ChangeDetectionStrategy, Component, computed, DestroyRef, effect, ElementRef, inject, Injector, input, output, signal, viewChild } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { MatFormFieldModule } from '@angular/material/form-field';
import { MatInputModule } from '@angular/material/input';
import { MatSelectModule } from '@angular/material/select';
import { FileItem, FileOperation, Files, HealthAccount, WorkspaceDestination, SearchItem, SearchPage } from './bridge';

@Component({
  selector: 'sj-files', standalone: true,
  imports: [DatePipe, MatButtonModule, MatCardModule, MatProgressBarModule, MatFormFieldModule, MatInputModule, MatSelectModule],
  templateUrl: './files.component.html', styleUrl: './files.component.scss',
  styles: ['summary { min-height: 40px; display: list-item; align-content: center; cursor: pointer; } summary:focus-visible, h3:focus { outline: 3px solid var(--sj-focus); outline-offset: 3px; border-radius: .25rem; }'],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class FilesComponent {
  readonly account = input.required<HealthAccount>();
  readonly openDestination = output<WorkspaceDestination>();
  readonly inventory = signal<Files | null>(null);
  readonly stack = signal<string[]>([]);
  readonly offset = signal(0);
  readonly selectedId = signal<string | null>(null);
  readonly selected = computed(() => this.inventory()?.entries.find(item => item.entry.id === this.selectedId()) ?? null);
  readonly detailHeading = viewChild<ElementRef<HTMLHeadingElement>>('detailHeading');
  readonly folderHeading = viewChild<ElementRef<HTMLHeadingElement>>('folderHeading');
  readonly actionError = signal<string | null>(null);
  readonly error = signal<string | null>(null);
  readonly message = signal<string | null>(null);
  readonly busy = signal(false);
  readonly actionBusy = signal(false);
  readonly exceptions = signal<{ entry_id: string; reason: string }[]>([]);
  readonly exceptionOffset = signal(0);
  readonly exceptionCount = signal(0);
  readonly exceptionError = signal<string | null>(null);
  readonly exceptionsBusy = signal(false);
  private exceptionGeneration = 0;
  readonly query = signal('');
  readonly searchScope = signal<'current' | 'all'>('current');
  readonly activeQuery = signal<string | null>(null);
  readonly searchResults = signal<SearchPage | null>(null);
  readonly selectedSearchKey = signal<string | null>(null);
  readonly selectedSearch = computed(() => this.searchResults()?.entries.find(item => this.searchKey(item) === this.selectedSearchKey()) ?? null);
  readonly searchNotice = computed(() => {
    const item = this.selectedSearch();
    const notice = this.searchResults()?.notice;
    if (!item || !notice) return null;
    const identity = `for ${item.entry_id} in account ${item.account_id}`;
    return notice.endsWith(identity) || notice.includes(identity + ':') ? notice : null;
  });
  readonly searchDetailHeading = viewChild<ElementRef<HTMLHeadingElement>>('searchDetailHeading');
  readonly stateLabel = computed(() => {
    const files = this.inventory();
    if (this.busy()) return files ? 'Refreshing inventory — last-known items remain visible.' : 'Loading folder metadata…';
    if (!files) return 'Inventory unknown — discovery has not completed.';
    if (typeof files.state !== 'string') return 'Discovery failed: ' + files.state.Failed + '. Last-known items retained; absence is not deletion.';
    if (files.state === 'Loading') return 'Loading inventory — previous items remain visible.';
    if (files.state === 'NotStarted') return 'Inventory unknown — not yet discovered. Use Refresh folder.';
    if (files.state === 'Partial' || files.incomplete || files.replay_pending || files.has_provider_page) return 'Partial discovery — more items may exist. Unavailable items are not deleted.';
    return files.total_discovered === 0 ? 'Empty folder — complete discovered listing.' : 'Discovered listing complete; metadata can change on Drive.';
  });
  private readonly destroyRef = inject(DestroyRef);
  private readonly injector = inject(Injector);
  private timer: number | undefined;
  private generation = 0;
  private disposed = false;
  private currentAccount = '';

  constructor() {
    effect(() => {
      const account = this.account();
      if (account.identity.id === this.currentAccount) return;
      this.currentAccount = account.identity.id;
      this.generation++;
      this.stack.set([account.identity.root_id]); this.offset.set(0); this.selectedId.set(null);
      this.inventory.set(null); this.error.set(null); this.message.set(null);
      this.actionError.set(null); this.resetExceptions();
      this.query.set(''); this.searchScope.set('current'); this.activeQuery.set(null);
      this.searchResults.set(null); this.selectedSearchKey.set(null);
      void this.load(false);
    });
    this.destroyRef.onDestroy(() => { this.disposed = true; this.generation++; clearTimeout(this.timer); });
  }

  async load(browse = false, more = false): Promise<void> {
    if (this.activeQuery() !== null) { await this.loadSearch(); return; }
    const generation = ++this.generation;
    const accountId = this.account().identity.id;
    const folderId = this.stack().at(-1) ?? this.account().identity.root_id;
    clearTimeout(this.timer); this.busy.set(true);
    try {
      const files = await window.syncjetty.files(accountId, folderId, this.offset(), browse, more);
      if (this.disposed || generation !== this.generation) return;
      this.offset.set(files.offset);
      this.inventory.set(files); this.error.set(null);
      // A removed row does not silently select a different item.
      if (this.selectedId() && !files.entries.some(item => item.entry.id === this.selectedId())) this.selectedId.set(null);
      if (this.selected()?.pin?.exception_count) void this.loadExceptions();
      else this.resetExceptions();
    } catch (error: unknown) {
      if (!this.disposed && generation === this.generation) this.error.set(String(error instanceof Error ? error.message : error));
    } finally {
      if (!this.disposed && generation === this.generation) {
        this.busy.set(false);
        this.timer = window.setTimeout(() => { void this.load(false); }, this.inventory()?.state === 'Loading' || this.inventory()?.notice?.includes(' pending for ') ? 300 : 2000);
      }
    }
  }
  searchKey(item: SearchItem): string { return JSON.stringify([item.account_id, item.entry_id]); }
  discoveryLabel(state: Files['state']): string { return typeof state === 'string' ? state : 'Failed: ' + state.Failed; }
  metadataAge(timestamp: number): string {
    const minutes = Math.max(0, Math.floor((Date.now() / 1000 - timestamp) / 60));
    return minutes === 0 ? 'less than a minute ago' : minutes < 60 ? `${minutes} min ago` : minutes < 1440 ? `${Math.floor(minutes / 60)} h ago` : `${Math.floor(minutes / 1440)} d ago`;
  }
  fileType(item: FileItem): string {
    if (this.folder(item)) return 'Folder';
    if (item.entry.shortcut) return 'Shortcut';
    if (this.native(item)) return 'Google browser document';
    return item.entry.mime_type === 'application/octet-stream' ? 'File' : item.entry.mime_type;
  }
  submitSearch(event?: Event): void {
    event?.preventDefault();
    this.activeQuery.set(this.query().trim()); this.offset.set(0);
    this.searchResults.set(null); this.selectedSearchKey.set(null);
    this.error.set(null); this.message.set(null); this.actionError.set(null);
    void this.loadSearch();
  }
  changeSearchScope(scope: 'current' | 'all'): void {
    this.searchScope.set(scope);
    if (this.activeQuery() !== null) this.submitSearch();
  }
  closeSearch(): void {
    this.activeQuery.set(null); this.searchResults.set(null); this.selectedSearchKey.set(null);
    this.offset.set(0); this.error.set(null); this.message.set(null); this.actionError.set(null);
    void this.load(false);
  }
  private async loadSearch(): Promise<void> {
    const generation = ++this.generation;
    clearTimeout(this.timer); this.busy.set(true);
    try {
      const results = await window.syncjetty.search(this.searchScope() === 'all' ? null : this.account().identity.id, this.activeQuery() ?? '', this.offset());
      if (this.disposed || generation !== this.generation) return;
      this.searchResults.set(results); this.offset.set(results.offset); this.error.set(null);
      if (this.selectedSearchKey() && !results.entries.some(item => this.searchKey(item) === this.selectedSearchKey())) this.selectedSearchKey.set(null);
    } catch (error: unknown) {
      if (!this.disposed && generation === this.generation) this.error.set(String(error instanceof Error ? error.message : error));
    } finally {
      if (!this.disposed && generation === this.generation) {
        this.busy.set(false);
        this.timer = window.setTimeout(() => { void this.loadSearch(); }, 2000);
      }
    }
  }
  searchPage(delta: number): void {
    this.offset.update(offset => Math.max(0, offset + delta * 50));
    this.selectedSearchKey.set(null); this.message.set(null); this.actionError.set(null);
    void this.loadSearch();
  }
  selectSearch(item: SearchItem): void {
    this.selectedSearchKey.set(this.searchKey(item)); this.message.set(null); this.actionError.set(null);
  }
  readSearchDetail(): void {
    this.searchDetailHeading()?.nativeElement.focus(); this.searchDetailHeading()?.nativeElement.scrollIntoView({ block: 'nearest' });
  }
  scope(folderId: string): void {
    this.stack.set([folderId]); this.offset.set(0); this.selectedId.set(null); this.inventory.set(null); this.message.set(null); this.actionError.set(null);
    this.focusFolder();
    void this.load(true);
  }
  enter(item: FileItem): void {
    this.stack.update(stack => [...stack, item.entry.id]); this.offset.set(0); this.selectedId.set(null); this.inventory.set(null); this.message.set(null); this.actionError.set(null);
    this.focusFolder();
    void this.load(true);
  }
  back(): void {
    this.stack.update(stack => stack.slice(0, -1)); this.offset.set(0); this.selectedId.set(null); this.inventory.set(null); this.message.set(null); this.actionError.set(null);
    this.focusFolder();
    void this.load(false);
  }
  private focusFolder(): void {
    const accountId = this.account().identity.id;
    const folderId = this.stack().at(-1);
    const trigger = document.activeElement;
    afterNextRender(() => {
      if (this.disposed || accountId !== this.account().identity.id || folderId !== this.stack().at(-1)) return;
      // Navigation owns this focus handoff, not subsequent inventory refreshes.
      if (document.activeElement !== trigger && document.activeElement !== document.body) return;
      this.folderHeading()?.nativeElement.focus();
      this.folderHeading()?.nativeElement.scrollIntoView({ block: 'nearest' });
    }, { injector: this.injector });
  }
  page(delta: number): void { this.offset.update(offset => Math.max(0, offset + delta * 50)); this.selectedId.set(null); void this.load(false); }
  select(item: FileItem): void {
    this.selectedId.set(item.entry.id); this.message.set(null); this.actionError.set(null);
    this.resetExceptions();
    if (item.pin?.exception_count) void this.loadExceptions();
  }
  private resetExceptions(): void {
    this.exceptionGeneration++; this.exceptions.set([]); this.exceptionOffset.set(0);
    this.exceptionCount.set(0); this.exceptionError.set(null); this.exceptionsBusy.set(false);
  }
  async loadExceptions(delta = 0): Promise<void> {
    const item = this.selected();
    if (!item?.pin?.exception_count) { this.resetExceptions(); return; }
    const generation = ++this.exceptionGeneration;
    const accountId = this.account().identity.id;
    const offset = Math.max(0, this.exceptionOffset() + delta * 40);
    this.exceptionsBusy.set(true);
    try {
      const result = await window.syncjetty.pending(accountId, 0, { kind: 'pin', id: item.entry.id }, offset);
      if (this.disposed || generation !== this.exceptionGeneration || accountId !== this.account().identity.id || item.entry.id !== this.selectedId()) return;
      const selected = result.selected;
      const count = selected?.exception_count ?? 0;
      if (offset > 0 && offset >= count) { this.exceptionOffset.set(0); void this.loadExceptions(); return; }
      this.exceptions.set(selected?.exceptions ?? []); this.exceptionCount.set(count);
      this.exceptionOffset.set(offset); this.exceptionError.set(null);
    } catch (error: unknown) {
      if (generation === this.exceptionGeneration) this.exceptionError.set(String(error instanceof Error ? error.message : error));
    } finally {
      if (generation === this.exceptionGeneration) this.exceptionsBusy.set(false);
    }
  }
  readDetail(): void { this.detailHeading()?.nativeElement.focus(); this.detailHeading()?.nativeElement.scrollIntoView({ block: 'nearest' }); }
  folder(item: FileItem): boolean { return item.entry.mime_type === 'application/vnd.google-apps.folder'; }
  native(item: FileItem): boolean { return ['document', 'spreadsheet', 'presentation'].some(kind => item.entry.mime_type === 'application/vnd.google-apps.' + kind); }
  pinnable(item: FileItem): boolean { return !item.entry.mime_type.startsWith('application/vnd.google-apps.') || this.folder(item) || !!item.entry.shortcut; }
  async action(operation: FileOperation): Promise<void> {
    const result = this.activeQuery() !== null ? this.selectedSearch() : null;
    const item = this.activeQuery() === null ? this.selected() : null;
    if ((!item && !result) || this.actionBusy()) return;
    const accountId = result?.account_id ?? this.account().identity.id;
    const entryId = result?.entry_id ?? item!.entry.id;
    const generation = this.generation;
    clearTimeout(this.timer);
    this.actionBusy.set(true); this.message.set(null); this.actionError.set(null);
    try {
      const notice = await window.syncjetty.fileAction(accountId, entryId, operation);
      if (!this.disposed && generation === this.generation && (result ? this.selectedSearchKey() === this.searchKey(result) : this.activeQuery() === null && this.selectedId() === entryId)) this.message.set(notice ?? 'Request accepted; check current item status.');
    } catch (error: unknown) {
      if (!this.disposed && generation === this.generation && (result ? this.selectedSearchKey() === this.searchKey(result) : this.activeQuery() === null && this.selectedId() === entryId)) this.actionError.set(`${result?.account_email ?? this.account().identity.email} · ${result?.name ?? item!.entry.name}: ${String(error instanceof Error ? error.message : error)}. Retry the action or refresh this item.`);
    } finally {
      this.actionBusy.set(false);
      if (!this.disposed) await this.load(false);
    }
  }
}
