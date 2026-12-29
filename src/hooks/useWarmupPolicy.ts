import { useCallback, useEffect, useRef, useState } from "react";
import { invokeBackend, isTauriRuntime } from "../lib/platform";

export interface WarmupPolicy {
  enabledAll: boolean;
  accountIds: string[];
  timedEnabled: boolean;
  times: string[];
  lastSuccess: Record<string, number>;
  hostTime: string;
  timeZone: string;
}

interface PolicyPatch {
  enabledAll?: boolean;
  account?: { accountId: string; enabled: boolean };
  timedEnabled?: boolean;
  times?: string[];
}

const CHANGED = "warmup-policy-changed";

export function useWarmupPolicy() {
  const [state, setState] = useState<WarmupPolicy>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const writing = useRef(false);
  const revision = useRef(0);

  const reload = useCallback(async () => {
    if (writing.current) return;
    const request = ++revision.current;
    try {
      const policy = await invokeBackend<WarmupPolicy>("get_warmup_state");
      if (request === revision.current) {
        setState(policy);
        setError(null);
      }
    } catch (err) {
      if (request === revision.current) setError(String(err));
    }
  }, []);

  const save = useCallback(async (patch: PolicyPatch) => {
    if (writing.current) return;
    writing.current = true;
    revision.current++;
    setSaving(true);
    try {
      setState(await invokeBackend<WarmupPolicy>("set_warmup_policy", { patch }));
      setError(null);
      if (isTauriRuntime()) {
        void import("@tauri-apps/api/event").then(({ emit }) => emit(CHANGED)).catch(() => {});
      }
    } catch (err) {
      setError(String(err));
    } finally {
      writing.current = false;
      setSaving(false);
    }
  }, []);

  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    void reload();
    const readIfVisible = () => { if (!document.hidden) void reload(); };
    // Only read the host's view. A hidden tab neither drives nor acknowledges jobs.
    const timer = window.setInterval(readIfVisible, 30_000);
    window.addEventListener("focus", readIfVisible);
    document.addEventListener("visibilitychange", readIfVisible);
    if (isTauriRuntime()) {
      void import("@tauri-apps/api/event").then(async ({ listen }) => {
        const unlisten = await listen(CHANGED, () => void reload());
        if (disposed) unlisten();
        else stop = unlisten;
      }).catch(() => {});
    }
    return () => {
      disposed = true;
      revision.current++;
      stop?.();
      window.clearInterval(timer);
      window.removeEventListener("focus", readIfVisible);
      document.removeEventListener("visibilitychange", readIfVisible);
    };
  }, [reload]);

  return { state, save, saving, reload, error };
}
