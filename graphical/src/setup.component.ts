import { ChangeDetectionStrategy, Component, DestroyRef, ElementRef, inject, signal, viewChild } from '@angular/core';
import { FormsModule } from '@angular/forms';
import { MatButtonModule } from '@angular/material/button';
import { MatCheckboxModule } from '@angular/material/checkbox';
import { MAT_DIALOG_DATA, MatDialogModule, MatDialogRef } from '@angular/material/dialog';
import { MatFormFieldModule } from '@angular/material/form-field';
import { MatInputModule } from '@angular/material/input';
import { MatSelectModule } from '@angular/material/select';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { Health, HealthAccount } from './bridge';

@Component({
  selector: 'sj-setup', standalone: true,
  imports: [FormsModule, MatButtonModule, MatCheckboxModule, MatDialogModule, MatFormFieldModule, MatInputModule, MatSelectModule, MatProgressBarModule],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h2 mat-dialog-title #heading tabindex="-1">{{ title() }}</h2>
    <mat-dialog-content>
      @if (account(); as selected) {
        <section aria-label="Setup identity">
          <strong>{{ selected.identity.name || selected.identity.email }}</strong>
          <p>{{ selected.identity.email }}</p><p class="account-id">Google account ID: {{ selected.identity.id }}</p>
        </section>
      }
      @if (account()?.activated) { <p class="supporting">Activation approval is saved for this account. Cancel setup only closes this review; it does not revoke approval, stop an in-progress mount, unmount or disconnect the account.</p> }
      @if (busy() || mounting() || cancelling()) { <mat-progress-bar mode="indeterminate" aria-label="Setup request in progress" /> }
      @if (mounting()) { <p role="status">Mounting the reviewed streamed drive… Waiting for the engine to confirm that this account is mounted. Approval alone is not mount success.</p> }
      @if (error()) { <p class="failure-banner" role="alert">{{ error() }}</p> }
      @if (step() === 'connect') {
        <p>Connect a Google account in your system browser. Syncjetty supports up to four connected accounts. Connecting does not activate or mount a streamed drive.</p>
        <p>You will review the exact identity, dedicated empty mount location, cache budget, exposed storage and deletion policy before activation.</p>
        <button mat-flat-button (click)="connect()" [disabled]="busy() || cancelling()">Connect Google</button>
      } @else if (step() === 'pending') {
        <p role="status">Waiting for Google authorization in your system browser. No streamed drive has been activated.</p>
        <p>Cancel setup waits for authorization publication to settle. Existing accounts are never disconnected; a connection that already completed remains connected but is not activated by cancellation.</p>
      } @else if (step() === 'identity') {
        <p>Check this exact Google email and stable account ID before continuing. This review does not activate the account.</p>
        <button mat-flat-button (click)="go('storage')" [disabled]="cancelling()">Use this identity</button>
      } @else if (step() === 'storage') {
        <p>Choose an absolute path to a dedicated empty directory. Existing files are never adopted. Populated paths, symbolic links, parent traversal and locations overlapping another active account are rejected by the engine.</p>
        <mat-form-field><mat-label>Mount location</mat-label><input matInput [(ngModel)]="mountPath" [disabled]="cancelling()" autocomplete="off" /></mat-form-field>
        <mat-form-field><mat-label>Cache budget</mat-label><input matInput [(ngModel)]="cacheValue" [disabled]="cancelling()" inputmode="numeric" autocomplete="off" /></mat-form-field>
        <mat-form-field><mat-label>Cache unit</mat-label><mat-select [(ngModel)]="cacheUnit" [disabled]="cancelling()">@for (unit of units; track unit) { <mat-option [value]="unit">{{ unit }}</mat-option> }</mat-select></mat-form-field>
        <p>The evictable cache holds clean, unpinned downloaded contents. Pinned contents, pending uploads and conflicts are protected outside this budget; it is not a total disk-use limit.</p>
        <button mat-flat-button (click)="review()" [disabled]="cancelling()">Review activation</button>
      } @else if (step() === 'review') {
        <h3>Streamed storage exposure</h3>
        <p>Mount location: <strong>{{ mountPath }}</strong></p><p>Evictable cache budget: <strong>{{ cacheValue }} {{ cacheUnit }}</strong></p>
        <p>My Drive, accessible Shared Drives and Shared with you folders are exposed for this identity. Initial discovery reads filename metadata: it does not bulk download, upload or delete pre-existing contents. Ordinary-file contents download on demand or when pinned. Google Docs, Sheets and Slides open in the browser, not an offline editor.</p>
        <h3>Permanent deletion — no recovery copy</h3>
        <p>Confirmed, authorized, nonconflicting ordinary-file deletions propagate automatically in both directions, including shared content and large batches. Deletion is permanent: no Drive Trash, no local recovery area and no additional batch-size approval threshold. Syncjetty keeps no recovery copy.</p>
        <p>Unavailable storage, lost access and uncertain disappearance are not deletion. Delete-versus-edit remains a pending conflict. Remote folder deletion is unsupported and remains visibly held pending work, even after a conflict choice; unseen children are never approved for deletion here.</p>
        <p>Local saves are durable pending uploads, not completed cloud backups. Local disk failure can lose work before upload.</p>
        <mat-checkbox [(ngModel)]="acknowledged" [disabled]="busy() || mounting() || cancelling()">I understand permanent deletion and approve activation for this exact account and location</mat-checkbox>
        <p class="supporting">Activation revalidates the location and cache budget. Refusals and mount failures preserve your entered context; use Back to correct it, then explicitly review and retry.</p>
        <button mat-flat-button (click)="activate()" [disabled]="busy() || mounting() || cancelling()">{{ account()?.activated ? 'Retry streamed drive' : 'Activate streamed drive' }}</button>
      }
    </mat-dialog-content>
    <mat-dialog-actions align="end">
      @if (step() === 'storage' || step() === 'review') { <button mat-button (click)="back()" [disabled]="busy() || mounting() || cancelling()">Back</button> }
      <button mat-button (click)="cancel()" [disabled]="busy() || cancelling()" [attr.aria-busy]="cancelling()">{{ cancelling() ? 'Waiting for cancellation…' : 'Cancel setup' }}</button>
    </mat-dialog-actions>
  `,
})
export class SetupComponent {
  private readonly dialog = inject(MatDialogRef<SetupComponent, Health>);
  private readonly initial = inject<HealthAccount | null>(MAT_DIALOG_DATA);
  private readonly destroy = inject(DestroyRef);
  readonly heading = viewChild<ElementRef<HTMLHeadingElement>>('heading');
  readonly account = signal<HealthAccount | null>(this.initial);
  readonly step = signal<'connect' | 'pending' | 'identity' | 'storage' | 'review'>(this.initial ? 'identity' : 'connect');
  readonly busy = signal(false);
  readonly mounting = signal(false);
  readonly cancelling = signal(false);
  readonly error = signal<string | null>(null);
  readonly units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  mountPath = '';
  cacheValue = '10';
  cacheUnit = 'GiB';
  acknowledged = false;
  private operationId: string | null = null;
  private timer: number | undefined;
  private disposed = false;

  constructor() {
    this.destroy.onDestroy(() => { this.disposed = true; clearTimeout(this.timer); });
    this.dialog.keydownEvents().subscribe(event => { if (event.key === 'Escape') { event.preventDefault(); void this.cancel(); } });
    this.dialog.backdropClick().subscribe(() => { void this.cancel(); });
  }
  title(): string {
    return { connect: 'Connect Google', pending: 'Google sign-in pending', identity: 'Review Google identity', storage: 'Choose streamed storage', review: 'Review and activate' }[this.step()];
  }
  go(step: 'connect' | 'pending' | 'identity' | 'storage' | 'review'): void {
    this.step.set(step);
    this.error.set(null);
    requestAnimationFrame(() => this.heading()?.nativeElement.focus());
  }
  async connect(): Promise<void> {
    if (this.busy()) return;
    this.busy.set(true); this.error.set(null);
    try {
      const result = await window.syncjetty.connect();
      this.operationId = result.operation_id;
      this.go('pending');
      this.observe(result.health);
    } catch (error: unknown) { this.error.set('Google connection unavailable: ' + this.message(error) + '. If sign-in may have started, cancel setup to await its exact outcome before starting again. No activation was requested.'); }
    finally { this.busy.set(false); }
  }
  private observe(health: Health): void {
    if (this.disposed || this.cancelling()) return;
    const outcome = health.authorization_outcomes.find(result => result.operation_id === this.operationId);
    if (outcome) {
      const connected = health.accounts.find(account => account.identity.id === outcome.account_id);
      if (connected && !connected.activated) {
        this.account.set(connected); this.go('identity');
      } else {
        this.go('connect');
        this.error.set((outcome.notice ?? 'This Google sign-in did not connect a new unactivated identity.') + ' Existing accounts remain connected. Review an existing unactivated account from All accounts; no account was activated.');
      }
      return;
    }
    if (health.authorization_operation?.id !== this.operationId) {
      this.go('connect');
      this.error.set('This setup no longer has an active sign-in or a retained completion result. No other sign-in was selected. Cancel setup to settle its attempt, then review the current accounts.');
      return;
    }
    this.timer = window.setTimeout(() => { void this.poll(); }, 250);
  }
  private observeMount(health: Health): void {
    if (this.disposed || this.cancelling()) return;
    const selected = this.account();
    const account = health.accounts.find(account => account.identity.id === selected?.identity.id);
    if (!account) {
      this.mounting.set(false);
      this.error.set('The reviewed account is no longer connected. No other identity was selected or activated. Cancel setup and review the current accounts.');
      return;
    }
    this.account.set(account);
    if (account.mount === 'Mounted') {
      this.dialog.close(health);
    } else if (account.mount === 'Mounting') {
      this.error.set(null);
      this.timer = window.setTimeout(() => { void this.poll(); }, 250);
    } else {
      this.mounting.set(false);
      const reason = typeof account.mount === 'string' ? 'The drive is unmounted.' : account.mount.Failed;
      this.error.set('Mount failed for ' + account.identity.email + ': ' + reason + ' Your reviewed identity, mount location and cache inputs are preserved. Activation approval remains saved. Fix the reported filesystem/access problem or use Back to correct the settings, then review and retry. No disconnect was requested.');
    }
  }
  private async poll(): Promise<void> {
    try {
      const health = await window.syncjetty.status();
      if (this.mounting()) this.observeMount(health); else this.observe(health);
    }
    catch (error: unknown) {
      if (this.disposed || this.cancelling()) return;
      this.error.set(this.mounting()
        ? 'Mount status unavailable: ' + this.message(error) + '. Still waiting for the engine; mount success has not been confirmed. You can close setup without revoking approval or disconnecting.'
        : 'Authorization status unavailable: ' + this.message(error) + '. Cancel setup to await settlement; no activation was requested.');
      this.timer = window.setTimeout(() => { void this.poll(); }, 1000);
    }
  }
  review(): void { this.acknowledged = false; this.go('review'); }
  back(): void { this.acknowledged = false; this.go(this.step() === 'review' ? 'storage' : 'identity'); }
  async activate(): Promise<void> {
    if (this.busy() || this.mounting() || this.cancelling()) return;
    if (!this.acknowledged) { this.error.set('Explicit permanent-deletion acknowledgment is required before activation.'); return; }
    const account = this.account();
    if (!account) return;
    this.busy.set(true); this.error.set(null);
    try {
      const health = await window.syncjetty.activate(account.identity.id, this.mountPath, this.cacheValue, this.cacheUnit, this.acknowledged);
      this.mounting.set(true);
      this.observeMount(health);
    }
    catch (error: unknown) { this.error.set('Activation refused: ' + this.message(error) + '. Your identity and entered settings are preserved. No other account was activated.'); }
    finally { this.busy.set(false); }
  }
  async cancel(): Promise<void> {
    if (this.busy() || this.cancelling()) return;
    this.cancelling.set(true); clearTimeout(this.timer); this.error.set(null);
    try { this.dialog.close(await window.syncjetty.cancelSetup()); }
    catch (error: unknown) {
      this.error.set('Cancellation has not been acknowledged: ' + this.message(error) + '. Keep this window open and retry Cancel setup. No disconnect was requested.');
      this.cancelling.set(false);
      if (this.mounting()) this.timer = window.setTimeout(() => { void this.poll(); }, 250);
    }
  }
  private message(error: unknown): string { return error instanceof Error ? error.message : String(error); }
}
