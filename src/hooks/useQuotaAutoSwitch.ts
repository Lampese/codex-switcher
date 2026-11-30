import { useEffect, useRef, useState } from "react";
import type { AccountInfo, AccountWithUsage, UsageInfo } from "../types";
import { invokeBackend, isTauriRuntime } from "../lib/platform";
import {
  AUTO_SWITCH_COOLDOWN_MS,
  AUTO_SWITCH_INTERVAL_MS,
  checkQuotaAutoSwitch,
  observeAccountUsage,
  type AutoSwitchPool,
} from "../lib/quotaAutoSwitch";
import { usageAuthFailure } from "../lib/usageError";

export function useQuotaAutoSwitch(options: {
  enabled: boolean;
  accounts: AccountWithUsage[];
  pool: AutoSwitchPool;
  blocked: () => boolean;
  switchAccount: (target: AccountInfo, sourceId: string, reopen: boolean) => Promise<void>;
}) {
  const latest = useRef(options);
  latest.current = options;
  const inFlight = useRef(false);
  const quotaCooldownUntil = useRef(0);
  const retrySwitchAfter = useRef(0);
  const checkNow = useRef<(() => Promise<void>) | null>(null);
  const lastUsage = useRef(new Map<string, UsageInfo>());
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("Monitoring quota while Codex Switcher is running.");

  useEffect(() => {
    if (!options.enabled || !isTauriRuntime()) return;
    let disposed = false;
    const check = async () => {
      if (disposed || !latest.current.enabled || inFlight.current || latest.current.blocked() || Date.now() < retrySwitchAfter.current) return;
      inFlight.current = true;
      setBusy(true);
      setStatus("Checking account availability…");
      let switchAttempted = false;
      try {
        const result = await checkQuotaAutoSwitch({
          invoke: async <T,>(command: string, args?: Record<string, unknown>) => {
            // Only read commands use this timeout; account switching must finish.
            let timer: ReturnType<typeof setTimeout> | undefined;
            try {
              return await Promise.race([
                invokeBackend<T>(command, args),
                new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error("Quota check timed out")), 15_000); }),
              ]);
            } finally { if (timer) clearTimeout(timer); }
          },
          cancelled: () => disposed || !latest.current.enabled || latest.current.blocked(),
          allowQuotaSwitch: Date.now() >= quotaCooldownUntil.current,
          pool: latest.current.pool,
          switchAccount: async (target, sourceId, reopen, reason) => {
            switchAttempted = true;
            setStatus(reason === "auth" ? "Sign-in unavailable. Switching accounts…" : "Quota exhausted. Switching accounts…");
            await latest.current.switchAccount(target, sourceId, reopen);
          },
        });
        setStatus(result.message);
        if (result.switched) quotaCooldownUntil.current = Date.now() + AUTO_SWITCH_COOLDOWN_MS;
      } catch (error) {
        if (switchAttempted) {
          retrySwitchAfter.current = Date.now() + AUTO_SWITCH_COOLDOWN_MS;
          setStatus(`Auto-switch paused: ${String(error)}. Retrying in five minutes.`);
        } else {
          setStatus(`Auto-switch check failed: ${String(error)}. Checking again next minute.`);
        }
      } finally {
        inFlight.current = false;
        setBusy(false);
      }
    };
    checkNow.current = check;
    void check();
    const timer = window.setInterval(() => void check(), AUTO_SWITCH_INTERVAL_MS);
    return () => {
      disposed = true;
      checkNow.current = null;
      window.clearInterval(timer);
    };
  }, [options.enabled]);

  useEffect(() => {
    // Only act on newly completed usage reads. Retained card data can predate
    // an account's most recent failed check.
    const usageByAccount = new Map<string, UsageInfo>();
    const accountIds = new Set<string>();
    let checkActiveAccount = false;
    for (const account of options.accounts) {
      accountIds.add(account.id);
      if (!account.usage) continue;
      usageByAccount.set(account.id, account.usage);
      if (account.usage === lastUsage.current.get(account.id)) continue;
      if (!options.enabled || !checkNow.current || account.auth_mode === "api_key") continue;
      if (account.is_active) {
        if (usageAuthFailure(account.usage.error)) checkActiveAccount = true;
      } else {
        observeAccountUsage(options.pool, account, account.usage, Date.now());
      }
    }
    lastUsage.current = usageByAccount;
    for (const id of options.pool.keys()) {
      if (!accountIds.has(id)) options.pool.delete(id);
    }
    if (checkActiveAccount) void checkNow.current?.();
  }, [options.accounts, options.enabled, options.pool]);

  return { busy, inFlight, status };
}
