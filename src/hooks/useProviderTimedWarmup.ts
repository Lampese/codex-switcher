import { useCallback, useEffect, useRef, useState } from "react";
import type { ExternalProvider, ProviderWarmupSummary } from "../types";
import {
  claimTimedWarmup,
  readTimedWarmupEnabled,
  readTimedWarmupTimes,
  writeTimedWarmupEnabled,
  writeTimedWarmupTimes,
} from "../lib/autoWarmup";
import { invokeBackend } from "../lib/platform";

const CHECK_INTERVAL_MS = 30_000;

/** Timed warm-up of one provider. It runs whichever tab is open. */
export function useProviderTimedWarmup(
  provider: ExternalProvider,
  onDone: (provider: ExternalProvider, summary: ProviderWarmupSummary | null) => void
) {
  const [enabled, setEnabledState] = useState(() => readTimedWarmupEnabled(provider));
  const [times, setTimesState] = useState(() => readTimedWarmupTimes(provider));
  const [running, setRunning] = useState(false);
  const runningRef = useRef(false);

  const setEnabled = useCallback(
    (next: boolean) => {
      setEnabledState(next);
      writeTimedWarmupEnabled(next, provider);
    },
    [provider]
  );
  const setTimes = useCallback(
    (next: string[]) => {
      setTimesState(next);
      writeTimedWarmupTimes(next, provider);
    },
    [provider]
  );

  useEffect(() => {
    if (!enabled || times.length === 0) return;

    const check = async () => {
      if (runningRef.current || !claimTimedWarmup(times, provider)) return;
      runningRef.current = true;
      setRunning(true);
      try {
        onDone(
          provider,
          await invokeBackend<ProviderWarmupSummary>("provider_warmup_all_accounts", { provider })
        );
      } catch (err) {
        console.error(`Timed ${provider} warm-up failed:`, err);
        onDone(provider, null);
      } finally {
        runningRef.current = false;
        setRunning(false);
      }
    };

    void check();
    const interval = window.setInterval(() => void check(), CHECK_INTERVAL_MS);
    return () => window.clearInterval(interval);
  }, [enabled, onDone, provider, times]);

  return { enabled, times, running, setEnabled, setTimes };
}
