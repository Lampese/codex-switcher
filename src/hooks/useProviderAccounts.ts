import { useState, useEffect, useCallback, useRef } from "react";
import type {
  ExternalProvider,
  KillProviderProcessesResult,
  ProviderAccountInfo,
  ProviderAccountWithUsage,
  ProviderProcessInfo,
  ProviderWarmupSummary,
  UsageInfo,
  WarmupOutcome,
} from "../types";
import { readCarryChats } from "../lib/claudeChats";
import { keepProcessInfo } from "../lib/processInfo";
import { invokeBackend, isTauriRuntime } from "../lib/platform";
import { createUsageReader, keepValidUsage } from "../lib/usageSchedule";

/** While the tab is open: how often to look for new accounts and for quotas that are due. */
const DISCOVERY_INTERVAL_MS = 30_000;
/** Sent by the tray after it switched an account. */
export const PROVIDER_ACCOUNTS_CHANGED_EVENT = "provider-accounts-changed";

export function useProviderAccounts(provider: ExternalProvider | null) {
  const [accounts, setAccounts] = useState<ProviderAccountWithUsage[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [processInfo, setProcessInfo] = useState<ProviderProcessInfo | null>(null);
  const accountsRef = useRef<ProviderAccountWithUsage[]>([]);
  // An answer counts only while its provider is shown, a list also only when no
  // newer one was asked for.
  const providerRef = useRef(provider);
  providerRef.current = provider;
  const listRequestRef = useRef(0);
  const processRequestRef = useRef(0);
  const shownProcessRequestRef = useRef(0);
  const [claudeUsage] = useState(() =>
    createUsageReader((accountId) =>
      invokeBackend<UsageInfo>("provider_get_usage", { provider: "claude", accountId })
    )
  );

  useEffect(() => {
    accountsRef.current = accounts;
  }, [accounts]);

  const buildUsageError = useCallback(
    (accountId: string, message: string, planType: string | null): UsageInfo => ({
      account_id: accountId,
      plan_type: planType,
      primary_used_percent: null,
      primary_window_minutes: null,
      primary_resets_at: null,
      secondary_used_percent: null,
      secondary_window_minutes: null,
      secondary_resets_at: null,
      windows: null,
      has_credits: null,
      unlimited_credits: null,
      credits_balance: null,
      error: message,
    }),
    []
  );

  const readUsage = useCallback(
    (accountId: string, isFresh: boolean) =>
      provider === "claude"
        ? claudeUsage.read(accountId, isFresh)
        : invokeBackend<UsageInfo>("provider_get_usage", { provider, accountId }),
    [claudeUsage, provider]
  );

  const fetchAccounts = useCallback(async () => {
    if (!provider) return [];
    // A call left over from another tab must not outdate this tab's requests.
    const request =
      providerRef.current === provider ? ++listRequestRef.current : null;
    const list = await invokeBackend<ProviderAccountInfo[]>("provider_list_accounts", {
      provider,
    });
    if (request === listRequestRef.current && providerRef.current === provider) {
      setAccounts((prev) => {
        const known = new Map(prev.map((a) => [a.id, a]));
        return list.map((a) => ({
          ...a,
          usage: known.get(a.id)?.usage,
          usageLoading: known.get(a.id)?.usageLoading,
        }));
      });
    }
    return list;
  }, [provider]);

  const loadAccounts = useCallback(async () => {
    try {
      setLoading(true);
      setError(null);
      return await fetchAccounts();
    } catch (err) {
      if (providerRef.current === provider) {
        setError(err instanceof Error ? err.message : String(err));
      }
      return [];
    } finally {
      if (providerRef.current === provider) setLoading(false);
    }
  }, [fetchAccounts, provider]);

  const syncAccountsSilently = useCallback(async () => {
    // Best effort: the accounts shown stay as they are
    await fetchAccounts().catch(() => {});
  }, [fetchAccounts]);

  const refreshSingleUsage = useCallback(
    async (accountId: string) => {
      if (!provider) return null;
      setAccounts((prev) =>
        prev.map((a) => (a.id === accountId ? { ...a, usageLoading: true } : a))
      );
      try {
        const usage = await readUsage(accountId, true);
        setAccounts((prev) =>
          prev.map((a) =>
            a.id === accountId
              ? {
                  ...a,
                  plan_type: usage.plan_type ?? a.plan_type,
                  usage,
                  usageLoading: false,
                }
              : a
          )
        );
        await syncAccountsSilently();
        return usage;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setAccounts((prev) =>
          prev.map((a) =>
            a.id === accountId
              ? {
                  ...a,
                  usage: buildUsageError(accountId, message, a.plan_type ?? null),
                  usageLoading: false,
                }
              : a
          )
        );
        void syncAccountsSilently();
        throw err;
      }
    },
    [buildUsageError, provider, readUsage, syncAccountsSilently]
  );

  /** Returns whether every account's quota could be read. */
  const refreshUsage = useCallback(
    async (
      list?: ProviderAccountInfo[] | ProviderAccountWithUsage[],
      isAutomatic = false
    ) => {
      if (!provider) return false;
      const targets = list ?? accountsRef.current;
      if (targets.length === 0) return false;

      const shown = (before: UsageInfo | undefined, after: UsageInfo) =>
        isAutomatic ? keepValidUsage(before, after, Date.now()) : after;
      const targetIds = new Set(targets.map((a) => a.id));
      setAccounts((prev) =>
        prev.map((a) => (targetIds.has(a.id) ? { ...a, usageLoading: true } : a))
      );

      const results = await Promise.all(
        targets.map(async (account) => {
          try {
            const usage = await readUsage(account.id, !isAutomatic);
            setAccounts((prev) =>
              prev.map((a) =>
                a.id === account.id
                  ? {
                      ...a,
                      plan_type: usage.plan_type ?? a.plan_type,
                      usage: shown(a.usage, usage),
                      usageLoading: false,
                    }
                  : a
              )
            );
            return !usage.error;
          } catch (err) {
            const message = err instanceof Error ? err.message : String(err);
            setAccounts((prev) =>
              prev.map((a) =>
                a.id === account.id
                  ? {
                      ...a,
                      usage: shown(
                        a.usage,
                        buildUsageError(account.id, message, a.plan_type ?? null)
                      ),
                      usageLoading: false,
                    }
                  : a
              )
            );
            return false;
          }
        })
      );
      if (providerRef.current === provider) await syncAccountsSilently();
      return results.every(Boolean);
    },
    [buildUsageError, provider, readUsage, syncAccountsSilently]
  );

  const checkProcesses = useCallback(async () => {
    if (!provider) return null;
    const request = ++processRequestRef.current;
    try {
      const info = await invokeBackend<ProviderProcessInfo>(
        "provider_check_processes",
        { provider }
      );
      // A newer check may still fail, so only a newer answer outdates this one
      if (request > shownProcessRequestRef.current && providerRef.current === provider) {
        shownProcessRequestRef.current = request;
          setProcessInfo((prev) => keepProcessInfo(prev, info));
      }
      return info;
    } catch (err) {
      console.error(`Failed to check ${provider} processes:`, err);
      return null;
    }
  }, [provider]);

  const killProcesses = useCallback(
    async (forceClose = false) => {
      if (!provider) {
        return { targeted_count: 0, killed_pids: [], failed_pids: [] };
      }
      const result = await invokeBackend<KillProviderProcessesResult>(
        "provider_kill_processes",
        { provider, forceClose }
      );
      await checkProcesses();
      return result;
    },
    [checkProcesses, provider]
  );

  /** With `isIntactRequired` the app stays closed while a cut-off switch cannot be undone. */
  const openApp = useCallback(async (isIntactRequired = false) => {
    if (!provider) return;
    await invokeBackend("provider_open_app", { provider, isIntactRequired });
    setTimeout(() => {
      void checkProcesses();
    }, 1500);
  }, [checkProcesses, provider]);

  const importCurrent = useCallback(
    async (name: string, isDesktopExpected = false) => {
      if (!provider) throw new Error("No provider selected");
      const created = await invokeBackend<ProviderAccountInfo>(
        "provider_import_current",
        { provider, name, isDesktopExpected }
      );
      await loadAccounts();
      void refreshSingleUsage(created.id).catch(() => {});
      return created;
    },
    [loadAccounts, provider, refreshSingleUsage]
  );

  const importFromFile = useCallback(
    async (path: string, name: string) => {
      if (!provider) throw new Error("No provider selected");
      const created = await invokeBackend<ProviderAccountInfo>(
        "provider_import_file",
        { provider, path, name }
      );
      await loadAccounts();
      void refreshSingleUsage(created.id).catch(() => {});
      return created;
    },
    [loadAccounts, provider, refreshSingleUsage]
  );

  /** Returns what did not switch, if anything. */
  const switchAccount = useCallback(
    async (accountId: string) => {
      if (!provider) return null;
      const note = await invokeBackend<string | null>("provider_switch_account", {
        provider,
        accountId,
        carryChats: readCarryChats(),
      });
      await loadAccounts();
      return note;
    },
    [loadAccounts, provider]
  );

  const clearAuth = useCallback(async () => {
    if (!provider) throw new Error("No provider selected");
    await invokeBackend("provider_clear_auth", { provider });
    await loadAccounts();
  }, [loadAccounts, provider]);

  const deleteAccount = useCallback(
    async (accountId: string) => {
      if (!provider) return;
      await invokeBackend("provider_delete_account", { provider, accountId });
      await loadAccounts();
    },
    [loadAccounts, provider]
  );

  const renameAccount = useCallback(
    async (accountId: string, newName: string) => {
      if (!provider) return;
      await invokeBackend("provider_rename_account", {
        provider,
        accountId,
        newName,
      });
      await loadAccounts();
    },
    [loadAccounts, provider]
  );

  const warmupAccount = useCallback(
    async (accountId: string) => {
      if (!provider) throw new Error("No provider selected");
      const outcome = await invokeBackend<WarmupOutcome>("provider_warmup_account", {
        provider,
        accountId,
      });
      await refreshSingleUsage(accountId).catch(() => {});
      return outcome;
    },
    [provider, refreshSingleUsage]
  );

  const warmupAllAccounts = useCallback(async () => {
    if (!provider) {
      return {
        total_accounts: 0,
        warmed_accounts: 0,
        failed_account_ids: [],
        unconfirmed_accounts: 0,
        skipped_accounts: 0,
      };
    }
    const summary = await invokeBackend<ProviderWarmupSummary>("provider_warmup_all_accounts", {
      provider,
    });
    if (summary.warmed_accounts > 0) {
      void refreshUsage();
    }
    return summary;
  }, [provider, refreshUsage]);

  useEffect(() => {
    if (!provider) {
      setAccounts([]);
      setProcessInfo(null);
      setError(null);
      setLoading(false);
      return;
    }

    setAccounts([]);
    setProcessInfo(null);
    // A list that arrives after the tab was left starts no quota reads
    let isLeft = false;
    void loadAccounts().then((list) => {
      if (isLeft) return;
      const known = new Map(
        provider === "claude" ? list.map((a) => [a.id, claudeUsage.last(a.id)]) : []
      );
      setAccounts((prev) => prev.map((a) => ({ ...a, usage: a.usage ?? known.get(a.id) })));
      const due = list.filter((a) => !known.get(a.id) || claudeUsage.isDue(a.id));
      if (due.length > 0) void refreshUsage(due, true);
    });
    void checkProcesses();
    const procInterval = setInterval(() => {
      void checkProcesses();
    }, 5000);
    const discoveryInterval =
      provider === "claude"
        ? setInterval(() => {
            void fetchAccounts()
              .then((list) => {
                if (isLeft) return;
                return refreshUsage(list.filter((a) => claudeUsage.isDue(a.id)), true);
              })
              .catch(() => {});
          }, DISCOVERY_INTERVAL_MS)
        : undefined;
    return () => {
      isLeft = true;
      clearInterval(procInterval);
      clearInterval(discoveryInterval);
    };
  }, [checkProcesses, claudeUsage, fetchAccounts, loadAccounts, provider, refreshUsage]);

  useEffect(() => {
    if (!provider || !isTauriRuntime()) return;
    const stopped = import("@tauri-apps/api/event").then(({ listen }) =>
      listen(PROVIDER_ACCOUNTS_CHANGED_EVENT, () => void syncAccountsSilently())
    );
    return () => void stopped.then((stop) => stop()).catch(() => {});
  }, [provider, syncAccountsSilently]);

  return {
    accounts,
    loading,
    error,
    processInfo,
    loadAccounts,
    refreshUsage,
    refreshSingleUsage,
    checkProcesses,
    killProcesses,
    openApp,
    importCurrent,
    importFromFile,
    switchAccount,
    clearAuth,
    deleteAccount,
    renameAccount,
    warmupAccount,
    warmupAllAccounts,
  };
}
