import { useCallback, useEffect, useRef, useState } from "react";
import type { AntigravityAuto, AntigravityQuota, AntigravityWarmup, ProviderProcessInfo } from "../types";
import {
  allowQuotaReads,
  describeAntigravityWarmup,
  isQuotaDue,
  readTimedEmail,
  readsQuotaAlone,
  writeTimedEmail,
} from "../lib/antigravity";
import { invokeBackend, isTauriRuntime } from "../lib/platform";
import { useProviderTimedWarmup } from "./useProviderTimedWarmup";
import { keepProcessInfo } from "../lib/processInfo";

const CHECK_INTERVAL_MS = 30_000;
const PROCESS_INTERVAL_MS = 5_000;

const formatError = (err: unknown) => (err instanceof Error ? err.message : String(err));

/**
 * The account signed in to Antigravity, through Google's agy. It is kept while other
 * tabs are shown, so that a run and its result are not lost, but reads the usage only
 * while its own tab `isActive`.
 */
export function useAntigravity(
  isActive: boolean,
  canCloseApp: boolean,
  showToast: (message: string, isError?: boolean) => void
) {
  const [isInstalled, setIsInstalled] = useState<boolean | null>(null);
  const [quota, setQuota] = useState<AntigravityQuota | null>(null);
  const [auto, setAuto] = useState<AntigravityAuto | null>(null);
  const [running, setRunning] = useState<"quota" | "warmup" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [mayReadAlone, setMayReadAlone] = useState(readsQuotaAlone);
  const [processInfo, setProcessInfo] = useState<ProviderProcessInfo | null>(null);
  const isRunningRef = useRef(false);
  const lastReadRef = useRef<{ at: number; failures: number } | null>(null);

  const checkInstalled = useCallback(
    () =>
      invokeBackend<boolean>("antigravity_is_installed")
        .then(setIsInstalled)
        .catch((err) => setError(formatError(err))),
    []
  );

  const changeAuto = useCallback(
    (change: { enabled?: boolean; withPartner?: boolean; email?: string | null } = {}) =>
      invokeBackend<AntigravityAuto>("antigravity_auto", change)
        .then(setAuto)
        .catch((err) => setError(formatError(err))),
    []
  );

  useEffect(() => {
    if (!isTauriRuntime()) return;
    void checkInstalled();
    void changeAuto();
  }, [changeAuto, checkInstalled]);

  const takeQuota = useCallback((read: AntigravityQuota) => {
    setQuota(read);
    lastReadRef.current = { at: read.read_at * 1000, failures: 0 };
  }, []);

  const run = useCallback(
    async (kind: "regular" | "quota" | "warmup", warmup?: { email: string; withPartner: boolean }) => {
      if (isRunningRef.current) return;
      isRunningRef.current = true;
      setRunning(kind === "warmup" ? kind : "quota");
      setError(null);
      const failures = lastReadRef.current?.failures ?? 0;
      try {
        if (kind !== "warmup") {
          takeQuota(
            await invokeBackend<AntigravityQuota>("antigravity_read_quota", { isAsked: kind === "quota" })
          );
        } else {
          const result = await invokeBackend<AntigravityWarmup>("antigravity_warmup", warmup);
          takeQuota(result.quota);
          const { message, isProblem } = describeAntigravityWarmup(result);
          showToast(message, isProblem);
        }
      } catch (err) {
        lastReadRef.current = { at: Date.now(), failures: failures + 1 };
        setError(formatError(err));
      } finally {
        isRunningRef.current = false;
        setRunning(null);
      }
    },
    [showToast, takeQuota]
  );

  useEffect(() => {
    if (!isActive || !isInstalled || !mayReadAlone) return;
    const check = () => {
      if (document.visibilityState === "visible" && isQuotaDue(lastReadRef.current, Date.now())) {
        void run("regular");
      }
    };
    check();
    const interval = window.setInterval(check, CHECK_INTERVAL_MS);
    document.addEventListener("visibilitychange", check);
    return () => {
      window.clearInterval(interval);
      document.removeEventListener("visibilitychange", check);
    };
  }, [isActive, isInstalled, mayReadAlone, run]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let isGone = false;
    const stops: (() => void)[] = [];
    void import("@tauri-apps/api/event").then(async ({ listen }) => {
      const keep = (stop: () => void) => {
        if (isGone) stop();
        else stops.push(stop);
      };
      keep(await listen<AntigravityAuto>("antigravity-auto-changed", ({ payload }) => setAuto(payload)));
      keep(
        await listen<{ done: AntigravityWarmup | null }>(
          "antigravity-auto-finished",
          ({ payload: { done } }) => {
            void changeAuto();
            // It failed: the reason comes with the settings
            if (!done) return;
            takeQuota(done.quota);
            const isSent = done.groups.some(
              ({ outcome }) => outcome !== "already_open" && outcome !== "skipped"
            );
            if (isSent) {
              const { message, isProblem } = describeAntigravityWarmup(done);
              showToast(`Auto warm-up, ${message}`, isProblem);
            }
          }
        )
      );
    });
    return () => {
      isGone = true;
      stops.forEach((stop) => stop());
    };
  }, [changeAuto, showToast, takeQuota]);

  const isAutoElsewhere = !!auto?.enabled && !!quota?.email && auto.email !== quota.email;
  const warmsPartner = !!quota?.email && auto?.partner_email === quota.email;

  const warmUpOnTime = useCallback(async () => {
    const email = readTimedEmail();
    if (!email) return;
    try {
      const result = await invokeBackend<AntigravityWarmup>("antigravity_warmup_on_time", { email });
      takeQuota(result.quota);
      if (result.groups.length === 0) {
        showToast("Timed Antigravity warm-up skipped: another account is signed in now", true);
        return;
      }
      const { message, isProblem } = describeAntigravityWarmup(result);
      showToast(`Timed warm-up, ${message}`, isProblem);
    } catch (err) {
      showToast(`Timed Antigravity warm-up failed: ${formatError(err)}`, true);
    }
  }, [showToast, takeQuota]);
  const timer = useProviderTimedWarmup("antigravity", warmUpOnTime);
  const setTimerEnabled = (enabled: boolean) => {
    if (enabled && !quota?.email) {
      showToast("Read the usage first, so that the timer knows the account", true);
      return;
    }
    if (enabled) writeTimedEmail(quota?.email ?? "");
    // One that is waiting for its turn must not send any more
    else void invokeBackend("antigravity_stop_timed").catch((err) => setError(formatError(err)));
    timer.setEnabled(enabled);
  };

  const checkProcesses = useCallback(async () => {
    try {
      const info = await invokeBackend<ProviderProcessInfo>("antigravity_check_processes");
      setProcessInfo((prev) => keepProcessInfo(prev, info));
      return info;
    } catch (err) {
      console.error("Failed to check Antigravity processes:", err);
      setProcessInfo(null);
      return null;
    }
  }, []);
  useEffect(() => {
    if (!isActive || !canCloseApp || !isTauriRuntime()) return;
    void checkProcesses();
    const interval = window.setInterval(() => void checkProcesses(), PROCESS_INTERVAL_MS);
    return () => window.clearInterval(interval);
  }, [canCloseApp, checkProcesses, isActive]);

  return {
    isInstalled,
    checkInstalled,
    quota,
    auto,
    changeAuto,
    running,
    error,
    mayReadAlone,
    isAutoElsewhere,
    warmsPartner,
    readQuota: () => {
      allowQuotaReads();
      setMayReadAlone(true);
      void run("quota");
    },
    warmUp: () => {
      if (quota?.email) void run("warmup", { email: quota.email, withPartner: warmsPartner });
    },
    toggleAuto: () => void changeAuto({ enabled: !auto?.enabled, email: quota?.email }),
    canToggleAuto: !!auto && (auto.enabled || !!quota?.email),
    timer: { ...timer, setEnabled: setTimerEnabled },
    processInfo,
    checkProcesses,
  };
}
