import { afterNextRender, ChangeDetectionStrategy, Component, effect, ElementRef, inject, Injector, input, output, signal, viewChild } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatFormFieldModule } from '@angular/material/form-field';
import { MatInputModule } from '@angular/material/input';
import { MatSelectModule } from '@angular/material/select';
import { HealthAccount } from './bridge';

@Component({
  selector: 'sj-account-cache',
  standalone: true,
  imports: [MatButtonModule, MatCardModule, MatFormFieldModule, MatInputModule, MatSelectModule],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <mat-card appearance="outlined" class="cache-card"><mat-card-content>
      <h2>Cache and protected storage</h2>
      <p>For {{ account().identity.email }} · ID: {{ account().identity.id }}</p>
      <dl class="cache-usage" aria-label="Account cache usage">
        <div><dt>Evictable budget</dt><dd data-cache-budget>{{ bytes(account().cache_storage.budget_bytes) }}</dd></div>
        <div><dt>Evictable local copies</dt><dd data-cache-evictable>{{ bytes(account().cache_storage.evictable_bytes) }}</dd></div>
        <div><dt>Protected contents · outside budget</dt><dd data-cache-protected>{{ bytes(account().cache_storage.protected_bytes) }}</dd></div>
        <div><dt>Reclaimable now · estimate</dt><dd data-cache-reclaimable>{{ bytes(account().cache_storage.reclaimable_bytes) }}</dd></div>
        <div><dt>Retained in use · within evictable copies</dt><dd data-cache-in-use>{{ bytes(account().cache_storage.retained_in_use_bytes) }}</dd></div>
      </dl>
      <p>Pinned contents, pending uploads, and conflicts are protected outside the evictable budget. This is not a limit on all local disk use. Reclaimable and retained-in-use bytes are parts of evictable copies, not additional usage.</p>
      <form class="cache-budget-form" (submit)="save($event)" [attr.aria-busy]="busy()">
        <mat-form-field appearance="outline">
          <mat-label>Evictable cache budget</mat-label>
          <input matInput type="text" inputmode="numeric" autocomplete="off" [value]="budget()" (input)="edit($event)" aria-describedby="cache-budget-help cache-budget-error" [attr.aria-invalid]="inputError() ? 'true' : null">
        </mat-form-field>
        <mat-form-field appearance="outline">
          <mat-label>Cache budget unit</mat-label>
          <mat-select [value]="unit()" (selectionChange)="unit.set($event.value); dirty.set(true); inputError.set(null)">
            <mat-option value="bytes">bytes</mat-option><mat-option value="MiB">MiB</mat-option><mat-option value="GiB">GiB</mat-option>
          </mat-select>
        </mat-form-field>
        <button mat-flat-button type="submit" [disabled]="busy() || stale()">Apply cache budget</button>
      </form>
      <p id="cache-budget-help" class="supporting">Use a whole positive number. 1 MiB = 1,048,576 bytes; 1 GiB = 1,073,741,824 bytes. Maximum: 9,223,372,036,854,775,807 bytes. Changes apply to this account without reactivation or unmount; eligible clean copies may be evicted to meet the budget.</p>
      @if (inputError()) { <p id="cache-budget-error" class="failure-banner" role="alert">{{ inputError() }}</p> }
      @if (stale()) { <p class="state-note">Cache usage is stale. Retry connection before changing storage settings.</p> }
      <button #cleanupButton mat-stroked-button type="button" (click)="openReview()" [disabled]="busy() || stale()">Clean cache…</button>
          <p>Close applications using local copies, then retry cleanup for bytes retained in use. No space is promised before the engine reports it removed.</p>
      @if (review()) {
        <section class="cache-clean-review" aria-label="Clean cache review">
          <h3 #reviewTitle tabindex="-1">Remove eligible local copies for {{ account().identity.email }}?</h3>
          <p>Clean cache uses the existing eviction policy. It keeps pinned contents, pending uploads, conflicts, and copies in use. It does not delete cloud files, unpin items, remove this account, or complete uploads. The reclaimable estimate can change; only the result reports bytes actually removed.</p>
          <button mat-button type="button" (click)="cancelReview()" [disabled]="busy()">Cancel cleanup</button>
          <button mat-stroked-button type="button" (click)="clean()" [disabled]="busy() || stale()">Remove eligible local copies</button>
        </section>
      }
      @if (busy()) { <p role="status">{{ busy() === 'budget' ? 'Applying cache budget…' : 'Cleaning eligible local copies…' }}</p> }
      @if (message()) { <p #cleanupOutcome tabindex="-1" class="action-notice" role="status">{{ message() }}</p> }
      @if (failure()) { <p #cleanupOutcome tabindex="-1" class="failure-banner" role="alert">{{ failure() }}</p> }
      @if (account().errors.length) {
        <section aria-label="Storage and account problems"><h3>Current account problems</h3>
          @for (error of account().errors; track $index) { <p class="state-note">{{ error }}</p> }
        </section>
      }
      <p class="supporting">In-use copies remain local: close applications using them, then retry Clean cache. If space is still low, free space outside protected contents or increase available disk space, then retry the failed download or save. Cleanup may reclaim nothing; it cannot guarantee enough space and never discards protected bytes. A failed save or download is not successful storage or cloud completion.</p>
    </mat-card-content></mat-card>
  `,
})
export class AccountCacheComponent {
  readonly account = input.required<HealthAccount>();
  readonly stale = input(false);
  readonly refresh = output<void>();
  readonly budget = signal('');
  readonly unit = signal('bytes');
  readonly dirty = signal(false);
  readonly inputError = signal<string | null>(null);
  readonly busy = signal<'budget' | 'clean' | null>(null);
  readonly review = signal(false);
  readonly message = signal<string | null>(null);
  readonly failure = signal<string | null>(null);
  private identity: string | null = null;
  private readonly injector = inject(Injector);
  private readonly reviewTitle = viewChild<ElementRef<HTMLElement>>('reviewTitle');
  private readonly cleanupOutcome = viewChild<ElementRef<HTMLElement>>('cleanupOutcome');
  private readonly cleanupButton = viewChild('cleanupButton', { read: ElementRef<HTMLButtonElement> });
  private cleanupTrigger: HTMLButtonElement | null = null;

  openReview(): void {
    const trigger = this.cleanupButton()?.nativeElement;
    if (!trigger) return;
    this.cleanupTrigger = trigger;
    const active = trigger.ownerDocument.activeElement;
    this.review.set(true);
    afterNextRender(() => {
      if (trigger.ownerDocument.activeElement === active) this.reviewTitle()?.nativeElement.focus();
    }, { injector: this.injector });
  }

  cancelReview(): void {
    this.review.set(false);
    this.cleanupTrigger?.focus();
  }

  private finishCleanupFocus(active: Element | null): void {
    const trigger = this.cleanupTrigger;
    if (!trigger || !active) return;
    afterNextRender(() => {
      const current = trigger.ownerDocument.activeElement;
      if (current !== active && !(current === trigger.ownerDocument.body && !active.isConnected)) return;
      if (this.review()) this.reviewTitle()?.nativeElement.focus();
      else if (trigger.isConnected && !trigger.disabled) trigger.focus();
      else this.cleanupOutcome()?.nativeElement.focus();
    }, { injector: this.injector });
  }

  constructor() {
    effect(() => {
      const account = this.account();
      if (this.identity !== account.identity.id) {
        this.identity = account.identity.id;
        this.dirty.set(false); this.unit.set('bytes'); this.review.set(false);
        this.message.set(null); this.failure.set(null); this.inputError.set(null);
      }
      if (!this.dirty()) this.budget.set(account.cache_storage.budget_bytes);
    });
  }

  bytes(value: string): string { return BigInt(value).toLocaleString() + ' bytes'; }

  edit(event: Event): void {
    this.budget.set((event.target as HTMLInputElement).value);
    this.dirty.set(true); this.inputError.set(null);
  }

  async save(event: Event): Promise<void> {
    event.preventDefault();
    if (this.busy() || this.stale()) return;
    const value = this.budget().trim();
    if (!/^[0-9]+$/.test(value) || value.length > 19) {
      this.inputError.set('Enter a whole positive number without decimals, signs, or unit suffixes; choose the unit separately. Maximum: 9,223,372,036,854,775,807 bytes.'); return;
    }
    const bytes = BigInt(value) * (this.unit() === 'GiB' ? 1073741824n : this.unit() === 'MiB' ? 1048576n : 1n);
    if (bytes < 1n || bytes > 9223372036854775807n) {
      this.inputError.set('Budget must be between 1 and 9,223,372,036,854,775,807 bytes. Reduce the amount or choose a smaller unit.'); return;
    }
    this.busy.set('budget'); this.message.set(null); this.failure.set(null);
    try {
      await window.syncjetty.setCacheBudget(this.account().identity.id, bytes.toString());
      this.message.set('Cache budget saved: ' + this.bytes(bytes.toString()) + '. This account remains active; protected contents stay outside the budget.');
    } catch (error: unknown) {
      this.failure.set('Could not finish applying the budget: ' + String(error) + '. Refresh health to check the saved budget before retrying; storage cleanup may have failed after the setting was saved.');
    } finally { this.busy.set(null); this.refresh.emit(); }
  }

  async clean(): Promise<void> {
    if (this.busy() || this.stale() || !this.review()) return;
    this.reviewTitle()?.nativeElement.focus();
    this.busy.set('clean'); this.message.set(null); this.failure.set(null);
    try {
      this.message.set(await window.syncjetty.cleanCache(this.account().identity.id));
      this.review.set(false);
    } catch (error: unknown) {
      this.failure.set('Cache cleanup did not finish: ' + String(error) + '. No reclaim amount is confirmed. Refresh usage, close applications using copies, free other disk space if needed, and retry. Protected contents are not discarded.');
    } finally {
      const title = this.reviewTitle()?.nativeElement;
      const active = title?.ownerDocument.activeElement ?? null;
      const ownsFocus = !!title && (active === title || !!active && title.parentElement?.contains(active));
      this.busy.set(null); this.refresh.emit();
      if (ownsFocus) this.finishCleanupFocus(active);
    }
  }
}
