import { Injectable } from '@angular/core';
import { PendingPage, PendingTarget } from './bridge';

/** Read-only pages survive route teardown, scoped strictly to their account. */
@Injectable({ providedIn: 'root' })
export class PendingViews {
  private readonly accounts = new Map<string, Map<number, { page: PendingPage; readAt: Date; exceptionOffset: number }>>();

  save(page: PendingPage, readAt: Date, requestedMissing: boolean, exceptionOffset: number): void {
    let saved = this.accounts.get(page.identity.id);
    // Changed totals or a freshly missing target invalidate old queue positions.
    if (!saved || requestedMissing || [...saved.values()].some(previous => previous.page.total !== page.total)) {
      saved = new Map();
      this.accounts.set(page.identity.id, saved);
    }
    saved.set(page.offset, { page, readAt, exceptionOffset });
  }

  read(accountId: string, target: PendingTarget | null): { page: PendingPage; readAt: Date; exceptionOffset: number } | null {
    const saved = this.accounts.get(accountId);
    if (!saved) return null;
    const pages = [...saved.values()];
    return pages.find(({ page }) => !!target && page.rows.some(row => row.target.kind === target.kind && row.target.id === target.id))
      ?? pages.find(({ page }) => !!target && page.selected?.target.kind === target.kind && page.selected.target.id === target.id)
      ?? saved.get(0) ?? pages[0] ?? null;
  }

  readPage(accountId: string, offset: number): { page: PendingPage; readAt: Date; exceptionOffset: number } | null {
    return this.accounts.get(accountId)?.get(offset) ?? null;
  }

  retainAccounts(ids: ReadonlySet<string>): void {
    for (const id of this.accounts.keys()) if (!ids.has(id)) this.accounts.delete(id);
  }
}
