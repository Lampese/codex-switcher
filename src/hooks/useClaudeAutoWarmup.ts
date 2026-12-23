import { useCallback, useEffect, useState } from "react";
import type { ProviderAutoWarmup } from "../types";
import { invokeBackend, isTauriRuntime } from "../lib/platform";

const CHANGED_EVENT = "provider-auto-warmup-changed";

/** Claude's auto warm-up setting. It runs in the backend, also with the window closed. */
export function useClaudeAutoWarmup(isShown: boolean) {
  const [config, setConfig] = useState<ProviderAutoWarmup | null>(null);

  useEffect(() => {
    if (!isShown || !isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;

    void (async () => {
      const { listen } = await import("@tauri-apps/api/event");
      const stop = await listen<ProviderAutoWarmup>(CHANGED_EVENT, ({ payload }) =>
        setConfig(payload)
      );
      if (disposed) {
        stop();
        return;
      }
      unlisten = stop;
      const current = await invokeBackend<ProviderAutoWarmup>("provider_auto_warmup", {
        provider: "claude",
      });
      if (!disposed) setConfig(current);
    })().catch((err) => console.error("Failed to read Claude auto warm-up:", err));

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [isShown]);

  const change = useCallback(
    async (next: { enabledAll?: boolean; accountIds?: string[] }) => {
      setConfig(
        await invokeBackend<ProviderAutoWarmup>("provider_auto_warmup", {
          provider: "claude",
          ...next,
        })
      );
    },
    []
  );

  return { config, change };
}
