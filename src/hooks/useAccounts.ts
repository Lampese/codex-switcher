import { useState, useEffect, useCallback, useRef } from "react";
import type {
  AccountInfo,
  UsageInfo,
  AccountWithUsage,
  WarmupSummary,
  ImportAccountsSummary,
} from "../types";
import { invokeBackend, isTauriRuntime, type FileSource } from "../lib/platform";
import {
  applyAccountMetadata, automaticUsageAccounts, createAccountCatalogue, createAccountUsageReader,
  type AuthFailureObservation, type AutoSwitchPool, type ReadUsage,
} from "../lib/quotaAutoSwitch";

export function useAccounts(
  automaticUsagePool?: AutoSwitchPool,
  authFailureObservation?: AuthFailureObservation,
) {
  const [accounts, setAccounts] = useState<AccountWithUsage[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const accountsRef = useRef<AccountWithUsage[]>([]);
  const automaticUsagePoolRef = useRef(automaticUsagePool);
  automaticUsagePoolRef.current = automaticUsagePool;
  const authFailureObservationRef = useRef(authFailureObservation);
  authFailureObservationRef.current = automaticUsagePool ? authFailureObservation : undefined;
  const [catalogue] = useState(createAccountCatalogue);
  const metadataRefreshInFlightRef = useRef(new Set<string>());
  // Orders login starts and cancels, so a late cancel never stops a newer login.
  // Kept here because the login dialog is remounted each time it closes.
  const oauthOrderRef = useRef<Promise<unknown>>(Promise.resolve());
  const usageReader = useRef<ReadUsage | null>(null);
  const accountsLoadSequence = useRef(0);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const maxConcurrentUsageRequests = 10;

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
      has_credits: null,
      unlimited_credits: null,
      credits_balance: null,
      error: message,
    }),
    []
  );

  // Push freshly polled usage down to the tray (single poller feeds the tray menu).
  const reportUsageToTray = useCallback((usages: UsageInfo[]) => {
    if (!isTauriRuntime() || usages.length === 0) return;
    void invokeBackend("report_usage", { usages }).catch(() => {});
  }, []);

  const runWithConcurrency = useCallback(
    async <T,>(
      items: T[],
      worker: (item: T) => Promise<void>,
      concurrency: number
    ) => {
      if (items.length === 0) return;
      const limit = Math.min(Math.max(concurrency, 1), items.length);
      let index = 0;
      const runners = Array.from({ length: limit }, async () => {
        while (true) {
          const current = index++;
          if (current >= items.length) return;
          await worker(items[current]);
        }
      });
      await Promise.allSettled(runners);
    },
    []
  );

  const loadAccounts = useCallback(async (preserveUsage = false) => {
    const sequence = ++accountsLoadSequence.current;
    try {
      setLoading(true);
      setError(null);
      const accountList = await invokeBackend<AccountInfo[]>("list_accounts");
      if (sequence !== accountsLoadSequence.current || !mounted.current) return [];
      for (const removed of catalogue.replace(accountList)) automaticUsagePoolRef.current?.delete(removed);
      const authFailure = authFailureObservationRef.current;
      const source = authFailure?.current;
      if (authFailure && source && catalogue.current(source.accountId)?.credential_revision !== source.credentialRevision) {
        authFailure.current = null;
      }

      if (preserveUsage) {
        // Preserve existing usage data when just updating account info
        setAccounts((prev) => {
          const usageMap = new Map(
            prev.map((a) => [a.id, a])
          );
          return accountList.map((account) => {
            const previous = usageMap.get(account.id);
            const sameLogin = previous?.credential_revision === account.credential_revision;
            return { ...account, usage: sameLogin ? previous?.usage : undefined,
              usageLoading: sameLogin && previous?.usageLoading };
          });
        });
      } else {
        setAccounts(accountList.map((a) => ({ ...a, usageLoading: false })));
      }
      return accountList;
    } catch (err) {
      if (sequence === accountsLoadSequence.current && mounted.current) {
        setError(err instanceof Error ? err.message : String(err));
      }
      return [];
    } finally {
      if (sequence === accountsLoadSequence.current && mounted.current) setLoading(false);
    }
  }, [catalogue]);

  const refreshMetadata = useCallback(
    async (
      accountList?: AccountInfo[] | AccountWithUsage[]
    ) => {
      const list = accountList ?? accountsRef.current;
      const metadataKey = (account: AccountInfo) => JSON.stringify([account.id, account.credential_revision]);
      const dueAccounts = list.filter(
        account => !metadataRefreshInFlightRef.current.has(metadataKey(account))
      );

      // Mark attempts before starting requests so overlapping refresh cycles
      // cannot issue duplicate metadata calls for the same account.
      dueAccounts.forEach((account) => {
        metadataRefreshInFlightRef.current.add(metadataKey(account));
      });

      await runWithConcurrency(
        dueAccounts,
        async (account) => {
          try {
            const removed = catalogue.removalVersion(account.id);
            const metadata = await invokeBackend<AccountInfo>("refresh_account_metadata", {
              accountId: account.id,
            });
            if (!mounted.current || removed !== catalogue.removalVersion(account.id)) return;
            setAccounts(prev => removed === catalogue.removalVersion(account.id)
              ? prev.map(item => applyAccountMetadata(item, account, metadata)) : prev);
          } catch (err) {
            console.warn("Failed to refresh account metadata:", err);
          } finally {
            metadataRefreshInFlightRef.current.delete(metadataKey(account));
          }
        },
        maxConcurrentUsageRequests
      );
    },
    [catalogue, maxConcurrentUsageRequests, runWithConcurrency]
  );

  if (!usageReader.current) {
    const updateUsage = (
      account: AccountInfo,
      current: () => boolean,
      changes: Pick<AccountWithUsage, "usage" | "usageLoading">,
    ) => {
      setAccounts(prev => prev.map(item => current()
        && item.id === account.id && item.credential_revision === account.credential_revision
          ? { ...item, ...changes } : item));
    };
    usageReader.current = createAccountUsageReader({
      context: () => ({
        pool: automaticUsagePoolRef.current, observation: authFailureObservationRef.current,
        mounted: mounted.current,
      }),
      resolveAccount: catalogue.current,
      removalVersion: catalogue.removalVersion,
      fromError: (account, error) => buildUsageError(
        account.id, error instanceof Error ? error.message : String(error), account.plan_type,
      ),
      started: (account, current) => updateUsage(account, current, { usageLoading: true }),
      published: (account, usage, current) => {
        updateUsage(account, current, { usage, usageLoading: false });
        reportUsageToTray([usage]);
      },
      discarded: (account, current, clearUsage) => updateUsage(account, current,
        clearUsage ? { usage: undefined, usageLoading: false } : { usageLoading: false }),
    });
  }
  const pollUsage = usageReader.current;

  const refreshUsage = useCallback(async (
    accountList?: AccountInfo[],
    options?: { refreshMetadata?: boolean },
  ) => {
    const list = accountList ?? accountsRef.current;
    const metadataPromise = options?.refreshMetadata ? refreshMetadata(list) : Promise.resolve();
    await runWithConcurrency(list, async account => {
      await pollUsage(account, invokeBackend, () => false, false);
    }, maxConcurrentUsageRequests);
    await metadataPromise;
  }, [maxConcurrentUsageRequests, pollUsage, refreshMetadata, runWithConcurrency]);

  const refreshSingleUsage = useCallback(async (
    accountId: string,
    options?: { refreshMetadata?: boolean },
  ) => {
    const account = accountsRef.current.find(item => item.id === accountId);
    if (!account) throw new Error("Account no longer exists");
    const metadataPromise = options?.refreshMetadata ? refreshMetadata([account]) : Promise.resolve();
    const reading = await pollUsage(account, invokeBackend, () => false, false);
    await metadataPromise;
    if (!reading?.current()) throw new Error("A newer usage check replaced this result");
    return reading.usage;
  }, [pollUsage, refreshMetadata]);

  const warmupAccount = useCallback(async (accountId: string, passive = false) => {
    try {
      await invokeBackend("warmup_account", { accountId, passive });
    } catch (err) {
      console.error("Failed to warm up account:", err);
      throw err;
    }
  }, []);

  const warmupAllAccounts = useCallback(async () => {
    try {
      return await invokeBackend<WarmupSummary>("warmup_all_accounts");
    } catch (err) {
      console.error("Failed to warm up all accounts:", err);
      throw err;
    }
  }, []);

  const switchAccount = useCallback(
    async (accountId: string) => {
      await invokeBackend("switch_account", { accountId });
      await loadAccounts(true);
    },
    [loadAccounts]
  );

  const deleteAccount = useCallback(
    async (accountId: string) => {
      try {
        await invokeBackend("delete_account", { accountId });
        catalogue.remove(accountId);
        automaticUsagePoolRef.current?.delete(accountId);
        const authFailure = authFailureObservationRef.current;
        if (authFailure?.current?.accountId === accountId) authFailure.current = null;
        // Account activation can change while deletion is in flight. Re-read
        // backend metadata without discarding the latest cached usage.
        await loadAccounts(true);
      } catch (err) {
        throw err;
      }
    },
    [catalogue, loadAccounts]
  );

  const renameAccount = useCallback(
    async (accountId: string, newName: string) => {
      try {
        await invokeBackend("rename_account", { accountId, newName });
        await loadAccounts(true); // Preserve usage data
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts]
  );

  const importFromFile = useCallback(
    async (source: FileSource, name: string) => {
      try {
        if (typeof source === "string") {
          await invokeBackend<AccountInfo>("add_account_from_file", { path: source, name });
        } else {
          const contents = await source.text();
          await invokeBackend<AccountInfo>("add_account_from_auth_json_text", {
            name,
            contents,
          });
        }
        const accountList = await loadAccounts();
        await refreshUsage(accountList);
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts, refreshUsage]
  );

  const startOAuthLogin = useCallback(async (accountName: string, reauthAccountId?: string) => {
    try {
      const start = oauthOrderRef.current.then(() =>
        invokeBackend<{ auth_url: string; callback_port: number }>("start_login", {
          accountName,
          reauthAccountId,
        })
      );
      oauthOrderRef.current = start.catch(() => {});
      return await start;
    } catch (err) {
      throw err;
    }
  }, []);

  const completeOAuthLogin = useCallback(async () => {
    try {
      const account = await invokeBackend<AccountInfo>("complete_login");
      // The login is saved: let the dialog close instead of still offering Cancel.
      void loadAccounts().then(refreshUsage).catch(() => {});
      return account;
    } catch (err) {
      throw err;
    }
  }, [loadAccounts, refreshUsage]);

  const exportAccountsSlimText = useCallback(async () => {
    try {
      return await invokeBackend<string>("export_accounts_slim_text");
    } catch (err) {
      throw err;
    }
  }, []);

  const importAccountsSlimText = useCallback(
    async (payload: string) => {
      try {
        const summary = await invokeBackend<ImportAccountsSummary>("import_accounts_slim_text", {
          payload,
        });
        const accountList = await loadAccounts();
        await refreshUsage(accountList);
        return summary;
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts, refreshUsage]
  );

  const exportAccountsFullEncryptedFile = useCallback(
    async (path: string) => {
      try {
        await invokeBackend("export_accounts_full_encrypted_file", { path });
      } catch (err) {
        throw err;
      }
    },
    []
  );

  const importAccountsFullEncryptedFile = useCallback(
    async (path: string) => {
      try {
        const summary = await invokeBackend<ImportAccountsSummary>(
          "import_accounts_full_encrypted_file",
          { path }
        );
        const accountList = await loadAccounts();
        await refreshUsage(accountList);
        return summary;
      } catch (err) {
        throw err;
      }
    },
    [loadAccounts, refreshUsage]
  );

  const cancelOAuthLogin = useCallback(async () => {
    const cancel = oauthOrderRef.current
      .then(() => invokeBackend("cancel_login"))
      .catch((err) => console.error("Failed to cancel login:", err));
    oauthOrderRef.current = cancel;
    await cancel;
  }, []);

  const loadMaskedAccountIds = useCallback(async () => {
    try {
      return await invokeBackend<string[]>("get_masked_account_ids");
    } catch (err) {
      console.error("Failed to load masked account IDs:", err);
      return [];
    }
  }, []);

  const saveMaskedAccountIds = useCallback(async (ids: string[]) => {
    try {
      await invokeBackend("set_masked_account_ids", { ids });
    } catch (err) {
      console.error("Failed to save masked account IDs:", err);
    }
  }, []);

  useEffect(() => {
    loadAccounts().then((accountList) => {
      void refreshUsage(accountList);
      // Populate live expiry immediately. The native background process keeps
      // its cache current while a desktop webview is hidden or suspended.
      void refreshMetadata(accountList);
    });
    
    // Auto-refresh usage every 60 seconds (same as official Codex CLI)
    const usageInterval = setInterval(() => {
      const list = automaticUsageAccounts(accountsRef.current, automaticUsagePoolRef.current);
      refreshUsage(list).catch(() => {});
    }, 60000);

    const metadataInterval = !isTauriRuntime()
      ? setInterval(() => {
          refreshMetadata().catch(() => {});
        }, 6 * 60 * 60 * 1000)
      : undefined;
    
    return () => {
      clearInterval(usageInterval);
      if (metadataInterval !== undefined) clearInterval(metadataInterval);
    };
  }, [loadAccounts, refreshMetadata, refreshUsage]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;

    void (async () => {
      if (!("__TAURI_INTERNALS__" in window)) return;
      const { listen } = await import("@tauri-apps/api/event");
      unlisten = await listen("accounts-changed", () => {
        void loadAccounts(true);
      });
    })();

    return () => unlisten?.();
  }, [loadAccounts]);

  return {
    accounts,
    loading,
    error,
    loadAccounts,
    refreshUsage,
    refreshSingleUsage,
    pollUsage,
    warmupAccount,
    warmupAllAccounts,
    switchAccount,
    deleteAccount,
    renameAccount,
    importFromFile,
    exportAccountsSlimText,
    importAccountsSlimText,
    exportAccountsFullEncryptedFile,
    importAccountsFullEncryptedFile,
    startOAuthLogin,
    completeOAuthLogin,
    cancelOAuthLogin,
    loadMaskedAccountIds,
    saveMaskedAccountIds,
  };
}
