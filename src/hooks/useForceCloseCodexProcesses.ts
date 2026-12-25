import { useCallback, useState } from "react";
import { t } from "../i18n";
import type { CodexProcessInfo } from "../types";
import { invokeBackend } from "../lib/platform";

interface KillCodexProcessesResult {
  targeted_count: number;
  killed_pids: number[];
  failed_pids: number[];
  reopen_token?: string | null;
}

interface UseForceCloseCodexProcessesOptions {
  processCount: number;
  checkProcesses: () => Promise<CodexProcessInfo | null>;
  showToast: (message: string, isError?: boolean) => void;
  formatError: (err: unknown) => string;
}

export function useForceCloseCodexProcesses({
  processCount,
  checkProcesses,
  showToast,
  formatError,
}: UseForceCloseCodexProcessesOptions) {
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [isForceClosing, setIsForceClosing] = useState(false);

  const closeCodexProcesses = useCallback(async (
    reopenDesktop = false,
    forceClose = false,
    requireAllDesktops = false,
  ) => {
    try {
      setIsForceClosing(true);

      const result = await invokeBackend<KillCodexProcessesResult>(
        "kill_codex_processes",
        { reopenDesktop, forceClose, ...(requireAllDesktops ? { requireAllDesktops: true } : {}) }
      );
      const latestProcessInfo = await checkProcesses();
      const remainingCount = latestProcessInfo?.count ?? processCount;
      const closedCount = Math.max(0, processCount - remainingCount);

      if (!latestProcessInfo) {
        showToast(t("Could not verify that Codex closed. Account switching and reopening were skipped."), true);
      } else if (result.targeted_count === 0) {
        showToast(t("No running Codex processes found."));
      } else if (remainingCount === 0) {
        const action = forceClose ? t("Force closed") : t("Closed");
        showToast(processCount === 1
          ? t("{0} {1} Codex session.", action, processCount)
          : t("{0} {1} Codex sessions.", action, processCount));
      } else if (closedCount > 0) {
        const action = forceClose ? t("Force closed") : t("Closed");
        showToast(
          t("{0} {1}/{2} Codex sessions. {3} still running.", action, closedCount, processCount, remainingCount),
          true
        );
      } else {
        const action = forceClose ? t("force close") : t("gracefully close");
        showToast(
          remainingCount === 1
            ? t("Could not {0} {1} Codex session.", action, remainingCount)
            : t("Could not {0} {1} Codex sessions.", action, remainingCount),
          true
        );
      }

      return { processInfo: latestProcessInfo, reopenToken: result.reopen_token ?? null };
    } catch (err) {
      console.error("Failed to close Codex processes:", err);
      if (requireAllDesktops) throw err;
      showToast(t("Close failed: {0}", formatError(err)), true);
      return null;
    } finally {
      setConfirmOpen(false);
      setIsForceClosing(false);
    }
  }, [checkProcesses, formatError, processCount, showToast]);

  return {
    forceCloseConfirmOpen: confirmOpen,
    setForceCloseConfirmOpen: setConfirmOpen,
    isForceClosingCodex: isForceClosing,
    closeCodexProcesses,
  };
}
