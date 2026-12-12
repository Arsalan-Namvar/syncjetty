import { afterNextRender, ChangeDetectionStrategy, Component, DestroyRef, ElementRef, Injector, inject, input, output, signal, viewChild } from '@angular/core';
import { A11yModule } from '@angular/cdk/a11y';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { MatDialog, MatDialogModule, MAT_DIALOG_DATA } from '@angular/material/dialog';
import { MatFormFieldModule } from '@angular/material/form-field';
import { MatInputModule } from '@angular/material/input';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { DisconnectReview, Identity, mountLabel } from './bridge';

@Component({
  selector: 'sj-disconnect-confirmation', standalone: true,
  imports: [A11yModule, MatButtonModule, MatDialogModule],
  template: `
    <h2 mat-dialog-title>Confirm reviewed disconnect</h2>
    <mat-dialog-content>
      <p>{{ review.identity.email }}</p>
      <p>{{ review.identity.name }}</p>
      <p>Streamed drive: {{ review.mount_path }}</p>
      <p>Pending uploads: {{ review.pending_uploads }} · Conflicts: {{ review.conflicts }} · Namespace work: {{ review.namespace_changes }}</p>
      @if (review.export) { <p>Recovery export: {{ review.export.destination }}. This is local recovery, not uploaded to Drive.</p> }
      <p>Disconnect permanently removes this account’s local credentials and cache after safe unmount. Drive contents and other accounts stay unchanged.</p>
      <p>Busy drives refuse removal; no forced unmount.</p>
    </mat-dialog-content>
    <mat-dialog-actions>
      <button mat-button [mat-dialog-close]="false" cdkFocusInitial>Cancel final confirmation</button>
      <button mat-flat-button [mat-dialog-close]="true">Confirm disconnect this account</button>
    </mat-dialog-actions>`,
  styles: [`
    :host { display: flex; flex-direction: column; min-height: 0; max-height: 92dvh; overflow: hidden; overflow-wrap: anywhere; }
    [mat-dialog-title], mat-dialog-actions { flex-shrink: 0; }
    mat-dialog-content { min-height: 0; max-height: none; overflow: auto; }
    mat-dialog-actions { flex-wrap: wrap; gap: 8px; }
  `],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
class DisconnectConfirmationComponent {
  readonly review = inject<DisconnectReview>(MAT_DIALOG_DATA);
}

@Component({
  selector: 'sj-disconnect', standalone: true,
  imports: [MatButtonModule, MatCardModule, MatDialogModule, MatFormFieldModule, MatInputModule, MatProgressBarModule],
  template: `
    <section aria-labelledby="disconnect-heading" [attr.aria-busy]="busy()">
      <h2 #heading id="disconnect-heading" tabindex="-1">Review disconnect</h2>
      @if (busy()) { <mat-progress-bar mode="indeterminate" aria-label="Reviewing disconnect operation" /> }
      @if (error()) { <p class="failure-banner" role="alert">{{ error() }}</p> }
      @if (review(); as current) {
        <mat-card appearance="outlined"><mat-card-content>
          <h3>{{ current.identity.email }}</h3>
          <p>{{ current.identity.name }}</p>
          <p>Streamed drive: {{ current.mount_path }} · {{ mountLabel(current.mount) }}</p>
          <p>Pending uploads: {{ current.pending_uploads }} · Conflicts: {{ current.conflicts }} · Namespace work: {{ current.namespace_changes }}</p>
          <p>Disconnect permanently removes this account’s local credentials and cache after safe unmount. Drive contents and other accounts stay unchanged.</p>
          @if (current.removing) { <p>Safe unmount completed, but removal was interrupted. Confirm again to retry removal of this account.</p> }
          @if (dirty(current) && !current.removing) {
            <p>Retained work is saved locally, not uploaded to Drive. Resolve it or export a validated recovery copy before removal.</p>
            <button mat-stroked-button (click)="resolve()" [disabled]="busy()">Resolve pending work</button>
          }
          @if (current.export) {
            <p role="status">Recovery export validated at {{ current.export.destination }}. This is local recovery, not uploaded to Drive.</p>
          }
          @if (!current.removing) {
            <mat-form-field appearance="outline">
              <mat-label>New absolute recovery export destination</mat-label>
              <input matInput [value]="destination()" (input)="destination.set($any($event.target).value)" [disabled]="busy()" />
            </mat-form-field>
            @if (destination()) { <p>Destination: {{ destination() }}</p> }
            <p>Choose a new writable directory outside every streamed drive and private cache. Export failure or insufficient space blocks removal.</p>
            <button mat-stroked-button (click)="exportWork()" [disabled]="busy() || expired() || !destination().trim()">Export retained work</button>
          }
          <details class="support-disclosure">
            <summary>Disconnect details</summary>
            <p>ID: {{ current.identity.id }}</p>
            <p>Recovery includes retained file contents and identity/intent metadata. Existing paths, symlinks and unsafe paths are refused. If export fails, choose a new destination to retry.</p>
            <p>The recovery manifest and file contents are rechecked before removal. Changed work or mount state requires a fresh review and export.</p>
          </details>
        </mat-card-content></mat-card>
        <p>Busy drives refuse removal without forced unmount. Close open files or applications using this drive, then refresh and retry.</p>
        <button #confirmTrigger mat-flat-button (click)="confirm()" [disabled]="busy() || expired() || (dirty(current) && !current.export && !current.removing)">Review final disconnect confirmation</button>
      }
      <div class="disconnect-actions">
        <button #refreshTrigger mat-stroked-button (click)="refresh()" [disabled]="busy()">Refresh disconnect review</button>
        <button mat-button (click)="leave()" [disabled]="busy()">Back to account</button>
        <button mat-button (click)="leave()" [disabled]="busy()">Cancel disconnect</button>
      </div>
    </section>`,
  styles: [`
    :host { display: block; min-width: 0; overflow-wrap: anywhere; }
    section { display: grid; gap: 16px; }
    mat-card-content { display: grid; gap: 12px; }
    mat-form-field { width: 100%; min-width: 0; }
    .disconnect-actions { display: flex; flex-wrap: wrap; gap: 8px; }
  `],
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class DisconnectComponent {
  readonly accountId = input.required<string>();
  readonly openPending = output<Identity>();
  readonly closed = output<boolean>();
  readonly review = signal<DisconnectReview | null>(null);
  readonly destination = signal('');
  readonly busy = signal(false);
  readonly expired = signal(false);
  readonly error = signal<string | null>(null);
  readonly heading = viewChild<ElementRef<HTMLHeadingElement>>('heading');
  readonly mountLabel = mountLabel;
  private readonly dialog = inject(MatDialog);
  private readonly injector = inject(Injector);
  private readonly confirmTrigger = viewChild('confirmTrigger', { read: ElementRef<HTMLButtonElement> });
  private readonly refreshTrigger = viewChild('refreshTrigger', { read: ElementRef<HTMLButtonElement> });
  private disposed = false;

  constructor() {
    inject(DestroyRef).onDestroy(() => { this.disposed = true; this.dialog.closeAll(); });
    afterNextRender(() => { this.heading()?.nativeElement.focus(); void this.refresh(); });
  }

  dirty(review: DisconnectReview): boolean { return review.pending_uploads + review.conflicts + review.namespace_changes > 0; }

  async refresh(): Promise<void> {
    if (this.busy()) return;
    this.busy.set(true); this.error.set(null);
    try {
      const review = await window.syncjetty.reviewDisconnect(this.accountId());
      if (!this.disposed) { this.review.set(review); this.expired.set(false); }
    } catch (error) { this.fail(error); }
    finally { this.busy.set(false); }
  }

  resolve(): void {
    const review = this.review();
    if (this.busy() || !review) return;
    this.expired.set(true);
    this.openPending.emit(review.identity);
  }

  async exportWork(): Promise<void> {
    const review = this.review();
    if (!review || this.busy()) return;
    this.busy.set(true); this.error.set(null);
    try {
      const exported = await window.syncjetty.exportDisconnect(review.identity.id, review.revision, this.destination());
      if (!this.disposed) { this.review.set(exported); this.expired.set(false); }
    } catch (error) { this.fail(error); }
    finally { this.busy.set(false); }
  }

  async confirm(): Promise<void> {
    const reviewed = this.review();
    if (!reviewed || this.busy() || this.expired() || (this.dirty(reviewed) && !reviewed.export && !reviewed.removing)) return;
    this.error.set(null);
    const ref = this.dialog.open(DisconnectConfirmationComponent, { data: reviewed, autoFocus: 'first-tabbable', restoreFocus: false, maxWidth: 'min(92vw, 600px)', maxHeight: '92dvh' });
    this.busy.set(true);
    ref.afterClosed().subscribe(async (accepted: boolean) => {
      if (!accepted || this.disposed) {
        this.busy.set(false);
        if (!this.disposed) afterNextRender(() => this.confirmTrigger()?.nativeElement.focus(), { injector: this.injector });
        return;
      }
      try {
        // Never renew consent: a fresh authoritative review must match exactly.
        const current = await window.syncjetty.reviewDisconnect(reviewed.identity.id);
        if (this.disposed) return;
        if (current.revision !== reviewed.revision) throw new Error('Review expired: retained work or mount state changed. Refresh review and export current work again.');
        await window.syncjetty.disconnect(reviewed.identity.id, reviewed.revision);
        if (!this.disposed) this.closed.emit(true);
      } catch (error) {
        this.fail(error);
        afterNextRender(() => this.refreshTrigger()?.nativeElement.focus(), { injector: this.injector });
      }
      finally { this.busy.set(false); }
    });
  }

  leave(): void { if (!this.busy()) this.closed.emit(false); }

  private fail(error: unknown): void {
    if (this.disposed) return;
    this.expired.set(true);
    this.error.set((error instanceof Error ? error.message : String(error)) + ' No removal completed. Retained work remains protected; refresh review before confirming again.');
  }
}
