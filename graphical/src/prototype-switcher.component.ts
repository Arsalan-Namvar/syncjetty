import { ChangeDetectionStrategy, Component, DestroyRef, HostListener, inject, isDevMode, signal } from '@angular/core';

// Throwaway shared control. Native URL history matches this app's non-router workspace.
export const GLASS_VARIANTS = [
  { key: 'A', name: 'Frosted workspace' },
  { key: 'B', name: 'Floating command deck' },
  { key: 'C', name: 'Focus split pane' },
] as const;
export type GlassVariant = 'A' | 'B' | 'C';
export function glassVariant(): GlassVariant {
  const key = new URL(location.href).searchParams.get('variant');
  return key === 'B' || key === 'C' ? key : 'A';
}

@Component({
  selector: 'sj-prototype-switcher',
  changeDetection: ChangeDetectionStrategy.OnPush,
  template: `@if (development) {
    <nav class="prototype-switcher" aria-label="Prototype variants">
      <button type="button" aria-label="Previous variant" (click)="cycle(-1)">←</button>
      <span aria-live="polite"><small>DESIGN PROTOTYPE · {{ index() + 1 }} / 3</small><strong>{{ variants[index()].key }} · {{ variants[index()].name }}</strong></span>
      <button type="button" aria-label="Next variant" (click)="cycle(1)">→</button>
    </nav>
  }`,
  styles: `
    .prototype-switcher { position: fixed; bottom: 20px; left: 50%; transform: translateX(-50%); z-index: 20; display: flex; align-items: center; gap: 18px; padding: 8px; border: 1px solid #ffffff50; border-radius: 50px; background: #111827f2; color: #fff; box-shadow: 0 12px 40px #0005; font: 13px system-ui; max-width: calc(100vw - 28px); }
    span { display: grid; gap: 3px; min-width: 220px; text-align: center; } small { color: #b7c4d8; font-size: 9px; letter-spacing: .13em; } strong { font-size: 12px; font-weight: 500; }
    button { border: 1px solid #ffffff30; background: #ffffff10; color: #fff; border-radius: 50%; width: 38px; height: 38px; font-size: 20px; cursor: pointer; flex-shrink: 0; } button:hover { background: #ffffff28; } button:focus-visible { outline: 3px solid #9de7ef; outline-offset: 3px; }
    @media(max-width: 420px) { span { min-width: 185px; } .prototype-switcher { gap: 7px; } }
  `,
})
export class PrototypeSwitcherComponent {
  readonly development = isDevMode();
  readonly variants = GLASS_VARIANTS;
  readonly index = signal(GLASS_VARIANTS.findIndex(item => item.key === glassVariant()));
  constructor() {
    const update = () => this.index.set(GLASS_VARIANTS.findIndex(item => item.key === glassVariant()));
    window.addEventListener('popstate', update);
    inject(DestroyRef).onDestroy(() => window.removeEventListener('popstate', update));
  }
  cycle(delta: number): void {
    const next = (this.index() + delta + this.variants.length) % this.variants.length;
    const url = new URL(location.href);
    url.searchParams.set('variant', this.variants[next].key);
    history.replaceState(null, '', url);
    window.dispatchEvent(new PopStateEvent('popstate'));
  }
  @HostListener('document:keydown', ['$event'])
  onKey(event: KeyboardEvent): void {
    if (!this.development || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const target = event.target;
    if (target instanceof HTMLElement && (target.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"]') || target.isContentEditable)) return;
    if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
      event.preventDefault();
      this.cycle(event.key === 'ArrowLeft' ? -1 : 1);
    }
  }
}
