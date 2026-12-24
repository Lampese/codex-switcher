import { createPortal } from "react-dom";
import { SwitcherIcon } from "./SwitcherIcon";
import { Fragment, useLayoutEffect, useRef, useMemo, useState, type ReactNode } from "react";
import type { UsageInfo } from "../types";

export type AccountSort =
  | "deadline_asc"
  | "deadline_desc"
  | "weekly_desc"
  | "remaining_desc"
  | "remaining_asc"
  | "subscription_asc"
  | "subscription_desc";

interface ListedAccount {
  id: string;
  name: string;
  email: string | null;
  subscription_expires_at?: string | null;
  usage?: UsageInfo;
}

export type AccountLayout = "dashboard" | "grid" | "list";

export interface ViewOptions {
  listToolbar: HTMLDivElement | null;
  layout: AccountLayout;
  onLayoutChange: (layout: AccountLayout) => void;
  refresh: { busy: boolean; run: () => void };
  auto: { enabled: boolean; disabled: boolean; toggle: () => void };
}

export interface DashboardRow {
  expanded: boolean;
  toggle: () => void;
  chart: HTMLDivElement | null;
}

function DashboardControls({ auto, refresh }: Pick<ViewOptions, "auto" | "refresh">) {
  return (
    <div className="dash-controls">
      <div>Auto warm-up
        <button role="switch" aria-label="Auto warm-up for all accounts" aria-checked={auto.enabled}
          className="dash-toggle" disabled={auto.disabled} onClick={auto.toggle} />
      </div>
      <button className="dash-refresh" title="Refresh all usage" disabled={refresh.busy} onClick={refresh.run}>
        {refresh.busy ? "Refreshing usage…" : "Refresh all usage"}
        <SwitcherIcon name="refresh" />
      </button>
    </div>
  );
}

interface AccountListProps<T extends ListedAccount> extends ViewOptions {
  accounts: T[];
  activeAccount: T | undefined;
  loading: boolean;
  error: string | null;
  /** Provider named in the texts, left out for Codex. */
  label?: string;
  emptyHint: string;
  /** `null` while the search is closed. */
  searchQuery: string | null;
  onSearchChange: (query: string) => void;
  sort: AccountSort;
  onSortChange: (sort: AccountSort) => void;
  /** The accounts have an expiry date to sort by. */
  hasExpiry?: boolean;
  /**
   * Without a key of its own, the card of the active account stays in place and
   * shows the new account after a switch.
   */
  renderCard: (account: T, dashboard?: DashboardRow) => ReactNode;
}

function getPreferredUsedPercent(usage: UsageInfo | undefined): number | null | undefined {
  return usage?.primary_used_percent ?? usage?.secondary_used_percent;
}

function getPreferredResetsAt(usage: UsageInfo | undefined): number | null | undefined {
  return usage?.primary_resets_at ?? usage?.secondary_resets_at;
}

function matchesSearch(account: ListedAccount, normalizedQuery: string): boolean {
  if (!normalizedQuery) return true;

  return (
    account.name.toLowerCase().includes(normalizedQuery) ||
    account.email?.toLowerCase().includes(normalizedQuery) === true
  );
}

function sortAccounts<T extends ListedAccount>(accounts: T[], sort: AccountSort): T[] {
  const getResetDeadline = (resetAt: number | null | undefined) =>
    resetAt ?? Number.POSITIVE_INFINITY;

  const getSubscriptionDeadline = (expiresAt: string | null | undefined) => {
    if (!expiresAt) return null;
    const timestamp = new Date(expiresAt).getTime();
    return Number.isNaN(timestamp) ? null : timestamp;
  };

  const compareOptionalNumber = (
    aValue: number | null,
    bValue: number | null,
    direction: "asc" | "desc"
  ) => {
    if (aValue === null && bValue === null) return 0;
    if (aValue === null) return 1;
    if (bValue === null) return -1;
    return direction === "asc" ? aValue - bValue : bValue - aValue;
  };

  const getRemainingPercent = (usedPercent: number | null | undefined) => {
    if (usedPercent === null || usedPercent === undefined) {
      return Number.NEGATIVE_INFINITY;
    }
    return Math.max(0, 100 - usedPercent);
  };

  const weeklyUsed = ({ usage }: T) => {
    if (usage?.primary_window_minutes === 10080) return usage.primary_used_percent;
    if (usage?.secondary_window_minutes === 10080) return usage.secondary_used_percent;
    return null;
  };

  return [...accounts].sort((a, b) => {
    if (sort === "weekly_desc") {
      const diff = compareOptionalNumber(weeklyUsed(a), weeklyUsed(b), "asc");
      if (diff !== 0) return diff;
    }
    if (
      sort === "subscription_asc" ||
      sort === "subscription_desc"
    ) {
      const subscriptionDiff = compareOptionalNumber(
        getSubscriptionDeadline(a.subscription_expires_at),
        getSubscriptionDeadline(b.subscription_expires_at),
        sort === "subscription_asc" ? "asc" : "desc"
      );
      if (subscriptionDiff !== 0) return subscriptionDiff;

      const deadlineDiff =
        getResetDeadline(getPreferredResetsAt(a.usage)) -
        getResetDeadline(getPreferredResetsAt(b.usage));
      if (deadlineDiff !== 0) return deadlineDiff;

      const remainingDiff =
        getRemainingPercent(getPreferredUsedPercent(b.usage)) -
        getRemainingPercent(getPreferredUsedPercent(a.usage));
      if (remainingDiff !== 0) return remainingDiff;

      return a.name.localeCompare(b.name);
    }

    if (sort === "deadline_asc" || sort === "deadline_desc") {
      const deadlineDiff =
        getResetDeadline(getPreferredResetsAt(a.usage)) -
        getResetDeadline(getPreferredResetsAt(b.usage));
      if (deadlineDiff !== 0) {
        return sort === "deadline_asc" ? deadlineDiff : -deadlineDiff;
      }
      const remainingDiff =
        getRemainingPercent(getPreferredUsedPercent(b.usage)) -
        getRemainingPercent(getPreferredUsedPercent(a.usage));
      if (remainingDiff !== 0) return remainingDiff;
      return a.name.localeCompare(b.name);
    }

    const remainingDiff =
      getRemainingPercent(getPreferredUsedPercent(b.usage)) -
      getRemainingPercent(getPreferredUsedPercent(a.usage));
    if (sort === "remaining_desc" && remainingDiff !== 0) {
      return remainingDiff;
    }
    if (sort === "remaining_asc" && remainingDiff !== 0) {
      return -remainingDiff;
    }
    const deadlineDiff =
      getResetDeadline(getPreferredResetsAt(a.usage)) -
      getResetDeadline(getPreferredResetsAt(b.usage));
    if (deadlineDiff !== 0) return deadlineDiff;
    return a.name.localeCompare(b.name);
  });
}

/** The accounts of a provider, the active one first. */
export function AccountList<T extends ListedAccount>({
  accounts,
  activeAccount,
  loading,
  error,
  label,
  emptyHint,
  listToolbar,
  searchQuery,
  onSearchChange,
  sort,
  onSortChange,
  hasExpiry = false,
  layout,
  onLayoutChange,
  auto,
  refresh,
  renderCard,
}: AccountListProps<T>) {
  const [picked, setPicked] = useState<string | null | undefined>();
  const [chart, setChart] = useState<HTMLDivElement | null>(null);
  const normalizedQuery = searchQuery?.trim().toLowerCase() ?? "";
  const shownSort = !hasExpiry && sort.startsWith("subscription") ? "deadline_asc" : sort;
  const otherAccounts = useMemo(
    () => sortAccounts(accounts.filter((account) => account !== activeAccount), shownSort),
    [accounts, activeAccount, shownSort]
  );
  const matches = (account: T) => matchesSearch(account, normalizedQuery);
  const visibleOtherAccounts = otherAccounts.filter(matches);
  const isActiveVisible = activeAccount !== undefined && matches(activeAccount);
  const visible = isActiveVisible ? [activeAccount, ...visibleOtherAccounts] : visibleOtherAccounts;
  const selected = picked === null ? null : visible.find((a) => a.id === picked) ?? visible[0];
  const dashboard = layout === "dashboard";
  const row = (account: T): DashboardRow | undefined => dashboard ? {
    expanded: selected === account,
    toggle: () => setPicked(account === selected ? null : account.id),
    chart: selected === account ? chart : null,
  } : undefined;
  const accountsLabel = label ? `${label} accounts` : "accounts";

  const menu = useRef<HTMLDetailsElement>(null);
  const stack = useRef<HTMLDivElement>(null);
  const positions = useRef<Map<Element, DOMRect> | null>(null);
  function closeMenu() {
    if (!menu.current) return;
    menu.current.open = false;
    menu.current.querySelector("summary")?.focus({ preventScroll: true });
  }
  function changeLayout(next: AccountLayout) {
    closeMenu();
    onLayoutChange(next);
  }
  function changeSort(next: AccountSort) {
    if (stack.current && next !== sort && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      const area = stack.current.getBoundingClientRect();
      positions.current = new Map();
      for (const card of Array.from(stack.current.children)) {
        const rect = card.getBoundingClientRect();
        if (rect.bottom > area.top && rect.top < area.bottom) positions.current.set(card, rect);
      }
    }
    onSortChange(next);
  }
  useLayoutEffect(() => {
    positions.current?.forEach((before, card) => {
      const after = card.getBoundingClientRect();
      const dx = before.x - after.x, dy = before.y - after.y;
      if (dx || dy) card.animate([{ translate: dx + "px " + dy + "px" }, { translate: "0 0" }],
        { duration: 200, easing: "ease-out" });
    });
    positions.current = null;
  }, [sort]);

  if (loading && accounts.length === 0) {
    return (
      <div className="flex flex-col items-center justify-center py-20">
        <div className="animate-spin h-10 w-10 border-2 border-gray-900 dark:border-gray-100 border-t-transparent rounded-full mb-4"></div>
        <p className="text-gray-500 dark:text-gray-400">Loading {accountsLabel}...</p>
      </div>
    );
  }

  if (error) {
    return (
      <div className="text-center py-20">
        <div className="text-red-600 dark:text-red-300 mb-2">Failed to load {accountsLabel}</div>
        <p className="text-sm text-gray-500 dark:text-gray-400">{error}</p>
      </div>
    );
  }

  if (accounts.length === 0) {
    return (
      <div className="provider-empty text-center">
        <h2 className="text-xl font-semibold text-gray-900 dark:text-gray-100 mb-2">
          No {accountsLabel} yet
        </h2>
        <p className="text-gray-500 dark:text-gray-400 mb-6">{emptyHint}</p>

      </div>
    );
  }

  return (
    <div className="sw-accounts">
      {listToolbar && createPortal(<>
      <details ref={menu} className="dash-view" onBlur={e => {
        if (!e.currentTarget.contains(e.relatedTarget)) e.currentTarget.open = false;
      }} onKeyDown={e => { if (e.key === "Escape") closeMenu(); }}>
        <summary title="View and sort" aria-label="View and sort"><SwitcherIcon name="view" /></summary>
        <div className="sw-filters">
          <select
            id="other-accounts-sort"
            value={shownSort}
            onChange={(e) =>
              changeSort(e.target.value as AccountSort)
            }
            aria-label="Sort other accounts"
          >
            <option value="deadline_asc">Reset soonest</option>
            <option value="deadline_desc">Reset latest</option>
            <option value="remaining_desc">
              Most left
            </option>
            <option value="remaining_asc">
              Least left
            </option>
            <option value="weekly_desc">Weekly left ↓</option>
            {hasExpiry && (
              <>
                <option value="subscription_asc">
                  Expires first
                </option>
                <option value="subscription_desc">
                  Expires last
                </option>
              </>
            )}
          </select>
          <div className="sw-segment" role="group" aria-label="Account layout">
            <button title="Dashboard" aria-pressed={dashboard} onClick={() => changeLayout("dashboard")}><SwitcherIcon name="dashboard" /></button>
            <button title="Grid" aria-pressed={layout === "grid"} onClick={() => changeLayout("grid")}><SwitcherIcon name="grid" /></button>
            <button title="List" aria-pressed={layout === "list"} onClick={() => changeLayout("list")}><SwitcherIcon name="list" /></button>
          </div>
        </div>
      </details>
          {searchQuery !== null && (
            <div className="dash-search relative w-full ">
              <span className="pointer-events-none absolute inset-y-0 left-3 flex items-center text-gray-400 dark:text-gray-500">
                <svg
                  className="h-4 w-4"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  aria-hidden="true"
                >
                  <circle cx="11" cy="11" r="7" />
                  <path d="m20 20-3.5-3.5" strokeLinecap="round" />
                </svg>
              </span>
              {normalizedQuery && <small>{visible.length} of {accounts.length}</small>}
              <input
                type="search"
                value={searchQuery}
                onChange={(event) => onSearchChange(event.target.value)}
                placeholder="Search accounts"
                onKeyDown={e => { if (e.key === "Escape") document.querySelector<HTMLButtonElement>('[title="Hide account search"]')?.click(); }}
                aria-label="Search accounts"
                autoFocus
                className="w-full rounded-xl border border-gray-300 bg-white py-2.5 pl-10 pr-10 text-sm text-gray-900 shadow-sm transition-colors placeholder:text-gray-400 focus:border-gray-400 focus:outline-none focus:ring-2 focus:ring-gray-200 dark:border-gray-700 dark:bg-gray-900 dark:text-gray-100 dark:placeholder:text-gray-500 dark:focus:border-gray-600 dark:focus:ring-gray-800"
              />
              {searchQuery.length > 0 && (
                <button
                  type="button"
                  onClick={() => onSearchChange("")}
                  aria-label="Clear account search"
                  className="absolute inset-y-0 right-2 flex items-center px-2 text-gray-400 transition-colors hover:text-gray-700 dark:text-gray-500 dark:hover:text-gray-200"
                >
                  <svg
                    className="h-4 w-4"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="2"
                    aria-hidden="true"
                  >
                    <path d="m8 8 8 8M16 8l-8 8" strokeLinecap="round" />
                  </svg>
                </button>
              )}
            </div>
          )}

      </>, listToolbar)}
      <div className={dashboard ? "dash-board" : undefined} data-interactive={picked !== undefined}>
        <div className={dashboard ? "dash-accounts" : undefined}>
          <div ref={stack} className={dashboard ? "dash-stack" : layout === "list" ? "sw-list" : "sw-grid"}
            tabIndex={dashboard ? 0 : undefined} aria-label="Accounts" role="region">
            {normalizedQuery && !isActiveVisible && visibleOtherAccounts.length === 0 && (
              <div className="rounded-2xl border border-dashed border-gray-300 px-6 py-12 text-center dark:border-gray-700">
                <h2 className="text-base font-semibold text-gray-900 dark:text-gray-100">
                  No matching accounts
                </h2>
                <p className="mt-1 text-sm text-gray-500 dark:text-gray-400">
                  Try a different account name or email address.
                </p>
              </div>
            )}
            {isActiveVisible && renderCard(activeAccount, row(activeAccount))}
            {visibleOtherAccounts.map((account) => (
              <Fragment key={account.id}>{renderCard(account, row(account))}</Fragment>
            ))}
          </div>
        </div>
        {dashboard && (
          <aside className="dash-overview">
            <div className="dash-stats" ref={setChart}>
              {(!selected || !hasExpiry) && <>
                <h2>Usage</h2>
                <p>{!selected ? "Expand an account to see usage." : "Daily token history is available for ChatGPT accounts only."}</p>
              </>}
            </div>
            <DashboardControls auto={auto} refresh={refresh} />
          </aside>
        )}
      </div>
    </div>
  );
}
