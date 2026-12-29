import { Fragment, useMemo, type ReactNode } from "react";
import { t } from "../i18n";
import type { UsageInfo } from "../types";

export type AccountSort =
  | "deadline_asc"
  | "deadline_desc"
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

interface AccountListProps<T extends ListedAccount> {
  accounts: T[];
  activeAccount: T | undefined;
  loading: boolean;
  error: string | null;
  renderError?: (message: string) => ReactNode;
  /** Provider named in the texts, left out for Codex. */
  label?: string;
  emptyHint: string;
  onAdd: () => void;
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
  renderCard: (account: T) => ReactNode;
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

  return [...accounts].sort((a, b) => {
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
  renderError,
  label,
  emptyHint,
  onAdd,
  searchQuery,
  onSearchChange,
  sort,
  onSortChange,
  hasExpiry = false,
  renderCard,
}: AccountListProps<T>) {
  const normalizedQuery = searchQuery?.trim().toLowerCase() ?? "";
  const shownSort = !hasExpiry && sort.startsWith("subscription") ? "deadline_asc" : sort;
  const otherAccounts = useMemo(
    () => sortAccounts(accounts.filter((account) => account !== activeAccount), shownSort),
    [accounts, activeAccount, shownSort]
  );
  const visibleOtherAccounts = otherAccounts.filter((account) =>
    matchesSearch(account, normalizedQuery)
  );
  const isActiveVisible =
    activeAccount !== undefined && matchesSearch(activeAccount, normalizedQuery);
  const accountsLabel = label ? `${label} ${t("accounts")}` : t("accounts");

  if (loading && accounts.length === 0) {
    return (
      <div className="flex flex-col items-center justify-center py-20">
        <div className="animate-spin h-10 w-10 border-2 border-gray-900 dark:border-gray-100 border-t-transparent rounded-full mb-4"></div>
        <p className="text-gray-500 dark:text-gray-400">{t("Loading")} {accountsLabel}...</p>
      </div>
    );
  }

  if (error) {
    if (renderError) return <>{renderError(error)}</>;
    return (
      <div className="text-center py-6 min-[720px]:py-16 [@media(max-height:36rem)]:py-2">
        <div className="text-red-600 dark:text-red-300 mb-2">{t("Failed to load")} {accountsLabel}</div>
        <p className="text-sm text-gray-500 dark:text-gray-400 break-words">{error}</p>
      </div>
    );
  }

  if (accounts.length === 0) {
    return (
      <div className="text-center py-6 min-[720px]:py-16 [@media(max-height:36rem)]:py-2">
        <div className="h-16 w-16 rounded-2xl bg-gray-100 dark:bg-gray-800 flex items-center justify-center mx-auto mb-4">
          <svg className="size-8 text-gray-500 dark:text-gray-400" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" aria-hidden="true">
            <circle cx="12" cy="8" r="4" />
            <path d="M4 21v-1a6 6 0 0 1 6-6h4a6 6 0 0 1 6 6v1" />
          </svg>
        </div>
        <h2 className="text-xl font-semibold text-gray-900 dark:text-gray-100 mb-2">
          {t("No accounts configured")}
        </h2>
        <p className="mx-auto mb-5 max-w-sm text-balance text-sm text-gray-500 dark:text-gray-400">{t(emptyHint)}</p>
        <button
          onClick={onAdd}
          className="px-6 py-3 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors"
        >
          {t("Add Account")}
        </button>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {normalizedQuery && !isActiveVisible && visibleOtherAccounts.length === 0 && (
        <div className="rounded-2xl border border-dashed border-gray-300 px-6 py-12 text-center dark:border-gray-700">
          <h2 className="text-base font-semibold text-gray-900 dark:text-gray-100">
            {t("No matching accounts")}
          </h2>
          <p className="mt-1 text-sm text-gray-500 dark:text-gray-400">
            {t("Try a different account name or email address.")}
          </p>
        </div>
      )}

      {searchQuery !== null && (
        <div className="relative w-full">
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
          <input
            type="search"
            value={searchQuery}
            onChange={(event) => onSearchChange(event.target.value)}
            placeholder={t("Search accounts by name or email")}
            aria-label={t("Search accounts")}
            autoFocus
            className="w-full rounded-xl border border-gray-300 bg-white py-2.5 pl-10 pr-10 text-sm text-gray-900 shadow-sm transition-colors placeholder:text-gray-400 focus:border-gray-400 focus:outline-none focus:ring-2 focus:ring-gray-200 dark:border-gray-700 dark:bg-gray-900 dark:text-gray-100 dark:placeholder:text-gray-500 dark:focus:border-gray-600 dark:focus:ring-gray-800"
          />
          {searchQuery.length > 0 && (
            <button
              type="button"
              onClick={() => onSearchChange("")}
              aria-label={t("Clear account search")}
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

      {isActiveVisible && (
        <section>
          <h2 className="text-sm font-medium text-gray-500 dark:text-gray-400 uppercase tracking-wider mb-4">
            {t("Active Account")}
          </h2>
          {renderCard(activeAccount)}
        </section>
      )}

      {visibleOtherAccounts.length > 0 && (
        <section>
          <div className="flex flex-wrap items-center justify-between gap-3 mb-4">
            <h2 className="text-sm font-medium text-gray-500 dark:text-gray-400 uppercase tracking-wider">
              {activeAccount ? t("Other Accounts") : t("Accounts")} ({
                normalizedQuery
                  ? `${visibleOtherAccounts.length}${t(" of ")}${otherAccounts.length}`
                  : otherAccounts.length
              })
            </h2>
            <div className="flex min-w-0 max-w-full items-center gap-2">
              <label htmlFor="other-accounts-sort" className="text-xs text-gray-500 dark:text-gray-400">
                {t("Sort")}
              </label>
              <div className="relative min-w-0">
                <select
                  id="other-accounts-sort"
                  value={shownSort}
                  onChange={(e) =>
                    onSortChange(e.target.value as AccountSort)
                  }
                  className="max-w-full appearance-none truncate font-sans text-xs sm:text-sm font-medium pl-3 pr-9 py-2 rounded-xl border border-gray-300 dark:border-gray-700 bg-gradient-to-b from-white to-gray-50 dark:from-gray-900 dark:to-gray-800 text-gray-700 dark:text-gray-200 shadow-sm hover:border-gray-400 dark:hover:border-gray-600 hover:shadow focus:outline-none focus:ring-2 focus:ring-gray-300 dark:focus:ring-gray-600 focus:border-gray-400 dark:focus:border-gray-600 transition-all"
                >
                  <option value="deadline_asc">{t("Reset: earliest to latest")}</option>
                  <option value="deadline_desc">{t("Reset: latest to earliest")}</option>
                  <option value="remaining_desc">
                    {t("% remaining: highest to lowest")}
                  </option>
                  <option value="remaining_asc">
                    {t("% remaining: lowest to highest")}
                  </option>
                  {hasExpiry && (
                    <>
                      <option value="subscription_asc">
                        {t("Expiry: earliest to latest")}
                      </option>
                      <option value="subscription_desc">
                        {t("Expiry: latest to earliest")}
                      </option>
                    </>
                  )}
                </select>
                <span className="pointer-events-none absolute inset-y-0 right-3 flex items-center text-gray-500 dark:text-gray-400">
                  <svg
                    className="h-4 w-4"
                    viewBox="0 0 20 20"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="2"
                  >
                    <path d="M6 8l4 4 4-4" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                </span>
              </div>
            </div>
          </div>
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            {visibleOtherAccounts.map((account) => (
              <Fragment key={account.id}>{renderCard(account)}</Fragment>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
