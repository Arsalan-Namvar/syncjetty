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
          <p>{{ selected.identity.email }}</p>
          <details class="support-disclosure"><summary>Support details</summary><p>Google account ID: {{ selected.identity.id }}</p></details>
        </section>
      }
      @if (account()?.activated) { <p class="supporting">Activation approval is saved for this account. Cancel setup only closes this review; it does not revoke approval, stop an in-progress mount, unmount or disconnect the account.</p> }
      @if (busy() || mounting() || cancelling()) { <mat-progress-bar mode="indeterminate" aria-label="Setup request in progress" /> }
      @if (busy()) { <p role="status">{{ step() === 'review' ? 'Checking activation for ' + account()?.identity.email + '…' : 'Opening Google sign-in…' }}</p> }
      @if (mounting()) { <p role="status">Mounting {{ account()?.identity.email }}… Waiting for mount confirmation; approval alone is not success.</p> }
      @if (cancelling()) { <p role="status">Waiting for cancellation… Sign-in must settle before setup closes. No activation or disconnect is requested by cancellation.</p> }
      @if (error()) { <p class="failure-banner" role="alert">{{ error() }}</p> }
      @if (step() === 'connect') {
        <p>Sign in with Google in your browser, then review this account before activation.</p>
        <details class="support-disclosure"><summary>About connecting</summary><p>Connect up to four accounts. Connecting does not activate or mount a drive. You choose storage and approve activation separately.</p></details>
        <button mat-flat-button (click)="connect()" [disabled]="busy() || cancelling()">Connect Google</button>
      } @else if (step() === 'pending') {
        <p role="status">Waiting for Google authorization in your system browser. No streamed drive has been activated.</p>
        <p>Cancel setup waits for sign-in to settle. A completed connection stays connected but is not activated.</p>
      } @else if (step() === 'identity') {
        <p>Confirm this Google account before choosing storage. It is not activated by this review.</p>
        <button mat-flat-button (click)="go('storage')" [disabled]="cancelling()">Use this identity</button>
      } @else if (step() === 'storage') {
        <p>Choose an absolute path to a dedicated empty directory. Existing files are never adopted.</p>
        <mat-form-field><mat-label>Mount location</mat-label><input matInput [(ngModel)]="mountPath" [disabled]="cancelling()" autocomplete="off" /></mat-form-field>
        <mat-form-field><mat-label>Cache budget</mat-label><input matInput [(ngModel)]="cacheValue" [disabled]="cancelling()" inputmode="numeric" autocomplete="off" /></mat-form-field>
        <mat-form-field><mat-label>Cache unit</mat-label><mat-select [(ngModel)]="cacheUnit" [disabled]="cancelling()">@for (unit of units; track unit) { <mat-option [value]="unit">{{ unit }}</mat-option> }</mat-select></mat-form-field>
        <p>Pinned contents, pending uploads and conflicts are protected outside the evictable cache budget. This is not a total disk-use limit.</p>
        <details class="support-disclosure"><summary>Storage details</summary><p>The budget covers clean, unpinned downloaded contents. Populated paths, symbolic links, parent traversal and locations overlapping another active account are rejected.</p></details>
        <button mat-flat-button (click)="review()" [disabled]="cancelling()">Review activation</button>
      } @else if (step() === 'review') {
        <h3>Storage to expose</h3>
        <dl><div><dt>Mount location</dt><dd>{{ mountPath }}</dd></div><div><dt>Evictable cache budget</dt><dd>{{ cacheValue }} {{ cacheUnit }}</dd></div></dl>
        <p>Only this account's My Drive. Shortcuts must stay inside the same My Drive hierarchy.</p>
        <p>Initial discovery reads filenames and metadata. It does not bulk download, upload or delete pre-existing contents.</p>
        <p>Pinned contents, pending uploads and conflicts remain protected outside this cache budget.</p>
        <h3>Permanent deletion — no recovery copy</h3>
        <p>Confirmed, authorized, nonconflicting ordinary-file deletions propagate automatically in both directions, including shared content and large batches. Deletion is permanent: no Drive Trash, no local recovery area and no additional batch-size approval threshold. Syncjetty keeps no recovery copy.</p>
        <p>Unavailable storage, lost access and uncertain disappearance are not deletion. Delete-versus-edit remains a pending conflict. Remote folder deletion is unsupported and remains visibly held pending work, even after a conflict choice; unseen children are never approved for deletion here.</p>
        <p>Local saves are durable pending uploads, not completed cloud backups. Local disk failure can lose work before upload.</p>
        <mat-checkbox [(ngModel)]="acknowledged" [disabled]="busy() || mounting() || cancelling()">I understand permanent deletion and approve activation for this exact account and location</mat-checkbox>
        <p class="supporting">Activation checks the location and budget again. If refused, use Back to correct your settings and review again.</p>
        <details class="support-disclosure"><summary>About streamed files</summary><p>Ordinary-file contents download on demand or when pinned. Google Docs, Sheets and Slides open in your browser, not an offline editor.</p></details>
        <button mat-flat-button (click)="activate()" [disabled]="busy() || mounting() || cancelling()">{{ account()?.activated ? 'Retry streamed drive' : 'Activate streamed drive' }}</button>
      }
    </mat-dialog-content>
    <mat-dialog-actions align="end">
      @if (step() === 'storage' || step() === 'review') { <button mat-button (click)="back()" [disabled]="busy() || mounting() || cancelling()">Back</button> }
      <button mat-button (click)="cancel()" [disabled]="busy() || cancelling()" [attr.aria-busy]="cancelling()">{{ cancelling() ? 'Waiting for cancellation…' : 'Cancel setup' }}</button>
    </mat-dialog-actions>
  `,
  styles: `
    :host { display: flex; flex-direction: column; min-width: 0; max-height: inherit; }
    section, p, strong, dd, summary { overflow-wrap: anywhere; }
    mat-form-field { display: block; width: 100%; }
    mat-dialog-content { flex: 1 1 auto; min-height: 0; }
    [mat-dialog-title], mat-dialog-actions { flex: 0 0 auto; }
    dl { display: grid; gap: 12px; }
    dt { font-weight: 600; }
    dd { margin: 4px 0 0; }
    summary { cursor: pointer; min-height: 40px; display: list-item; align-content: center; }
    mat-checkbox { display: block; margin-block: 16px; }
    mat-checkbox:focus-within { outline: 3px solid var(--sj-focus); outline-offset: 3px; border-radius: 4px; }
    mat-dialog-actions { flex-wrap: wrap; }
    .support-disclosure { font-size: 0.875rem; }
    dt { font-size: 0.875rem; }
    @media (max-width: 520px) { mat-dialog-content { padding-inline: 16px; } }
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
    return { connect: 'Connect Google', pending: 'Google sign-in pending', identity: 'Confirm Google account', storage: 'Choose storage', review: 'Review and activate' }[this.step()];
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
      this.acknowledged = false;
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
    catch (error: unknown) {
      this.acknowledged = false;
      this.error.set('Activation refused for ' + account.identity.email + ': ' + this.message(error) + '. Your identity and entered settings are preserved. Use Back to correct them, then review and acknowledge again. No other account was activated.');
    }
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
