import { DatePipe, DecimalPipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, computed, input, output } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { HealthAccount, WorkspaceDestination, mountFailure, mountLabel, syncSummary } from './bridge';

@Component({
  selector: 'sj-account-health',
  standalone: true,
  imports: [DatePipe, DecimalPipe, MatButtonModule],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <div class="sync-summary" [class.attention-summary]="account().needs_reconnect || account().pending_conflicts > 0 || account().errors.length > 0">
      <p class="eyebrow">Sync status</p>
      <h3>{{ summary(account()) }}</h3>
      <div class="work-counts" aria-label="Pending work counts">
        <button mat-stroked-button class="upload-count" data-focus-action="uploads" (click)="openDestination.emit('pending')">
          {{ account().pending_uploads }} uploads waiting
        </button>
        <button mat-stroked-button class="conflict-count" data-focus-action="conflicts" (click)="openDestination.emit('pending')">
          {{ account().pending_conflicts }} conflicts
        </button>
        <button mat-stroked-button class="held-count" data-focus-action="held" (click)="openDestination.emit('pending')">
          {{ account().held_operations }} held operations
        </button>
      </div>
      @if (account().pending_uploads > 0) {
        <p class="supporting">Saved locally. Waiting for upload — not yet cloud-complete.</p>
      }
    </div>
    <dl class="health-facts">
      <div><dt>Mount</dt><dd>{{ mountLabel(account().mount) }}</dd></div>
      <div><dt>Authentication</dt><dd>{{ account().needs_reconnect ? 'Reconnect required' : 'No reconnect requested' }}</dd></div>
      <div><dt>Background work</dt><dd>{{ account().paused ? 'Paused' : 'Not paused' }}</dd></div>
      <div><dt>Account networking</dt><dd>{{ account().work_offline ? 'Work offline is on' : 'Work offline is off' }}</dd></div>
      <div><dt>Metadata check</dt><dd>{{ account().checking ? 'Checking metadata…' : (account().check_error ? 'Last check failed' : 'Not checking') }}</dd></div>
      <div><dt>Last successful check</dt><dd>
        @if (account().last_successful_check !== null) {
          <time [attr.datetime]="checkIso(account().last_successful_check!)">{{ account().last_successful_check! * 1000 | date:'medium' }}</time>
        } @else { Unavailable }
      </dd></div>
      @if (details()) {
        <div><dt>Activation</dt><dd>{{ account().activated ? 'Activated' : 'Not activated' }}</dd></div>
        <div><dt>Mount location</dt><dd>{{ account().mount_path || 'Not configured' }}</dd></div>
      }
    </dl>
    @if (details() && account().work_offline) {
      <p class="state-note">All account networking is prevented by Work offline. Resuming background work does not turn it off.</p>
    }
    @if (details() && account().paused) {
      <p class="state-note">Background work is paused; explicit on-demand opens remain permitted unless Work offline is on.</p>
    }
    @if (account().needs_reconnect) {
      <div class="problem-line">
        @if (details()) { <p>Reconnect this same Google identity to restore account access.</p> }
        <button mat-flat-button data-focus-action="authentication" (click)="openDestination.emit('authentication')">Reconnect on Overview</button>
      </div>
    }
    @if (details()) {
      @if (mountFailure(account().mount); as error) {
        <p class="error-text">Mount failed: {{ error }}</p>
      }
      @if (account().check_error; as error) {
        <p class="error-text">Metadata check failed: {{ error }}</p>
      }
      @if (account().errors.length > 0) {
        <div class="error-details"><h4>Reported account errors</h4>
          <ul>@for (error of account().errors; track $index) { <li>{{ error }}</li> }</ul>
        </div>
      }
    } @else if (firstError(); as error) {
      <p class="error-text">{{ error }}</p>
      <p class="supporting">Open Overview for reported error details.</p>
    }
    @if (details()) {
      @if (account().cache_usage; as cache) {
        <section class="cache-details" aria-label="Cache usage">
          <h3>Local storage</h3>
          <dl class="health-facts">
            <div><dt>Evictable cache</dt><dd>{{ cache.evictable_bytes | number }} bytes</dd></div>
            <div><dt>Protected storage</dt><dd>{{ cache.protected_bytes | number }} bytes</dd></div>
            <div><dt>Reclaimable cache</dt><dd>{{ cache.reclaimable_bytes | number }} bytes</dd></div>
          </dl>
          <p class="supporting">Protected storage is separate from the evictable cache budget. Cleanup preserves pinned, pending and in-use contents.</p>
          <button mat-stroked-button (click)="openDestination.emit('account-settings')">Manage cache and storage</button>
        </section>
      }
    }
  `,
})
export class AccountHealthComponent {
  readonly account = input.required<HealthAccount>();
  readonly details = input(false);
  readonly openDestination = output<WorkspaceDestination>();
  readonly mountLabel = mountLabel;
  readonly mountFailure = mountFailure;
  readonly summary = syncSummary;
  readonly firstError = computed(() => {
    const account = this.account();
    const mountError = mountFailure(account.mount);
    if (mountError !== null) return 'Mount failed: ' + mountError;
    if (account.check_error !== null) return 'Metadata check failed: ' + account.check_error;
    return account.errors[0] ?? null;
  });

  checkIso(seconds: number): string {
    return new Date(seconds * 1000).toISOString();
  }
}
