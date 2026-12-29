import { Modal } from "./Modal";
import { useState, useEffect, useRef, type MutableRefObject } from "react";
import { t } from "../i18n";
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
import { AccountList, type AccountSort } from "./AccountList";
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
  listControls: {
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
    if (outcome === "started") return t("5h window started for {0}", name);
    if (outcome === "weekly_limit") return t("{0} has used up its week, so nothing was sent", name);
    if (outcome === "already_open") return t("The 5h window of {0} was already open", name);
    if (outcome === "open") return t("Warm-up sent for {0}, the 5h window is open", name);
    return t("Warm-up sent for {0}, but Claude did not confirm an open window", name);
  }
  return t("Warm-up sent for {0}", name);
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
  const addAlert = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (addError && !addLoading) addAlert.current?.scrollIntoView({ block: "nearest" });
  }, [addError, addLoading, processInfo?.count]);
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
      ? t("Could not check whether {0} is running. Cancel and try again.", meta.appName)
      : t("Checking whether {0} is running...", meta.appName)
    : pendingSwitchId === null || pendingAccount
      ? pendingAccount && needsSignIn(pendingAccount)
        ? t("Sign in to this account once in {0}, then it can be switched to.", meta.appName)
        : undefined
      : loading
        ? t("Loading the account...")
        : t("The account to switch to was not found.");
  const shownName = (account: ProviderAccountInfo) =>
    maskedIds.has(account.id) ? t("this account") : account.name;

  const handleSwitch = async (account: ProviderAccountInfo) => {
    if (switchInFlightRef.current) return;
    switchInFlightRef.current = true;
    const accountId = account.id;
    setSwitchingId(accountId);
    try {
      // Tried first, so that the app is not closed for a switch that cannot work
      const note = await onSwitchAccount(accountId);
      showToast(note ?? t("Switched {0} account.", meta.label), note !== null);
    } catch (err) {
      const message = fmtErr(err);
      if (message.startsWith(RUNNING_GUARD_PREFIX)) {
        setPendingSwitchId(accountId);
        setCloseModalOpen(true);
        return;
      }
      showToast(t("Switch failed: {0}", message), true);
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
        showToast(t("Could not save preference: {0}", fmtErr(err)), true);
      }
      await onKillProcesses(close.forceClose);
      const after = await onCheckProcesses();
      if (!after) {
        setCloseError(t("Could not check whether {0} closed. Try again.", meta.appName));
        return;
      }
      if (!after.can_switch) {
        const isMethodShown = close.preference === "ask" && !close.remember;
        setCloseError(
          t("{0} is still running.", meta.appName) +
            (close.forceClose
              ? ""
              : isMethodShown
                ? t("Try again with Force close.")
                : t(" Force close can be chosen in Settings."))
        );
        return;
      }

      const shouldReopen = reopen.available && reopen.reopen;
      let note: string | null = null;
      try {
        if (pendingSwitchId) note = await onSwitchAccount(pendingSwitchId);
      } catch (err) {
        if (!shouldReopen) throw err;
        let message = t("Switch failed: {0}", fmtErr(err));
        try {
          await onOpenApp(true);
        } catch (openErr) {
          message += t(". {0} was not reopened: {1}", meta.appName, fmtErr(openErr));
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
                ? t("Switched {0} account and reopened {1}.", meta.label, meta.appName)
                : t("{0} restarted.", meta.appName)),
            note !== null
          );
        } catch (err) {
          showToast(
            t("{0}, but reopening {1} failed: {2}", note ?? (pendingSwitchId ? t("Switched account") : t("Closed {0}", meta.appName)), meta.appName, fmtErr(err)),
            true
          );
        }
      } else {
        showToast(
          note ??
            (pendingSwitchId
              ? t("Closed {0} and switched account.", meta.appName)
              : t("Closed {0}.", meta.appName)),
          note !== null
        );
      }
      setCloseModalOpen(false);
      setPendingSwitchId(null);
    } catch (err) {
      showToast(t("Action failed: {0}", fmtErr(err)), true);
    } finally {
      switchInFlightRef.current = false;
      setClosingApp(false);
    }
  };

  const closeAddModal = () => {
    setIsAddOpen(false);
    setAddMode("current");
    setAddName("");
    setAddFilePath(null);
    setAddError(null);
    setFreshCleared(false);
    setFreshForceClose(false);
    setReopenAfterFresh(true);
  };

  const saveCurrentSession = async () => {
    await onImportCurrent(addName.trim(), addMode === "fresh");
    showToast(t("Saved current {0} session.", meta.label));
  };

  const handleFreshClear = async () => {
    const latest = await onCheckProcesses();
    if (!latest) {
      setAddError(t("Could not check whether {0} is running. Try again.", meta.appName));
      return;
    }
    // The action must say it will quit the app before we can close it.
    if (latest.count > 0 && !hasRunning) {
      setAddError(t("{0} is now running. Review the options before continuing.", meta.appName));
      return;
    }
    if (latest.count > 0) {
      await onKillProcesses(freshForceClose);
      const after = await onCheckProcesses();
      if (!after || after.count > 0) {
        setAddError(
          after
            ? t("{0} is still running. Enable Force close and try again.", meta.appName)
            : t("Could not check whether {0} closed. Try again.", meta.appName)
        );
        return;
      }
    }

    await onClearAuth();
    setFreshCleared(true);

    if (reopenAfterFresh && isTauriRuntime()) {
      try {
        await onOpenApp();
        showToast(t("Cleared local {0} auth and opened {1}.", meta.label, meta.appName));
      } catch (reopenErr) {
        setAddError(
          t("Local {0} auth was cleared, but opening {1} failed: {2}. Open {3} manually, sign in, then click Save Signed-In Account below.", meta.label, meta.appName, fmtErr(reopenErr), meta.appName)
        );
      }
    } else {
      showToast(t("Cleared local {0} auth.", meta.label));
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
          setAddError(t("Please select a credentials file."));
          return;
        }
        await onImportFile(addFilePath, addName.trim());
        showToast(t("Imported {0} account.", meta.label));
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
      showToast(t("Account removed."));
    } catch (err) {
      showToast(t("Delete failed: {0}", fmtErr(err)), true);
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
      showToast(t("Warm-up failed: {0}", fmtErr(err)), true);
    } finally {
      setWarmingUpIds((prev) => new Set([...prev].filter((id) => id !== account.id)));
    }
  };

  const renderCard = (account: ProviderAccountWithUsage) => {
    // The email comes with the first quota, so a name is asked for only after it
    const isNameAsked =
      account.is_name_missing &&
      account.usage &&
      !account.usageLoading &&
      !maskedIds.has(account.id);
    const details = [
      describeSides(account),
      isNameAsked && t("No email known, click the name to change it"),
    ].filter(Boolean);
    const isAuto =
      !!autoWarmup && (autoWarmup.isAllEnabled || autoWarmup.accountIds.includes(account.id));
    return (
      <AccountCard
        // A name being edited must not end up on the account shown next
        key={account.id}
        account={account}
        isCurrent={account === activeAccount}
        appName={meta.appName}
        details={details.join(" · ") || null}
        switchLabel={describeSwitch(account)}
        needsSignIn={needsSignIn(account)}
        // Only a switch of the desktop app has to close it
        appRunning={hasRunning && !isTerminalSwitch(account) && !needsSignIn(account)}
        masked={maskedIds.has(account.id)}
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
        onAdd={() => {
          setAddMode("current");
          setAddError(null);
          setIsAddOpen(true);
        }}
        {...listControls}
        renderCard={renderCard}
      />

      {/* Add Account Modal */}
      {isAddOpen && (
        <Modal labelledBy="add-provider-title" onCancel={addLoading ? undefined : closeAddModal}>
          <div className="flex max-h-[calc(100dvh-2rem)] flex-col">
            <div className="flex shrink-0 items-center justify-between py-3 pl-5 pr-3 border-b border-gray-100 dark:border-gray-800">
              <h2 id="add-provider-title" className="text-lg font-semibold text-gray-900 dark:text-gray-100">
                {t("Add {0} account", meta.label)}
              </h2>
              <button
                onClick={closeAddModal}
                disabled={addLoading}
                aria-label={t("Close")}
                className="size-8 rounded-lg text-gray-500 hover:bg-gray-100 dark:text-gray-400 dark:hover:bg-gray-800 disabled:opacity-50"
              >
                ✕
              </button>
            </div>

            <div className="flex shrink-0 border-b border-gray-100 dark:border-gray-800">
              {(
                [
                  { id: "current", label: "Current Session" },
                  { id: "fresh", label: "Fresh Sign-In" },
                  { id: "file", label: "Import File" },
                ] as const
              ).map((tab) => (
                <button
                  key={tab.id}
                  disabled={addLoading}
                  aria-pressed={addMode === tab.id}
                  onClick={() => {
                    setAddMode(tab.id);
                    setAddError(null);
                  }}
                  className={`flex-1 px-2 py-2.5 text-sm font-medium transition-colors ${
                    addMode === tab.id
                      ? "text-gray-900 dark:text-gray-100 border-b-2 border-gray-900 dark:border-gray-100 -mb-px"
                      : "text-gray-500 hover:text-gray-700 dark:text-gray-400 dark:hover:text-gray-200"
                  }`}
                >
                  {t(tab.label)}
                </button>
              ))}
            </div>

            <div className="min-h-0 space-y-3 overflow-y-auto overscroll-contain px-5 py-4 [overflow-wrap:anywhere]">
              <div>
                <label htmlFor="provider-account-name" className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
                  {t("Account Name (optional)")}
                </label>
                <input
                  type="text"
                  id="provider-account-name"
                  value={addName}
                  onChange={(e) => setAddName(e.target.value)}
                  placeholder={t("Use the email address if available")}
                  className="w-full px-4 py-2.5 bg-white dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-gray-900 dark:text-gray-100 placeholder-gray-400 focus:outline-none focus:border-gray-400"
                />
              </div>

              {addMode === "current" ? (
                <div className="space-y-3">
                  <p className="text-sm text-gray-500 dark:text-gray-400">
                    {t(meta.credentialHint)}
                  </p>
                </div>
              ) : addMode === "fresh" ? (
                <div className="space-y-3 text-sm">
                  <p className="text-gray-500 dark:text-gray-400">
                    {t("Switcher backs up the current saved account’s credentials, then clears the local {0} sign-in. Saved accounts stay signed in on the server.", meta.appName)}
                  </p>
                  {provider === "claude" && (
                    <p className="text-gray-500 dark:text-gray-400">
                      {t("Claude Code in the terminal stays open. For a terminal-only account, run claude and use /login.")}
                    </p>
                  )}

                  {freshCleared ? (
                    <div className="p-3.5 rounded-lg bg-emerald-50 dark:bg-emerald-900/20 border border-emerald-200 dark:border-emerald-800 space-y-2">
                      <p className="font-medium text-emerald-800 dark:text-emerald-200">
                        {t("Cleared local {0} auth.", meta.appName)}
                      </p>
                      <p className="text-xs text-emerald-700 dark:text-emerald-300">
                        {t("Sign in to {0} with the new account, then choose “Save Signed-In Account”.", meta.appName)}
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
                        {t("Clear Again")}
                      </button>
                    </div>
                  ) : (
                    <>
                      {hasRunning && (
                        <div className="p-3 rounded-lg bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-800 text-xs text-amber-800 dark:text-amber-200">
                          {t("{0} will close before its local sign-in is cleared. Save your work first.", meta.appName)}
                        </div>
                      )}

                      <div className="space-y-2 rounded-lg bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 p-3">
                        {isTauriRuntime() && (
                          <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                            <input
                              type="checkbox"
                              checked={reopenAfterFresh}
                              onChange={(e) => setReopenAfterFresh(e.target.checked)}
                              disabled={addLoading}
                              className="h-4 w-4 accent-emerald-600"
                            />
                            {t("Open {0} after clearing the local sign-in", meta.appName)}
                          </label>
                        )}
                        <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                          <input
                            type="checkbox"
                            checked={freshForceClose}
                            onChange={(e) => setFreshForceClose(e.target.checked)}
                            disabled={addLoading}
                            className="h-4 w-4 accent-red-600"
                          />
                          {t("Force close")}
                        </label>
                      </div>
                    </>
                  )}
                </div>
              ) : (
                <div>
                  <label className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
                    {t("Select Credentials File")}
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
                      {t("Browse...")}
                    </button>
                  </div>
                  <p className="mt-2 text-xs text-gray-500 dark:text-gray-400">
                    {t("The sign-in is renewed when it is added, so another computer that uses this file has to sign in again.")}
                  </p>
                </div>
              )}

              {addError && (
                <div ref={addAlert} role="alert" className="scroll-mb-3 p-3 bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-700 rounded-lg text-red-600 dark:text-red-300 text-sm">
                  {addError}
                </div>
              )}
            </div>

            <div className="flex shrink-0 gap-3 px-5 py-3 border-t border-gray-100 dark:border-gray-800">
              <button
                onClick={closeAddModal}
                disabled={addLoading}
                className="flex-1 px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 disabled:opacity-50"
              >
                {t("Cancel")}
              </button>
              <button
                onClick={() => void handleAddSubmit()}
                disabled={addLoading}
                className="flex-[2] px-3 py-2.5 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 disabled:opacity-50"
              >
                {addMode === "fresh"
                  ? freshCleared
                    ? addLoading
                      ? t("Saving...")
                      : t("Save Signed-In Account")
                    : addLoading
                      ? t("Clearing...")
                      : hasRunning
                        ? reopenAfterFresh && isTauriRuntime()
                          ? t("Quit, Clear Auth & Reopen {0}", meta.appName)
                          : t("Quit & Clear Auth")
                        : reopenAfterFresh && isTauriRuntime()
                          ? t("Clear Auth & Open {0}", meta.appName)
                          : t("Clear Local Auth")
                  : addLoading
                    ? t("Saving...")
                    : addMode === "current"
                      ? t("Save Current Session")
                      : t("Import File")}
              </button>
            </div>
          </div>
        </Modal>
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
          closeNote={t(meta.closeNote)}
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
          {t("Click delete again to confirm removal")}
        </div>
      )}
    </>
  );
}
