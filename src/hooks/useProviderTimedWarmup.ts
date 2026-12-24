import { useCallback, useEffect, useRef, useState } from "react";
import {
  claimTimedWarmup,
  readTimedWarmupEnabled,
  readTimedWarmupTimes,
  writeTimedWarmupEnabled,
  writeTimedWarmupTimes,
  type TimedProvider,
} from "../lib/autoWarmup";

const CHECK_INTERVAL_MS = 30_000;

/** Timed warm-up of one provider. It runs whichever tab is open. `warmUp` reports its own result. */
export function useProviderTimedWarmup(provider: TimedProvider, warmUp: () => Promise<void>) {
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
        await warmUp();
      } finally {
        runningRef.current = false;
        setRunning(false);
      }
    };

    void check();
    const interval = window.setInterval(() => void check(), CHECK_INTERVAL_MS);
    return () => window.clearInterval(interval);
  }, [enabled, provider, times, warmUp]);

  return { enabled, times, running, setEnabled, setTimes };
}
