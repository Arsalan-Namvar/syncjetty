import { DatePipe, DecimalPipe } from '@angular/common';
import { ChangeDetectionStrategy, Component, computed, input, output } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { HealthAccount, WorkspaceDestination, credentialStatus, mountFailure, mountLabel, syncSummary } from './bridge';

export type PendingCategory = 'upload' | 'conflict' | 'held';

@Component({
  selector: 'sj-account-health',
  standalone: true,
  imports: [DatePipe, DecimalPipe, MatButtonModule],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <section class="account-health" [class.compact-health]="compact()" aria-label="Account health">
      <div class="sync-summary" [class.attention-summary]="account().needs_reconnect || credentialNeedsAttention() || account().pending_conflicts > 0 || account().held_operations > 0 || firstError() !== null">
        @if (!compact()) { <p class="eyebrow">Account status</p> }
        <h3>{{ summary(account()) }}</h3>
        <div class="work-counts" aria-label="Pending work counts">
          <button mat-stroked-button class="upload-count" data-focus-action="uploads" (click)="inspectPending.emit('upload')">{{ account().pending_uploads }} uploads waiting</button>
          <button mat-stroked-button class="conflict-count" data-focus-action="conflicts" (click)="inspectPending.emit('conflict')">{{ account().pending_conflicts }} conflicts</button>
          <button mat-stroked-button class="held-count" data-focus-action="held" (click)="inspectPending.emit('held')">{{ account().held_operations }} held operations</button>
        </div>
        @if (account().pending_uploads > 0) { <p class="supporting">Saved locally · Awaiting upload</p> }
      </div>
      <dl class="health-facts">
        <div><dt>Mount</dt><dd>{{ mountLabel(account().mount) }}</dd></div>
        <div><dt>Authentication</dt><dd>{{ account().needs_reconnect ? 'Reconnect required' : 'No reconnect requested' }}</dd></div>
        <div><dt>Credential store</dt><dd data-credential-health>{{ credentialStatus(account().credential_health) }}</dd></div>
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
      @if (account().needs_reconnect || account().credential_health === 'missing') {
        <div class="problem-line"><button mat-flat-button data-focus-action="authentication" (click)="openDestination.emit('authentication')">Reconnect on Overview</button></div>
      }
      @if (details()) {
        @if (mountFailure(account().mount); as error) { <p class="error-text">Mount failed: {{ error }}</p> }
        @if (account().check_error; as error) { <p class="error-text">Last metadata check report (retained until a fresh check): {{ error }}</p> }
        @if (account().errors.length > 0) {
          <div class="error-details"><h4>Current constraints and retained reports</h4>
            <p>Retained reports need a fresh successful check or download before they can clear. They do not diagnose the current installed sign-in build. Inspect grouped offline causes in Pending work.</p>
            <button mat-button (click)="openDestination.emit('pending')">Inspect offline exceptions</button>
            <ul>@for (error of account().errors; track $index) { <li>{{ error }}</li> }</ul>
          </div>
        }
      } @else if (firstError(); as error) {
        <p class="error-text">{{ error }}</p>
        @if (account().errors.length > 1) { <p class="supporting">{{ account().errors.length }} reported account errors</p> }
        <button mat-button data-focus-action="errors" (click)="inspectOverview.emit()">Review account errors on Overview</button>
      }
      @if (compact()) { <button mat-button (click)="inspectOverview.emit()">Account status on Overview</button> }
      <details class="support-disclosure">
        <summary>Account status details</summary>
        <p>Account ID: {{ account().identity.id }}</p>
        <p>Pending counts report uploads, conflicts and held operations, not cloud completion. A successful metadata check does not mean every upload has completed. Saved locally is not yet cloud-complete.</p>
        <p>Pause stops background work but permits explicit on-demand opens. Work offline prevents all account networking; Resume leaves Work offline unchanged.</p>
      </details>
      @if (details()) {
        @if (account().cache_usage; as cache) {
          <section class="cache-details" aria-label="Cache usage">
            <h3>Local storage</h3>
            <p class="supporting">Last measured storage usage, not a live filesystem scan. Cache cleanup revalidates eligible copies before removal.</p>
            <dl class="health-facts">
              <div><dt>Evictable cache</dt><dd>{{ cache.evictable_bytes | number }} bytes</dd></div>
              <div><dt>Protected storage</dt><dd>{{ cache.protected_bytes | number }} bytes</dd></div>
              <div><dt>Reclaimable cache</dt><dd>{{ cache.reclaimable_bytes | number }} bytes</dd></div>
            </dl>
            <button mat-stroked-button (click)="openDestination.emit('account-settings')">Manage cache and storage</button>
          </section>
        }
      }
    </section>
  `,
})
export class AccountHealthComponent {
  readonly account = input.required<HealthAccount>();
  readonly details = input(false);
  readonly compact = input(false);
  readonly inspectOverview = output<void>();
  readonly openDestination = output<WorkspaceDestination>();
  readonly inspectPending = output<PendingCategory>();
  readonly credentialStatus = credentialStatus;
  readonly credentialNeedsAttention = computed(() => !['unknown', 'available'].includes(this.account().credential_health ?? 'unknown'));
  readonly mountLabel = mountLabel;
  readonly mountFailure = mountFailure;
  readonly summary = syncSummary;
  readonly firstError = computed(() => {
    const account = this.account();
    const mountError = mountFailure(account.mount);
    if (mountError !== null) return 'Mount failed: ' + mountError;
    if (account.check_error !== null) return 'Last metadata check report: ' + account.check_error;
    return account.errors[0] ?? null;
  });

  checkIso(seconds: number): string {
    return new Date(seconds * 1000).toISOString();
  }
}
