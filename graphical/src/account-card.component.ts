import { ChangeDetectionStrategy, Component, input, output } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { MatCardModule } from '@angular/material/card';
import { AccountHealthComponent, PendingCategory } from './account-health.component';
import { HealthAccount, WorkspaceDestination } from './bridge';

@Component({
  selector: 'sj-account-card',
  standalone: true,
  imports: [MatButtonModule, MatCardModule, AccountHealthComponent],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <mat-card appearance="outlined" class="account-card" [attr.data-account-id]="account().identity.id">
      <mat-card-content>
        <div class="card-identity"><h3>{{ account().identity.name || account().identity.email }}</h3>
          <p>{{ account().identity.email }}</p>
        </div>
        <sj-account-health [account]="account()" (inspectOverview)="selectAccount.emit()" (openDestination)="openDestination.emit($event)" (inspectPending)="inspectPending.emit($event)" />
        <button mat-flat-button class="overview-button" data-focus-action="overview" (click)="selectAccount.emit()" [attr.aria-label]="'Open Overview for ' + account().identity.email">Open Overview</button>
      </mat-card-content>
    </mat-card>
  `,
})
export class AccountCardComponent {
  readonly account = input.required<HealthAccount>();
  readonly selectAccount = output<void>();
  readonly openDestination = output<WorkspaceDestination>();
  readonly inspectPending = output<PendingCategory>();
}
