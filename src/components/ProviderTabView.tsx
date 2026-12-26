import { SwitcherIcon } from "./SwitcherIcon";
import { useState, useEffect, type MutableRefObject } from "react";
import type {
  ExternalProvider,
  KillProviderProcessesResult,
  ProviderAccountInfo,
  ProviderAccountWithUsage,
  ProviderProcessInfo,
  UsageInfo,
  WarmupOutcome,
} from "../types";
import type { useCodexClosePreference } from "../hooks/useCodexClosePreference";
import type { useDesktopReopen } from "../hooks/useDesktopReopen";
import { describeSides, describeSwitch, findActive, isTerminalSwitch, needsSignIn } from "../lib/providerSides";
import { RUNNING_GUARD_PREFIX } from "../lib/providers";
import { AccountCard } from "./AccountCard";
import { AccountList, type DashboardRow, type ViewOptions, type AccountSort } from "./AccountList";
import { CloseAppDialog } from "./CloseAppDialog";
import { isTauriRuntime, pickCredentialFile, describeFileSource } from "../lib/platform";

export interface ProviderTabViewProps {
  provider: ExternalProvider;
  accounts: ProviderAccountWithUsage[];
  loading: boolean;
  error: string | null;
  processInfo: ProviderProcessInfo | null;
  maskedIds: Set<string>;
  isWarmingAll: boolean;
  isAddOpen: boolean;
  setIsAddOpen: (open: boolean) => void;
  closeModalOpen: boolean;
  setCloseModalOpen: (open: boolean) => void;
  pendingSwitchId: string | null;
  setPendingSwitchId: (id: string | null) => void;
  /** Outlives this view, which goes away when another tab is opened. */
  switchInFlightRef: MutableRefObject<boolean>;
  onToggleMask: (accountId: string) => void;
  onRefreshSingle: (accountId: string) => Promise<UsageInfo | null>;
  onCheckProcesses: () => Promise<ProviderProcessInfo | null>;
  onKillProcesses: (forceClose: boolean) => Promise<KillProviderProcessesResult>;
  onOpenApp: (isIntactRequired?: boolean) => Promise<void>;
  onImportCurrent: (name: string, isDesktopExpected?: boolean) => Promise<ProviderAccountInfo>;
  onImportFile: (path: string, name: string) => Promise<ProviderAccountInfo>;
  onClearAuth: () => Promise<void>;
  onSwitchAccount: (accountId: string) => Promise<string | null>;
  onDeleteAccount: (accountId: string) => Promise<void>;
  onRenameAccount: (accountId: string, newName: string) => Promise<void>;
  onWarmupAccount: (accountId: string) => Promise<WarmupOutcome>;
  /** Left out when the provider has no auto warm-up. */
  autoWarmup?: {
    isAllEnabled: boolean;
    accountIds: string[];
    getLabel: (usage: UsageInfo | undefined, isEnabled: boolean) => string;
    onToggle: (accountId: string) => void;
  };
  close: ReturnType<typeof useCodexClosePreference>;
  reopen: ReturnType<typeof useDesktopReopen>;
  listControls: ViewOptions & {
    searchQuery: string | null;
    onSearchChange: (query: string) => void;
    sort: AccountSort;
    onSortChange: (sort: AccountSort) => void;
  };
  showToast: (message: string, isError?: boolean) => void;
}

const PROVIDER_META: Record<
  ExternalProvider,
  {
    label: string;
    appName: string;
    credentialHint: string;
    emptyHint: string;
    desktopName: string;
    closeNote: string;
  }
> = {
  claude: {
    label: "Claude",
    appName: "Claude",
    credentialHint:
      "Adds the accounts signed in to Claude Desktop and to Claude Code in the terminal. Both can stay open.",
    emptyHint:
      "Accounts signed in to Claude Desktop or Claude Code on this computer show up here on their own.",
    desktopName: "Claude Desktop",
    closeNote:
      "Running tasks in Claude Desktop stop. Claude Code in a terminal keeps running.",
  },
};

function describeWarmup(provider: ExternalProvider, name: string, outcome: WarmupOutcome): string {
  if (provider === "claude") {
    if (outcome === "started") return `5h window started for ${name}`;
    if (outcome === "weekly_limit") return `${name} has used up its week, so nothing was sent`;
    if (outcome === "already_open") return `The 5h window of ${name} was already open`;
    if (outcome === "open") return `Warm-up sent for ${name}, the 5h window is open`;
    return `Warm-up sent for ${name}, but Claude did not confirm an open window`;
  }
  return `Warm-up sent for ${name}`;
}

export function ProviderTabView({
  provider,
  accounts,
  loading,
  error,
  processInfo,
  maskedIds,
  isWarmingAll,
  isAddOpen,
  setIsAddOpen,
  closeModalOpen,
  setCloseModalOpen,
  pendingSwitchId,
  setPendingSwitchId,
  switchInFlightRef,
  onToggleMask,
  onRefreshSingle,
  onCheckProcesses,
  onKillProcesses,
  onOpenApp,
  onImportCurrent,
  onImportFile,
  onClearAuth,
  onSwitchAccount,
  onDeleteAccount,
  onRenameAccount,
  onWarmupAccount,
  autoWarmup,
  close,
  reopen,
  listControls,
  showToast,
}: ProviderTabViewProps) {
  const meta = PROVIDER_META[provider];

  const [addMode, setAddMode] = useState<"current" | "fresh" | "file">("current");
  const [addName, setAddName] = useState("");
  const [addFilePath, setAddFilePath] = useState<string | null>(null);
  const [addLoading, setAddLoading] = useState(false);
  const [addError, setAddError] = useState<string | null>(null);
  const [freshForceClose, setFreshForceClose] = useState(false);
  const [reopenAfterFresh, setReopenAfterFresh] = useState(true);
  const [freshCleared, setFreshCleared] = useState(false);

  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [closingApp, setClosingApp] = useState(false);
  const [closeError, setCloseError] = useState<string | null>(null);
  const [closeCheck, setCloseCheck] = useState<"running" | "done" | "failed">("running");

  // The count shown so far can be some seconds old when the tray asks for a switch
  useEffect(() => {
    setCloseCheck("running");
    if (!closeModalOpen) return;
    let isOutdated = false;
    void onCheckProcesses().then((info) => {
      if (!isOutdated) setCloseCheck(info ? "done" : "failed");
    });
    return () => {
      isOutdated = true;
    };
  }, [closeModalOpen, onCheckProcesses, pendingSwitchId]);

  useEffect(() => {
    if (isAddOpen && addMode === "fresh") {
      void onCheckProcesses();
    }
  }, [addMode, isAddOpen, onCheckProcesses]);

  const [warmingUpIds, setWarmingUpIds] = useState<ReadonlySet<string>>(new Set());
  const [deleteConfirmId, setDeleteConfirmId] = useState<string | null>(null);

  const fmtErr = (err: unknown) =>
    err instanceof Error ? err.message : typeof err === "string" ? err : JSON.stringify(err);

  const hasRunning = (processInfo?.count ?? 0) > 0;
  const activeAccount = findActive(accounts);
  const pendingAccount = accounts.find((a) => a.id === pendingSwitchId);
  // The tray can ask for a switch before this tab has loaded
  const closeNotice = closeCheck !== "done"
    ? closeCheck === "failed"
      ? `Could not check whether ${meta.appName} is running. Cancel and try again.`
      : `Checking whether ${meta.appName} is running...`
    : pendingSwitchId === null || pendingAccount
      ? pendingAccount && needsSignIn(pendingAccount)
        ? `Sign in to this account once in ${meta.appName}, then it can be switched to.`
        : undefined
      : loading
        ? "Loading the account..."
        : "The account to switch to was not found.";
  const shownName = (account: ProviderAccountInfo) =>
    maskedIds.has(account.id) ? "this account" : account.name;

  const handleSwitch = async (account: ProviderAccountInfo) => {
    if (switchInFlightRef.current) return;
    switchInFlightRef.current = true;
    const accountId = account.id;
    setSwitchingId(accountId);
    try {
      // Tried first, so that the app is not closed for a switch that cannot work
      const note = await onSwitchAccount(accountId);
      showToast(note ?? `Switched ${meta.label} account.`, note !== null);
    } catch (err) {
      const message = fmtErr(err);
      if (message.startsWith(RUNNING_GUARD_PREFIX)) {
        setPendingSwitchId(accountId);
        setCloseModalOpen(true);
        return;
      }
      showToast(`Switch failed: ${message}`, true);
    } finally {
      switchInFlightRef.current = false;
      setSwitchingId(null);
    }
  };

  const handleConfirmCloseAndSwitch = async () => {
    if (switchInFlightRef.current) return;
    switchInFlightRef.current = true;
    setClosingApp(true);
    setCloseError(null);
    try {
      try {
        close.rememberSelection();
        reopen.rememberSelection();
      } catch (err) {
        showToast(`Could not save preference: ${fmtErr(err)}`, true);
      }
      await onKillProcesses(close.forceClose);
      const after = await onCheckProcesses();
      if (!after) {
        setCloseError(`Could not check whether ${meta.appName} closed. Try again.`);
        return;
      }
      if (!after.can_switch) {
        const isMethodShown = close.preference === "ask" && !close.remember;
        setCloseError(
          `${meta.appName} is still running.` +
            (close.forceClose
              ? ""
              : isMethodShown
                ? " Try again with Force close."
                : " Force close can be chosen in Settings.")
        );
        return;
      }

      const shouldReopen = reopen.available && reopen.reopen;
      let note: string | null = null;
      try {
        if (pendingSwitchId) note = await onSwitchAccount(pendingSwitchId);
      } catch (err) {
        if (!shouldReopen) throw err;
        let message = `Switch failed: ${fmtErr(err)}`;
        try {
          await onOpenApp(true);
        } catch (openErr) {
          message += `. ${meta.appName} was not reopened: ${fmtErr(openErr)}`;
        }
        showToast(message, true);
        setCloseModalOpen(false);
        setPendingSwitchId(null);
        return;
      }

      if (shouldReopen) {
        try {
          await onOpenApp();
          showToast(
            note ??
              (pendingSwitchId
                ? `Switched ${meta.label} account and reopened ${meta.appName}.`
                : `${meta.appName} restarted.`),
            note !== null
          );
        } catch (err) {
          showToast(
            `${note ?? (pendingSwitchId ? "Switched account" : `Closed ${meta.appName}`)}, but reopening ${meta.appName} failed: ${fmtErr(err)}`,
            true
          );
        }
      } else {
        showToast(
          note ??
            (pendingSwitchId
              ? `Closed ${meta.appName} and switched account.`
              : `Closed ${meta.appName}.`),
          note !== null
        );
      }
      setCloseModalOpen(false);
      setPendingSwitchId(null);
    } catch (err) {
      showToast(`Action failed: ${fmtErr(err)}`, true);
    } finally {
      switchInFlightRef.current = false;
      setClosingApp(false);
    }
  };

  const closeAddModal = () => {
    setIsAddOpen(false);
    setAddName("");
    setAddFilePath(null);
    setAddError(null);
    setFreshCleared(false);
    setFreshForceClose(false);
    setReopenAfterFresh(true);
  };

  const saveCurrentSession = async () => {
    await onImportCurrent(addName.trim(), addMode === "fresh");
    showToast(`Saved current ${meta.label} session.`);
  };

  const handleFreshClear = async () => {
    const latest = await onCheckProcesses();
    if (latest && latest.count > 0) {
      await onKillProcesses(freshForceClose);
      const after = await onCheckProcesses();
      if (!after || after.count > 0) {
        setAddError(
          after
            ? `${meta.appName} is still running. Enable Force close and try again.`
            : `Could not check whether ${meta.appName} closed. Try again.`
        );
        return;
      }
    }

    await onClearAuth();
    setFreshCleared(true);

    if (reopenAfterFresh && isTauriRuntime()) {
      try {
        await onOpenApp();
        showToast(`Cleared local ${meta.label} auth and opened ${meta.appName}.`);
      } catch (reopenErr) {
        setAddError(
          `Local ${meta.label} auth was cleared, but opening ${meta.appName} failed: ${fmtErr(reopenErr)}. Open ${meta.appName} manually, sign in, then click Save Signed-In Account below.`
        );
      }
    } else {
      showToast(`Cleared local ${meta.label} auth.`);
    }
  };

  const handleAddSubmit = async () => {
    setAddLoading(true);
    setAddError(null);
    try {
      if (addMode === "current") {
        await saveCurrentSession();
        closeAddModal();
      } else if (addMode === "fresh") {
        if (!freshCleared) {
          await handleFreshClear();
          return;
        }
        await saveCurrentSession();
        closeAddModal();
      } else {
        if (!addFilePath) {
          setAddError("Please select a credentials file.");
          return;
        }
        await onImportFile(addFilePath, addName.trim());
        showToast(`Imported ${meta.label} account.`);
        closeAddModal();
      }
    } catch (err) {
      setAddError(fmtErr(err));
    } finally {
      setAddLoading(false);
    }
  };

  const handleDelete = async (accountId: string) => {
    if (deleteConfirmId !== accountId) {
      setDeleteConfirmId(accountId);
      setTimeout(() => setDeleteConfirmId(null), 3000);
      return;
    }
    try {
      await onDeleteAccount(accountId);
      setDeleteConfirmId(null);
      showToast("Account removed.");
    } catch (err) {
      showToast(`Delete failed: ${fmtErr(err)}`, true);
    }
  };

  const handleWarmup = async (account: ProviderAccountInfo) => {
    setWarmingUpIds((prev) => new Set(prev).add(account.id));
    try {
      const outcome = await onWarmupAccount(account.id);
      showToast(
        describeWarmup(provider, shownName(account), outcome),
        provider === "claude" && outcome === "unconfirmed"
      );
    } catch (err) {
      showToast(`Warm-up failed: ${fmtErr(err)}`, true);
    } finally {
      setWarmingUpIds((prev) => new Set([...prev].filter((id) => id !== account.id)));
    }
  };

  const renderCard = (account: ProviderAccountWithUsage, dashboard?: DashboardRow) => {
    // The email comes with the first quota, so a name is asked for only after it
    const isNameAsked =
      account.is_name_missing &&
      account.usage &&
      !account.usageLoading &&
      !maskedIds.has(account.id);
    const details = [
      describeSides(account),
      isNameAsked && "No email known, click the name to change it",
    ].filter(Boolean);
    const isAuto =
      !!autoWarmup && (autoWarmup.isAllEnabled || autoWarmup.accountIds.includes(account.id));
    return (
      <AccountCard
        // A name being edited must not end up on the account shown next
        key={account.id}
        deletePending={deleteConfirmId === account.id}
        dashboard={dashboard}
        account={account}
        isCurrent={account === activeAccount}
        appName={meta.appName}
        details={details.join(" · ") || null}
        switchLabel={describeSwitch(account)}
        needsSignIn={needsSignIn(account)}
        // Only a switch of the desktop app has to close it
        appRunning={hasRunning && !isTerminalSwitch(account) && !needsSignIn(account)}
        masked={maskedIds.has(account.id)}
        searchResult={!!listControls.searchQuery?.trim()}
        switching={switchingId === account.id}
        switchDisabled={switchingId !== null || closingApp}
        warmingUp={isWarmingAll || warmingUpIds.has(account.id)}
        onSwitch={() => void handleSwitch(account)}
        onWarmup={() => handleWarmup(account)}
        onRefresh={() => onRefreshSingle(account.id)}
        onRename={(newName) => onRenameAccount(account.id, newName)}
        onDelete={() => void handleDelete(account.id)}
        onToggleMask={() => onToggleMask(account.id)}
        autoWarmupEnabled={isAuto}
        autoWarmupManagedByAll={autoWarmup?.isAllEnabled}
        autoWarmupLabel={autoWarmup?.getLabel(account.usage, isAuto)}
        onToggleAutoWarmup={autoWarmup && (() => autoWarmup.onToggle(account.id))}
      />
    );
  };

  return (
    <>
      <AccountList
        accounts={accounts}
        activeAccount={activeAccount}
        loading={loading}
        error={error}
        label={meta.label}
        emptyHint={meta.emptyHint}
        {...listControls}
        renderCard={renderCard}
      />

      {/* Add Account Modal */}
      {isAddOpen && (
        <div className="fixed inset-0 bg-black/40 flex items-center justify-center z-50">
          <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-2xl w-full max-w-lg mx-4 shadow-xl">
            <div className="flex items-center justify-between p-5 border-b border-gray-100 dark:border-gray-800">
              <h2 className="text-lg font-semibold text-gray-900 dark:text-gray-100">
                Add {meta.label} Account
              </h2>
              <button
                onClick={closeAddModal}
                disabled={addLoading}
                className="text-gray-400 hover:text-gray-600 dark:hover:text-gray-300 disabled:opacity-50"
              >
                ✕
              </button>
            </div>

            <div className="flex border-b border-gray-100 dark:border-gray-800">
              {(
                [
                  { id: "current", label: "Current Session" },
                  { id: "fresh", label: "Fresh Sign-In" },
                  { id: "file", label: "Import File" },
                ] as const
              ).map((tab) => (
                <button
                  key={tab.id}
                  onClick={() => {
                    setAddMode(tab.id);
                    setAddError(null);
                  }}
                  className={`flex-1 px-3 py-3 text-sm font-medium whitespace-nowrap transition-colors ${
                    addMode === tab.id
                      ? "text-gray-900 dark:text-gray-100 border-b-2 border-gray-900 dark:border-gray-100 -mb-px"
                      : "text-gray-400 hover:text-gray-600 dark:hover:text-gray-300"
                  }`}
                >
                  {tab.label}
                </button>
              ))}
            </div>

            <div className="p-5 space-y-4">
              <div>
                <label className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
                  Account Name (optional)
                </label>
                <input
                  type="text"
                  value={addName}
                  onChange={(e) => setAddName(e.target.value)}
                  placeholder="Leave blank to use the email, if Claude tells it"
                  className="w-full px-4 py-2.5 bg-white dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-gray-900 dark:text-gray-100 placeholder-gray-400 focus:outline-none focus:border-gray-400"
                />
              </div>

              {addMode === "current" ? (
                <div className="space-y-3">
                  <p className="text-sm text-gray-500 dark:text-gray-400">
                    {meta.credentialHint}
                  </p>
                </div>
              ) : addMode === "fresh" ? (
                <div className="space-y-3 text-sm">
                  <p className="text-gray-500 dark:text-gray-400">
                    Clears local {meta.appName} auth tokens/cookies without signing out on the server, so previously saved accounts stay valid. Any rotated tokens on your active saved account are backed up first.
                    {provider === "claude" &&
                      " Claude Code in the terminal is left alone: to add an account that is only used there, run claude and use /login."}
                  </p>

                  {freshCleared ? (
                    <div className="p-3.5 rounded-lg bg-emerald-50 dark:bg-emerald-900/20 border border-emerald-200 dark:border-emerald-800 space-y-2">
                      <p className="font-medium text-emerald-800 dark:text-emerald-200">
                        Local {meta.appName} auth cleared
                      </p>
                      <p className="text-xs text-emerald-700 dark:text-emerald-300">
                        Sign into your new account in {meta.appName}, then click{" "}
                        <span className="font-semibold">Save Signed-In Account</span> below.
                      </p>
                      <button
                        type="button"
                        onClick={() => {
                          setFreshCleared(false);
                          setAddError(null);
                          void onCheckProcesses();
                        }}
                        disabled={addLoading}
                        className="text-xs font-medium text-emerald-700 dark:text-emerald-300 underline hover:text-emerald-900 dark:hover:text-emerald-100 disabled:opacity-50"
                      >
                        Clear Again
                      </button>
                    </div>
                  ) : (
                    <>
                      {hasRunning && (
                        <div className="p-3 rounded-lg bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-800 text-xs text-amber-800 dark:text-amber-200">
                          {processInfo?.count} {meta.appName}{" "}
                          {processInfo?.count === 1 ? "process is" : "processes are"} currently running and will be closed before clearing auth.
                        </div>
                      )}

                      <div className="space-y-2 rounded-lg bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 p-3">
                        {isTauriRuntime() && (
                          <label className="setting-choice flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                            <SwitcherIcon name="refresh" />
                            <input
                              type="checkbox"
                              checked={reopenAfterFresh}
                              onChange={(e) => setReopenAfterFresh(e.target.checked)}
                              disabled={addLoading}
                              className="h-4 w-4 accent-emerald-600"
                            />
                            Reopen {meta.appName} after clearing
                          </label>
                        )}
                        <label className="setting-choice flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                          <SwitcherIcon name="power" />
                          <input
                            type="checkbox"
                            checked={freshForceClose}
                            onChange={(e) => setFreshForceClose(e.target.checked)}
                            disabled={addLoading}
                            className="h-4 w-4 accent-red-600"
                          />
                          Force close
                        </label>
                      </div>
                    </>
                  )}
                </div>
              ) : (
                <div>
                  <label className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
                    Select Credentials File
                  </label>
                  <div className="flex gap-2">
                    <div className="flex-1 px-4 py-2.5 bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-sm text-gray-600 dark:text-gray-300 truncate">
                      {describeFileSource(addFilePath)}
                    </div>
                    <button
                      onClick={async () => {
                        const selected = await pickCredentialFile();
                        if (typeof selected === "string") setAddFilePath(selected);
                      }}
                      className="px-4 py-2.5 bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 border border-gray-200 dark:border-gray-700 rounded-lg text-sm font-medium text-gray-700 dark:text-gray-200"
                    >
                      Browse...
                    </button>
                  </div>
                  <p className="mt-2 text-xs text-gray-500 dark:text-gray-400">
                    The sign-in is renewed when it is added, so another computer that uses this file has to sign in again.
                  </p>
                </div>
              )}

              {addError && (
                <div className="p-3 bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-700 rounded-lg text-red-600 dark:text-red-300 text-sm">
                  {addError}
                </div>
              )}
            </div>

            <div className="flex gap-3 p-5 border-t border-gray-100 dark:border-gray-800">
              <button
                onClick={closeAddModal}
                disabled={addLoading}
                className="flex-1 px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 disabled:opacity-50"
              >
                Cancel
              </button>
              <button
                onClick={() => void handleAddSubmit()}
                disabled={addLoading}
                className="flex-1 px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 disabled:opacity-50"
              >
                {addMode === "fresh"
                  ? freshCleared
                    ? addLoading
                      ? "Saving..."
                      : "Save Signed-In Account"
                    : addLoading
                      ? "Clearing..."
                      : hasRunning
                        ? reopenAfterFresh && isTauriRuntime()
                          ? `Quit, Clear Auth & Reopen ${meta.appName}`
                          : "Quit & Clear Auth"
                        : reopenAfterFresh && isTauriRuntime()
                          ? `Clear Auth & Open ${meta.appName}`
                          : "Clear Local Auth"
                  : addLoading
                    ? "Saving..."
                    : addMode === "current"
                      ? "Save Current Session"
                      : "Import File"}
              </button>
            </div>
          </div>
        </div>
      )}

      {closeModalOpen && (
        <CloseAppDialog
          appName={meta.appName}
          desktopName={meta.desktopName}
          processCount={processInfo?.count ?? 0}
          isSwitch={pendingSwitchId !== null}
          pendingName={pendingAccount && shownName(pendingAccount)}
          notice={closeNotice}
          error={closeError}
          close={close}
          reopen={reopen}
          isClosing={closingApp}
          busy={closingApp}
          closeNote={meta.closeNote}
          onCancel={() => {
            setCloseError(null);
            setCloseModalOpen(false);
            setPendingSwitchId(null);
          }}
          onConfirm={() => void handleConfirmCloseAndSwitch()}
        />
      )}

      {deleteConfirmId && (
        <div className="fixed bottom-6 left-1/2 -translate-x-1/2 px-4 py-3 bg-red-600 text-white rounded-lg shadow-lg text-sm z-50">
          Click delete again to confirm removal
        </div>
      )}
    </>
  );
}
