import { afterNextRender, ChangeDetectionStrategy, Component, computed, effect, ElementRef, inject, Injector, input, output, signal } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MAT_DIALOG_DATA, MatDialog, MatDialogModule } from '@angular/material/dialog';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { AuthorizationOperation, Health, HealthAccount, Identity } from './bridge';

@Component({
  selector: 'sj-reconnect-review',
  standalone: true,
  imports: [MatButtonModule, MatDialogModule],
  template: `
    <h2 mat-dialog-title>Reconnect this account</h2>
    <mat-dialog-content>
      <p>{{ identity.name }} · {{ identity.email }}</p>
      <p>Choose this same Google account in the browser. A different account will be rejected. Your mount, offline policy and local work are preserved.</p>
      <details class="support-disclosure"><summary>Account details</summary><p>ID: {{ identity.id }}</p></details>
    </mat-dialog-content>
    <mat-dialog-actions align="end">
      <button mat-button [mat-dialog-close]="false" cdkFocusInitial>Cancel review</button>
      <button mat-flat-button [mat-dialog-close]="true">Continue reconnect</button>
    </mat-dialog-actions>`,
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class ReconnectReviewComponent {
  readonly identity = inject<Identity>(MAT_DIALOG_DATA);
}

@Component({
  selector: 'sj-account-activity',
  standalone: true,
  imports: [MatButtonModule, MatCardModule, MatDialogModule, MatProgressBarModule],
  template: `
    <mat-card appearance="outlined" [attr.data-account-id]="account().identity.id">
      <mat-card-content>
        <section aria-labelledby="activity-heading" [attr.aria-busy]="busy() !== null">
          <h2 id="activity-heading">Account activity</h2>
          <p>{{ account().identity.name }} · {{ account().identity.email }}</p>
          <div class="activity-controls">
            <button mat-stroked-button data-focus-action="pause" [attr.aria-disabled]="busy() !== null" (click)="pause()">{{ account().paused ? 'Resume' : 'Pause' }}</button>
            <button mat-stroked-button data-focus-action="offline" [attr.aria-pressed]="account().work_offline" [attr.aria-disabled]="busy() !== null" (click)="offline()">Work offline</button>
            <button mat-stroked-button data-focus-action="sync" [attr.aria-disabled]="busy() !== null" (click)="sync()">Sync now</button>
            <button mat-stroked-button data-focus-action="reconnect" [attr.aria-disabled]="busy() !== null || authorizing()" (click)="reviewReconnect()">Reconnect</button>
            @if (reconnectOperation()) {
              <button mat-button data-focus-action="cancel-reconnect" (click)="cancelReconnect()">Cancel sign-in for {{ account().identity.email }}</button>
            }
          </div>
          <details class="support-disclosure">
            <summary>Activity details</summary>
            <p>Account ID: {{ account().identity.id }}</p>
            <p>Streamed storage: {{ account().mount_path }}</p>
            <p>Pause stops background work, not explicit on-demand opens. Work offline blocks account networking. Resume leaves Work offline unchanged.</p>
            <p>Sync now requests a metadata check under the current policy, not completion of uploads.</p>
            <p>Open uses the mounted drive, never its backing directory. Safe unmount never forces busy files closed.</p>
          </details>
          @if (!account().activated) {
            <p>Activation required before mounting.</p>
            <button mat-stroked-button (click)="activationRequested.emit()" [disabled]="busy() !== null">Review activation</button>
          }
          <div class="activity-controls">
            @if (account().activated) { <button mat-stroked-button data-focus-action="mount" [attr.aria-disabled]="busy() !== null" (click)="mount()">{{ failedMount() ? 'Retry mount' : 'Mount streamed storage' }}</button> }
            <button mat-stroked-button data-focus-action="unmount" [attr.aria-disabled]="busy() !== null" (click)="unmount()">Safe unmount</button>
            <button mat-flat-button data-focus-action="open" [attr.aria-disabled]="busy() !== null" (click)="open()">Open streamed storage</button>
          </div>
          @if (reconnectOperation()) { <p role="status">Waiting for Google sign-in for {{ account().identity.email }}.</p> }
          @if (busy()) { <mat-progress-bar mode="indeterminate" aria-label="Account action in progress" /> }
          <p role="status" aria-live="polite" aria-atomic="true">{{ busy() ?? message() }}</p>
          @if (error()) { <p class="failure-banner" role="alert">{{ error() }}</p> }
        </section>
      </mat-card-content>
    </mat-card>`,
  styles: ['.activity-controls { display: flex; flex-wrap: wrap; gap: 8px; } mat-card { margin-block: 16px; } p { overflow-wrap: anywhere; }'],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class AccountActivityComponent {
  readonly account = input.required<HealthAccount>();
  readonly authorizing = input.required<boolean>();
  readonly authorizationOperation = input<AuthorizationOperation | null>(null);
  readonly healthChange = output<Health>();
  readonly activationRequested = output<void>();
  readonly busy = signal<string | null>(null);
  readonly message = signal<string | null>(null);
  readonly error = signal<string | null>(null);
  readonly reconnectOperation = computed(() => {
    const operation = this.authorizationOperation();
    return operation?.reconnect === this.account().identity.id ? operation : null;
  });
  private readonly dialog = inject(MatDialog);
  private readonly element = inject<ElementRef<HTMLElement>>(ElementRef);
  private readonly injector = inject(Injector);
  private activityAccountId: string | null = null;

  constructor() {
    effect(() => {
      const id = this.account().identity.id;
      if (id !== this.activityAccountId) {
        this.activityAccountId = id;
        this.message.set(null);
        this.error.set(null);
      }
    });
  }
  failedMount(): boolean { return typeof this.account().mount !== 'string'; }
  focusReconnect(): boolean {
    const control = this.element.nativeElement.querySelector<HTMLElement>('[data-focus-action="reconnect"]');
    control?.focus();
    control?.scrollIntoView({ block: 'nearest' });
    return control !== null;
  }

  pause(): void {
    const account = this.account();
    void this.run(account.paused ? 'Resume' : 'Pause', () => window.syncjetty.setPaused(account.identity.id, !account.paused),
      account.paused ? 'Background work resumed. Work offline is unchanged.' : 'Background work paused. On-demand opens remain available online.');
  }
  offline(): void {
    const account = this.account();
    void this.run('Change network policy', () => window.syncjetty.setOffline(account.identity.id, !account.work_offline),
      account.work_offline ? 'Work offline off. Pause is unchanged.' : 'Work offline on. Cached files and local saves remain available.');
  }
  sync(): void { const id = this.account().identity.id; void this.run('Sync now', () => window.syncjetty.syncNow(id), 'Metadata check requested. Uploads may still be pending.'); }
  mount(): void { const id = this.account().identity.id; void this.run('Mount', () => window.syncjetty.mount(id), 'Mount requested. Check mount status.'); }
  unmount(): void { const id = this.account().identity.id; void this.run('Safe unmount', () => window.syncjetty.unmount(id), 'Safe unmount requested. Check mount status.'); }
  open(): void { const id = this.account().identity.id; void this.run('Open streamed storage', () => window.syncjetty.openStorage(id), 'Storage opener requested.'); }
  reviewReconnect(): void {
    if (this.busy() || this.authorizing()) return;
    const identity = { ...this.account().identity };
    this.dialog.open(ReconnectReviewComponent, { data: identity, ariaLabel: 'Review same-account reconnect', maxWidth: '560px', width: 'calc(100% - 32px)' })
      .afterClosed().subscribe((approved: boolean | undefined) => {
        if (!approved || this.account().identity.id !== identity.id) return;
        void this.run('Reconnect', () => window.syncjetty.reconnect(identity.id), 'Sign-in requested. Choose the reviewed Google account in your browser.');
      });
  }
  cancelReconnect(): void {
    const operation = this.reconnectOperation();
    if (!operation || operation.reconnect === null) return;
    const accountId = operation.reconnect;
    void this.run('Cancel sign-in', () => window.syncjetty.cancelReconnect(accountId, operation.id), 'Sign-in cancellation acknowledged. Local work is unchanged.').then(cancelled => {
      if (cancelled) {
        afterNextRender(() => {
          if (this.account().identity.id === accountId) this.element.nativeElement.querySelector<HTMLElement>('[data-focus-action="reconnect"]')?.focus();
        }, { injector: this.injector });
      }
    });
  }
  private async run(label: string, operation: () => Promise<Health>, result: string): Promise<boolean> {
    if (this.busy()) return false;
    const identity = this.account().identity;
    this.busy.set(label + ' — ' + identity.email + '…');
    this.error.set(null); this.message.set(null);
    try {
      this.healthChange.emit(await operation());
      if (this.account().identity.id === identity.id) this.message.set(identity.email + ': ' + result);
      return true;
    } catch (error: unknown) {
      const next = label === 'Safe unmount' ? 'Close this account’s open files, directories and storage openers, then retry.'
        : label === 'Open streamed storage' ? 'Check mount status and your default file manager, then retry.'
        : label === 'Reconnect' || label === 'Cancel sign-in' ? 'Review sign-in and network status, then retry.'
        : label === 'Mount' ? 'Check the mount location and reported cause, then retry.'
        : 'Check account status and the reported cause, then retry.';
      if (this.account().identity.id === identity.id) this.error.set(label + ' refused or failed for ' + identity.email + ': ' + (error instanceof Error ? error.message : String(error)) + ' ' + next);
      return false;
    } finally { this.busy.set(null); }
  }
}
