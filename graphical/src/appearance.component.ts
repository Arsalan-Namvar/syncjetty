import { afterNextRender, ChangeDetectionStrategy, Component, DestroyRef, Injectable, Injector, computed, inject, signal } from '@angular/core';
import { MatButtonModule } from '@angular/material/button';
import { MatRadioModule } from '@angular/material/radio';
import { FormsModule } from '@angular/forms';
import { Accent, Appearance, PreferenceChoices, Preferences } from './bridge';

@Injectable({ providedIn: 'root' })
export class AppearancePreferences {
  readonly value = signal<Preferences | null>(null);
  readonly busy = signal(false);
  private readonly readError = signal<string | null>(null);
  private readonly saveError = signal<string | null>(null);
  readonly error = computed(() => this.saveError() ?? this.readError());
  readonly saved = signal(false);
  readonly failedChoices = signal<PreferenceChoices | null>(null);
  private readonly pendingChoices = signal<PreferenceChoices | null>(null);
  readonly choices = computed(() => this.pendingChoices() ?? this.value()?.choices);
  private readonly injector = inject(Injector);
  private revision = 0;

  constructor() {
    const destroy = inject(DestroyRef);
    destroy.onDestroy(window.syncjetty.onPreferences(value => this.apply(value)));
    destroy.onDestroy(window.syncjetty.onPreferenceError(message => this.readError.set(message)));
    const revision = this.revision;
    void window.syncjetty.preferences().then(value => {
      if (revision === this.revision) this.apply(value);
    }).catch(error => { if (revision === this.revision) this.readError.set(String(error)); });
  }

  private apply(value: Preferences): void {
    this.revision++;
    this.value.set(value);
    this.readError.set(null);
    // Update tokens in place, never recreate the workspace or change focus.
    document.documentElement.dataset['appearance'] = value.dark ? 'dark' : 'light';
    document.documentElement.dataset['accent'] = value.effective_accent;
  }

  async save(choices: PreferenceChoices): Promise<void> {
    if (this.busy()) return;
    const focused = document.activeElement;
    this.busy.set(true);
    this.saveError.set(null);
    this.pendingChoices.set(choices);
    this.saved.set(false);
    try {
      // Let ngModel observe the attempted choice before a fast refusal rolls it back.
      await new Promise<void>(resolve => {
        afterNextRender(() => resolve(), { injector: this.injector });
      });
      this.apply(await window.syncjetty.savePreferences(choices));
      this.failedChoices.set(null);
      this.saved.set(this.value()?.load_error === null);
    } catch (error) {
      // A rejected request may have lost its response after the save committed.
      this.failedChoices.set(choices);
      this.saveError.set(error instanceof Error ? error.message : String(error));
    } finally {
      this.pendingChoices.set(null);
      this.busy.set(false);
      if (focused instanceof HTMLElement && focused.isConnected && document.activeElement === document.body) {
        afterNextRender(() => { if (document.activeElement === document.body) focused.focus({ preventScroll: true }); }, { injector: this.injector });
      }
    }
  }

  appearance(appearance: Appearance): void {
    const value = this.value();
    if (value) void this.save({ ...value.choices, appearance });
  }

  accent(accent: Accent | 'system'): void {
    const value = this.value();
    if (value) void this.save({ ...value.choices, accent: accent === 'system' ? 'system' : 'manual',
      last_manual_accent: accent === 'system' ? value.choices.last_manual_accent : accent });
  }

  retry(): void {
    const choices = this.failedChoices();
    if (choices) void this.save(choices);
  }

  dismiss(): void { this.failedChoices.set(null); this.saveError.set(null); }
}

@Component({
  selector: 'sj-appearance',
  standalone: true,
  imports: [MatRadioModule, MatButtonModule, FormsModule],
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `
    <h2>Appearance and accent</h2>
    <p class="supporting">For all accounts · Saves automatically</p>
    @if (preferences.value(); as value) {
      <h3 id="appearance-choice-label">Appearance</h3>
      <mat-radio-group aria-labelledby="appearance-choice-label" [ngModel]="preferences.choices()?.appearance"
        (ngModelChange)="preferences.appearance($event)" [disabled]="preferences.busy()" [attr.aria-busy]="preferences.busy()">
        <mat-radio-button value="system">Follow system</mat-radio-button>
        <mat-radio-button value="light">Light</mat-radio-button>
        <mat-radio-button value="dark">Dark</mat-radio-button>
      </mat-radio-group>
      <h3 id="accent-choice-label">Accent</h3>
      <mat-radio-group aria-labelledby="accent-choice-label" [ngModel]="preferences.choices()?.accent === 'system' ? 'system' : preferences.choices()?.last_manual_accent"
        (ngModelChange)="preferences.accent($event)" [disabled]="preferences.busy()" [attr.aria-busy]="preferences.busy()">
        <mat-radio-button value="system">Follow system</mat-radio-button>
        @for (accent of accents; track accent.value) {
          <mat-radio-button [value]="accent.value"><span class="accent-swatch" [attr.data-swatch]="accent.value" aria-hidden="true"></span>{{ accent.name }}</mat-radio-button>
        }
      </mat-radio-group>
      <div class="appearance-status" role="status" aria-live="polite" aria-atomic="true">
        <p data-appearance>{{ value.appearance_label }}</p>
        <p>{{ value.accent_label }}</p>
      </div>
      <details class="support-disclosure">
        <summary>Appearance details</summary>
        <p>Last manual accent: {{ manualName(value.choices.last_manual_accent) }}</p>
        <p>Follow system reads the read-only desktop Settings portal when available; it never changes your desktop. Missing or invalid input uses Light and Indigo while Follow system stays selected. Returning sources apply automatically.</p>
        <p>System accents map to a supported name, not an exact desktop palette. Appearance and accent overrides are independent. Choices are saved for this OS user, separately from Google accounts; detected colors are not saved as manual choices.</p>
      </details>
      @if (value.load_error) { <p class="failure-banner" role="alert">{{ value.load_error }}</p> }
    } @else { <p role="status">Loading app preferences…</p> }
    @if (preferences.busy()) { <p role="status">Saving preferences…</p> }
    @if (preferences.saved()) { <p role="status">Preferences saved.</p> }
    @if (preferences.error()) {
      <div class="failure-banner" role="alert">
        <p>{{ preferences.error() }}</p>
        @if (preferences.failedChoices()) {
          <button mat-stroked-button (click)="preferences.retry()" [disabled]="preferences.busy()">Retry preference save</button>
          <button mat-button (click)="preferences.dismiss()">Dismiss save error</button>
          <p>The attempted preference preview was temporary. Showing the last confirmed preferences; the saved outcome could not be confirmed.</p>
        }
      </div>
    }
  `,
  styles: [`:host { overflow-wrap: anywhere; } mat-radio-button { min-width: 40px; min-height: 40px; border-radius: 4px; } mat-radio-button:focus-within { outline: 3px solid var(--sj-focus); outline-offset: 3px; }`],
})
export class AppearanceComponent {
  readonly preferences = inject(AppearancePreferences);
  readonly accents: { value: Accent; name: string }[] = [
    { value: 'indigo', name: 'Indigo' }, { value: 'blue', name: 'Blue' }, { value: 'teal', name: 'Teal' },
    { value: 'green', name: 'Green' }, { value: 'rose', name: 'Rose' }, { value: 'amber', name: 'Amber' },
  ];
  manualName(value: Accent): string { return this.accents.find(accent => accent.value === value)!.name; }
}
