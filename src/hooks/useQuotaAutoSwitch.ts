import { useEffect, useRef, useState } from "react";
import { invokeBackend, isTauriRuntime } from "../lib/platform";
import {
  AUTO_SWITCH_COOLDOWN_MS, AUTO_SWITCH_INTERVAL_MS, checkQuotaAutoSwitch,
  type AutoSwitchPool, type ReadUsage, type AuthFailureObservation,
} from "../lib/quotaAutoSwitch";

export function useQuotaAutoSwitch(options: {
  enabled: boolean;
  pool: AutoSwitchPool;
  observation: AuthFailureObservation;
  blocked: () => boolean;
  isEnabled: () => boolean;
  readUsage: ReadUsage;
  switchAccount: Parameters<typeof checkQuotaAutoSwitch>[0]["switchAccount"];
}) {
  const latest = useRef(options);
  latest.current = options;
  const inFlight = useRef(false);
  const switching = useRef(false);
  const cancelRequested = useRef(false);
  const quotaCooldownUntil = useRef(0);
  const retrySwitchAfter = useRef(0);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("Monitoring quota while Codex Switcher is running.");

  const cancelCheck = () => {
    cancelRequested.current = true;
    retrySwitchAfter.current = Math.max(retrySwitchAfter.current, Date.now() + AUTO_SWITCH_INTERVAL_MS);
  };

  useEffect(() => {
    setBusy(false);
    if (!options.enabled || !isTauriRuntime()) return;
    let disposed = false;
    const pool = options.pool;
    const observation = options.observation;
    const active = () => !disposed && latest.current.pool === pool && latest.current.isEnabled();
    const cancelled = () => cancelRequested.current || !active() || latest.current.blocked();
    const check = async () => {
      if (inFlight.current || Date.now() < retrySwitchAfter.current) return;
      cancelRequested.current = false;
      if (cancelled()) return;
      inFlight.current = true;
      setStatus("Checking account availability…");
      let switchAttempted = false;
      try {
        const result = await checkQuotaAutoSwitch({
          invoke: async <T,>(command: string, args?: Record<string, unknown>) => {
            // Usage can wait for a serialized credential renewal. The backend
            // bounds OAuth and the usage request separately.
            if (command === "get_usage") return invokeBackend<T>(command, args);
            let timer: ReturnType<typeof setTimeout> | undefined;
            try {
              return await Promise.race([
                invokeBackend<T>(command, args),
                new Promise<never>((_, reject) => {
                  timer = setTimeout(() => reject(new Error("Quota check timed out")), 15_000);
                }),
              ]);
            } finally {
              if (timer) clearTimeout(timer);
            }
          },
          active, cancelled, observation, pool,
          readUsage: latest.current.readUsage,
          allowQuotaSwitch: Date.now() >= quotaCooldownUntil.current,
          onAttempt: () => { switchAttempted = true; },
          switchAccount: async (target, selection, reopen, reason, validate) => {
            if (cancelled()) return { switched: false, message: "Auto-switch was cancelled." };
            switching.current = true;
            setBusy(true);
            setStatus(reason === "auth" ? "Sign-in unavailable. Switching accounts…" : "Quota exhausted. Switching accounts…");
            return latest.current.switchAccount(target, selection, reopen, reason, validate);
          },
        });
        if (result.switched) quotaCooldownUntil.current = Date.now() + AUTO_SWITCH_COOLDOWN_MS;
        if (active()) {
          if (switchAttempted && !result.switched) retrySwitchAfter.current = Date.now() + AUTO_SWITCH_COOLDOWN_MS;
          setStatus(result.message);
        }
      } catch (error) {
        if (active()) {
          if (switchAttempted) retrySwitchAfter.current = Date.now() + AUTO_SWITCH_COOLDOWN_MS;
          setStatus(switchAttempted
            ? `Auto-switch paused. ${String(error)}`
            : `Auto-switch check failed. ${String(error)}`);
        }
      } finally {
        inFlight.current = false;
        switching.current = false;
        if (!disposed) setBusy(false);
      }
    };
    setStatus("Monitoring quota while Codex Switcher is running.");
    void check();
    const timer = window.setInterval(() => void check(), AUTO_SWITCH_INTERVAL_MS);
    return () => {
      disposed = true;
      window.clearInterval(timer);
    };
  }, [options.enabled, options.pool, options.observation]);

  return { busy, switching, cancelCheck, status };
}
