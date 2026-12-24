import { useEffect, useState } from "react";
import type { useAntigravity } from "../hooks/useAntigravity";
import type { useCodexClosePreference } from "../hooks/useCodexClosePreference";
import type { useDesktopReopen } from "../hooks/useDesktopReopen";
import { antigravityUsage } from "../lib/antigravity";
import { invokeBackend, openExternalUrl } from "../lib/platform";
import { CloseAppDialog } from "./CloseAppDialog";
import { MaskIcon } from "./MaskIcon";
import { UsageBar } from "./UsageBar";

const INSTALL_URL = "https://antigravity.google/docs/getting-started";

interface AntigravityTabProps {
  antigravity: ReturnType<typeof useAntigravity>;
  isMasked: boolean;
  onToggleMask: () => void;
  isCloseOpen: boolean;
  setIsCloseOpen: (isOpen: boolean) => void;
  close: ReturnType<typeof useCodexClosePreference>;
  reopen: ReturnType<typeof useDesktopReopen>;
  showToast: (message: string, isError?: boolean) => void;
}

export function AntigravityTab({
  antigravity,
  isMasked,
  onToggleMask,
  isCloseOpen,
  setIsCloseOpen,
  close,
  reopen,
  showToast,
}: AntigravityTabProps) {
  const { isInstalled, checkInstalled, quota, auto, changeAuto, running, error, mayReadAlone } = antigravity;
  const { isAutoElsewhere, warmsPartner, readQuota, processInfo, checkProcesses } = antigravity;
  const [isClosing, setIsClosing] = useState(false);
  const [closeCheck, setCloseCheck] = useState<"running" | "done" | "failed">("running");
  const [closeError, setCloseError] = useState<string | null>(null);

  // The count shown so far can be some seconds old
  useEffect(() => {
    if (!isCloseOpen) return;
    setCloseCheck("running");
    setCloseError(null);
    let isOutdated = false;
    void checkProcesses().then((info) => {
      if (!isOutdated) setCloseCheck(info ? "done" : "failed");
    });
    return () => {
      isOutdated = true;
    };
  }, [checkProcesses, isCloseOpen]);

  const handleClose = async () => {
    setIsClosing(true);
    setCloseError(null);
    try {
      try {
        close.rememberSelection();
        reopen.rememberSelection();
      } catch (err) {
        showToast(`Could not save preference: ${String(err)}`, true);
      }
      await invokeBackend("antigravity_close_app", { force: close.forceClose });
      const after = await checkProcesses();
      if (!after) {
        setCloseError("Could not check whether Antigravity closed. Try again.");
        return;
      }
      if (after.count > 0) {
        const isMethodShown = close.preference === "ask" && !close.remember;
        setCloseError(
          "Antigravity is still running." +
            (close.forceClose
              ? ""
              : isMethodShown
                ? " Try again with Force close."
                : " Force close can be chosen in Settings.")
        );
        return;
      }
      setIsCloseOpen(false);
      if (!(reopen.available && reopen.reopen)) {
        showToast("Closed Antigravity.");
        return;
      }
      try {
        await invokeBackend("antigravity_open_app");
        showToast("Antigravity restarted.");
      } catch (err) {
        showToast(`Closed Antigravity, but reopening it failed: ${String(err)}`, true);
      }
    } catch (err) {
      setCloseError(String(err));
    } finally {
      setIsClosing(false);
    }
  };
  const closeDialog = isCloseOpen && (
    <CloseAppDialog
      appName="Antigravity"
      desktopName="Antigravity"
      processCount={processInfo?.count ?? 0}
      isSwitch={false}
      blocksSwitching={false}
      notice={
        closeCheck === "failed"
          ? "Could not check whether Antigravity is running. Cancel and try again."
          : closeCheck === "running"
            ? "Checking whether Antigravity is running..."
            : undefined
      }
      error={closeError}
      close={close}
      reopen={reopen}
      isClosing={isClosing}
      busy={isClosing}
      onCancel={() => setIsCloseOpen(false)}
      onConfirm={() => void handleClose()}
    />
  );

  if (isInstalled === null && !error) return closeDialog || null;
  if (isInstalled === false) {
    return (
      <div className="py-20 text-center">
        {closeDialog}
        <h2 className="mb-2 text-xl font-semibold text-gray-900 dark:text-gray-100">
          Antigravity CLI is not installed
        </h2>
        <p className="mx-auto mb-6 max-w-md text-gray-500 dark:text-gray-400">
          This tab works through agy, Google's own command line tool. Install it, then check again.
        </p>
        <div className="flex justify-center gap-2">
          <button
            onClick={() => void openExternalUrl(INSTALL_URL)}
            className="rounded-lg bg-gray-900 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-gray-800 dark:bg-gray-100 dark:text-gray-900 dark:hover:bg-gray-200"
          >
            How to install
          </button>
          <button
            onClick={() => void checkInstalled()}
            className="rounded-lg bg-gray-100 px-4 py-2 text-sm font-medium text-gray-700 transition-colors hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700"
          >
            Check again
          </button>
          {auto?.enabled && (
            <button
              onClick={() => void changeAuto({ enabled: false })}
              className="rounded-lg bg-gray-100 px-4 py-2 text-sm font-medium text-gray-700 transition-colors hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700"
            >
              Turn off auto warm-up
            </button>
          )}
        </div>
      </div>
    );
  }

  return (
    <section className="rounded-xl border border-emerald-400 bg-white p-5 shadow-sm dark:bg-gray-900">
      {closeDialog}
      <div className="mb-3 flex min-w-0 items-center gap-2">
        <span className="h-2 w-2 shrink-0 rounded-full bg-green-500" />
        <h3
          className={`min-w-0 flex-1 truncate font-semibold text-gray-900 dark:text-gray-100 ${isMasked && quota?.email ? "select-none blur-sm" : ""}`}
        >
          {quota?.email ?? "Account signed in to Antigravity"}
        </h3>
        {quota && (
          <button
            onClick={readQuota}
            disabled={running !== null}
            className="p-1 text-gray-400 transition-colors hover:text-gray-600 disabled:opacity-50 dark:text-gray-500 dark:hover:text-gray-300"
            title="Refresh usage"
          >
            <span className={`inline-block h-4 w-4 text-base leading-none ${running === "quota" ? "animate-spin" : ""}`}>↻</span>
          </button>
        )}
        {quota?.email && (
          <button
            onClick={onToggleMask}
            className="p-1 text-gray-400 transition-colors hover:text-gray-600 dark:text-gray-500 dark:hover:text-gray-300"
            title={isMasked ? "Show info" : "Hide info"}
          >
            <MaskIcon masked={isMasked} />
          </button>
        )}
      </div>

      {quota && (
        <div className="mb-3">
          <UsageBar isProvider usage={antigravityUsage(quota)} />
        </div>
      )}
      {error && (
        <p role="alert" className="mt-3 text-sm text-red-600 dark:text-red-300">
          {error}
        </p>
      )}

      <p className="mb-3 text-xs text-gray-400 dark:text-gray-500">
        {quota ? `Last updated: ${new Date(quota.read_at * 1000).toLocaleTimeString()}` : "Usage not read yet"}
      </p>

      <div className="mt-3 flex gap-2">
        {quota ? (
          <button
            disabled
            className="flex-1 cursor-default rounded-lg border border-gray-200 bg-gray-100 px-4 py-2 text-sm font-medium text-gray-500 dark:border-gray-700 dark:bg-gray-800 dark:text-gray-400"
          >
            ✓ Active
          </button>
        ) : (
          <button
            onClick={readQuota}
            disabled={running !== null}
            className="flex-1 rounded-lg bg-gray-900 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-gray-800 disabled:opacity-50 dark:bg-gray-100 dark:text-gray-900 dark:hover:bg-gray-200"
          >
            {running === "quota" ? "Reading..." : "Read usage"}
          </button>
        )}
        <button
          onClick={antigravity.warmUp}
          disabled={running !== null || !quota?.email}
          title={
            !quota?.email
              ? "Read the usage first"
              : running === "warmup"
                ? "Sending warm-up request..."
                : "Send one short message for each chosen group whose 5h window is closed"
          }
          aria-label="Warm up"
          className="rounded-lg bg-amber-50 px-3 py-2 text-sm text-amber-700 transition-colors hover:bg-amber-100 disabled:opacity-50 dark:bg-amber-900/20 dark:text-amber-300 dark:hover:bg-amber-900/40"
        >
          <span className={running === "warmup" ? "animate-pulse" : ""}>⚡</span>
        </button>
        <button
          onClick={antigravity.toggleAuto}
          disabled={!antigravity.canToggleAuto}
          aria-pressed={!!auto?.enabled}
          title={auto?.enabled ? "Disable auto warm-up" : "Enable auto warm-up"}
          className={`whitespace-nowrap rounded-lg px-3 py-2 text-xs font-medium transition-colors disabled:opacity-60 ${
            auto?.enabled
              ? "bg-emerald-50 text-emerald-700 dark:bg-emerald-900/20 dark:text-emerald-300"
              : "bg-gray-100 text-gray-600 hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-300 dark:hover:bg-gray-700"
          }`}
        >
          ♻ {auto?.enabled ? "on" : "off"}
        </button>
      </div>
      {auto?.enabled && (
        <p className="mt-3 text-xs text-gray-500 dark:text-gray-400">
          {auto.problem ? `Auto warm-up is waiting: ${auto.problem}. ` : ""}
          {auto.next_at
            ? `Next auto warm-up check: ${new Date(auto.next_at * 1000).toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" })}`
            : "Auto warm-up starts in a moment"}
        </p>
      )}
      {isAutoElsewhere && (
        <p className="mt-1 text-xs text-amber-700 dark:text-amber-300">
          Auto is on for <span className={isMasked ? "select-none blur-sm" : ""}>{auto?.email}</span>, not for the
          account shown. To use this one, switch auto off and on again.
        </p>
      )}
      <label className="mt-4 flex items-start gap-2 text-sm text-gray-700 dark:text-gray-200">
        <input
          type="checkbox"
          checked={warmsPartner}
          onChange={(e) => void changeAuto({ withPartner: e.target.checked, email: quota?.email })}
          disabled={!auto || !quota?.email || running === "warmup" || isAutoElsewhere}
          className="mt-0.5 h-4 w-4 accent-amber-600"
        />
        <span>
          Also warm up the Claude and GPT models inside Antigravity
          <span className="block text-xs text-gray-500 dark:text-gray-400">
            Not your accounts in the Claude and Codex tabs. A message used about 1% of the weekly Claude &amp; GPT quota
            in Antigravity when tried.
          </span>
        </span>
      </label>
      <p className="mt-3 text-xs text-gray-500 dark:text-gray-400">
        This tab runs Google's agy with the account signed in to Antigravity.{" "}
        {mayReadAlone
          ? "While it is open, the usage is read every 5 minutes."
          : "Once you have read the usage, it is read every 5 minutes while this tab is open."}{" "}
        To use another account, switch in Antigravity.
      </p>
    </section>
  );
}
