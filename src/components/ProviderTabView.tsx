import { useState, useRef, useEffect } from "react";
import type {
  ExternalProvider,
  KillProviderProcessesResult,
  ProviderAccountInfo,
  ProviderAccountWithUsage,
  ProviderProcessInfo,
  UsageInfo,
  WarmupOutcome,
} from "../types";
import { UsageBar } from "./UsageBar";
import { describeSides, describeSwitchTargets, isInUse } from "../lib/providerSides";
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
  onToggleMask: (accountId: string) => void;
  onRefreshSingle: (accountId: string) => Promise<UsageInfo | null>;
  onCheckProcesses: () => Promise<ProviderProcessInfo | null>;
  onKillProcesses: (forceClose: boolean) => Promise<KillProviderProcessesResult>;
  onOpenApp: () => Promise<void>;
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
    onToggle: (accountId: string) => void;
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
    primaryLabel?: string;
    secondaryLabel?: string;
  }
> = {
  claude: {
    label: "Claude",
    appName: "Claude",
    credentialHint:
      "Adds the accounts signed in to Claude Desktop and to Claude Code in the terminal. Both can stay open.",
    emptyHint:
      "Accounts signed in to Claude Desktop or Claude Code on this computer show up here on their own.",
    primaryLabel: "5h limit",
    secondaryLabel: "7d limit",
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

function formatLastRefresh(date: Date | null): string {
  if (!date) return "Never";
  const diff = Math.floor((Date.now() - date.getTime()) / 1000);
  if (diff < 5) return "Just now";
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return date.toLocaleDateString();
}

function ProviderAccountCard({
  account,
  appName,
  appRunning,
  masked,
  switching,
  switchDisabled,
  warmingUp,
  primaryLabel,
  secondaryLabel,
  onSwitch,
  onWarmup,
  onRefresh,
  onRename,
  onDelete,
  onToggleMask,
  autoWarmup,
}: {
  account: ProviderAccountWithUsage;
  appName: string;
  appRunning: boolean;
  masked: boolean;
  switching: boolean;
  switchDisabled: boolean;
  warmingUp: boolean;
  primaryLabel?: string;
  secondaryLabel?: string;
  onSwitch: () => void;
  onWarmup: () => void;
  onRefresh: () => Promise<unknown>;
  onRename: (newName: string) => Promise<void>;
  onDelete: () => void;
  onToggleMask: () => void;
  autoWarmup?: { enabled: boolean; managedByAll: boolean; onToggle: () => void };
}) {
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [lastRefresh, setLastRefresh] = useState<Date | null>(
    account.usage && !account.usage.error ? new Date() : null
  );
  const [isEditing, setIsEditing] = useState(false);
  const [editName, setEditName] = useState(account.name);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (isEditing && inputRef.current) {
      inputRef.current.focus();
      inputRef.current.select();
    }
  }, [isEditing]);

  useEffect(() => {
    if (account.usage && !account.usage.error) {
      setLastRefresh(new Date());
    }
  }, [account.usage]);

  const handleRename = async () => {
    const trimmed = editName.trim();
    if (trimmed && trimmed !== account.name) {
      try {
        await onRename(trimmed);
      } catch {
        setEditName(account.name);
      }
    } else {
      setEditName(account.name);
    }
    setIsEditing(false);
  };

  const sides = describeSides(account);
  const switchTargets = describeSwitchTargets(account);
  const needsSignIn = account.desktop === "missing" && !switchTargets && !account.is_active;
  // Only a switch of the desktop app has to close it.
  const closesApp = appRunning && (account.desktop === undefined && account.terminal === undefined
    ? true
    : account.desktop === "saved");

  const planDisplay = account.plan_type
    ? account.plan_type.charAt(0).toUpperCase() + account.plan_type.slice(1)
    : "OAuth";

  const planColors: Record<string, string> = {
    ultra:
      "bg-purple-50 text-purple-700 border-purple-200 dark:bg-purple-900/30 dark:text-purple-300 dark:border-purple-700",
    max: "bg-purple-50 text-purple-700 border-purple-200 dark:bg-purple-900/30 dark:text-purple-300 dark:border-purple-700",
    pro: "bg-indigo-50 text-indigo-700 border-indigo-200 dark:bg-indigo-900/30 dark:text-indigo-300 dark:border-indigo-700",
    standard:
      "bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-900/30 dark:text-emerald-300 dark:border-emerald-700",
    team: "bg-blue-50 text-blue-700 border-blue-200 dark:bg-blue-900/30 dark:text-blue-300 dark:border-blue-700",
    enterprise:
      "bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-900/30 dark:text-amber-300 dark:border-amber-700",
    desktop:
      "bg-gray-50 text-gray-600 border-gray-200 dark:bg-gray-800 dark:text-gray-300 dark:border-gray-700",
    free: "bg-gray-50 text-gray-600 border-gray-200 dark:bg-gray-800 dark:text-gray-300 dark:border-gray-700",
  };
  const normalizedPlan = account.plan_type?.toLowerCase() ?? "";
  const planColorClass = normalizedPlan.startsWith("max")
    ? planColors.max
    : (planColors[normalizedPlan] ?? planColors.free);

  return (
    <div
      className={`relative rounded-xl border p-5 transition-all duration-200 ${
        isInUse(account)
          ? "bg-white dark:bg-gray-900 border-emerald-400 shadow-sm"
          : "bg-white dark:bg-gray-900 border-gray-200 dark:border-gray-700 hover:border-gray-300 dark:hover:border-gray-600"
      }`}
    >
      <div className="mb-3 min-w-0">
        <div className="mb-1 flex min-w-0 flex-wrap items-center gap-2">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {isInUse(account) && (
              <span className="flex h-2 w-2 shrink-0">
                <span className="relative inline-flex h-2 w-2 rounded-full bg-green-500" />
              </span>
            )}
            {isEditing ? (
              <input
                ref={inputRef}
                type="text"
                value={editName}
                onChange={(e) => setEditName(e.target.value)}
                onBlur={() => void handleRename()}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void handleRename();
                  if (e.key === "Escape") {
                    setEditName(account.name);
                    setIsEditing(false);
                  }
                }}
                className="min-w-0 w-full rounded border border-gray-300 bg-gray-100 px-2 py-0.5 font-semibold text-gray-900 focus:border-gray-500 focus:outline-none dark:border-gray-700 dark:bg-gray-800 dark:text-gray-100"
              />
            ) : (
              <h3
                className="min-w-0 flex-1 truncate cursor-pointer font-semibold text-gray-900 hover:text-gray-600 dark:text-gray-100 dark:hover:text-gray-300"
                onClick={() => {
                  if (masked) return;
                  setEditName(account.name);
                  setIsEditing(true);
                }}
                title={masked ? undefined : `${account.name} — click to rename`}
              >
                <span className={masked ? "blur-sm select-none" : ""}>{account.name}</span>
              </h3>
            )}
          </div>

          <div className="flex shrink-0 items-center justify-end gap-2">
            <button
              onClick={async () => {
                setIsRefreshing(true);
                try {
                  await onRefresh();
                } finally {
                  setIsRefreshing(false);
                }
              }}
              disabled={isRefreshing}
              className="p-1 text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300 transition-colors disabled:opacity-50"
              title="Refresh usage"
            >
              <span
                className={`inline-block h-4 w-4 text-base leading-none ${
                  isRefreshing ? "animate-spin" : ""
                }`}
              >
                ↻
              </span>
            </button>
            <button
              onClick={onToggleMask}
              className="p-1 text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
              title={masked ? "Show info" : "Hide info"}
            >
              {masked ? (
                <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M13.875 18.825A10.05 10.05 0 0112 19c-4.478 0-8.268-2.943-9.543-7a9.97 9.97 0 011.563-3.029m5.858.908a3 3 0 114.243 4.243M9.878 9.878l4.242 4.242M9.88 9.88l-3.29-3.29m7.532 7.532l3.29 3.29M3 3l3.59 3.59m0 0A9.953 9.953 0 0112 5c4.478 0 8.268 2.943 9.543 7a10.025 10.025 0 01-4.132 5.411m0 0L21 21"
                  />
                </svg>
              ) : (
                <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M15 12a3 3 0 11-6 0 3 3 0 016 0z"
                  />
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth={2}
                    d="M2.458 12C3.732 7.943 7.523 5 12 5c4.478 0 8.268 2.943 9.542 7-1.274 4.057-5.064 7-9.542 7-4.477 0-8.268-2.943-9.542-7z"
                  />
                </svg>
              )}
            </button>
            <span
              className={`px-2.5 py-1 text-xs font-medium rounded-full border ${planColorClass}`}
            >
              {planDisplay}
            </span>
          </div>
        </div>

        {account.email && (
          <p className="min-w-0 truncate text-sm text-gray-500 dark:text-gray-400">
            <span className={masked ? "blur-sm select-none" : ""}>{account.email}</span>
          </p>
        )}
        {sides && <p className="mt-0.5 text-xs text-gray-500 dark:text-gray-400">{sides}</p>}
      </div>

      <div className="mb-3">
        <UsageBar
          usage={account.usage}
          loading={isRefreshing || account.usageLoading}
          primaryLabel={primaryLabel}
          secondaryLabel={secondaryLabel}
          rawError
        />
      </div>

      {lastRefresh && (
        <div className="flex items-center justify-between text-xs text-gray-400 dark:text-gray-500 mb-3">
          <span>Last updated: {formatLastRefresh(lastRefresh)}</span>
        </div>
      )}

      <div className="flex gap-2 mt-3">
        {account.is_active ? (
          <button
            disabled
            className="flex-1 px-4 py-2 text-sm font-medium rounded-lg bg-gray-100 dark:bg-gray-800 text-gray-500 dark:text-gray-400 border border-gray-200 dark:border-gray-700 cursor-default"
          >
            ✓ Active
          </button>
        ) : (
          <button
            onClick={onSwitch}
            disabled={switchDisabled || needsSignIn}
            className={`flex-1 flex items-center justify-center gap-1.5 px-4 py-2 text-sm font-medium rounded-lg transition-colors disabled:opacity-50 ${
              closesApp
                ? "bg-blue-100 hover:bg-blue-200 dark:bg-blue-900/30 dark:hover:bg-blue-900/50 text-blue-800 dark:text-blue-300"
                : "bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900"
            }`}
            title={
              needsSignIn
                ? `Sign in to this account once in ${appName}, then it can be switched to`
                : closesApp
                  ? `Close running ${appName} and switch account`
                  : `Switch ${appName} account`
            }
          >
            {closesApp && !switching && (
              <svg
                className="h-4 w-4"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth={2}
                aria-hidden="true"
              >
                <path
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  d="M12 9v4m0 4h.01M10.3 3.9 1.8 18.1A2 2 0 003.5 21h17a2 2 0 001.7-2.9L13.7 3.9a2 2 0 00-3.4 0Z"
                />
              </svg>
            )}
            {switching
              ? "Switching..."
              : needsSignIn
                ? "Sign-in needed"
                : switchTargets
                  ? `Switch ${switchTargets}`
                  : "Switch"}
          </button>
        )}
        <button
          onClick={onWarmup}
          disabled={warmingUp}
          className={`px-3 py-2 text-sm rounded-lg transition-colors ${
            warmingUp
              ? "bg-amber-100 dark:bg-amber-900/30 text-amber-500 dark:text-amber-300"
              : "bg-amber-50 dark:bg-amber-900/20 hover:bg-amber-100 dark:hover:bg-amber-900/40 text-amber-700 dark:text-amber-300"
          }`}
          title="Send minimal warm-up request"
        >
          ⚡
        </button>
        {autoWarmup && (
          <button
            onClick={autoWarmup.onToggle}
            disabled={autoWarmup.managedByAll}
            aria-pressed={autoWarmup.enabled}
            className={`px-3 py-2 text-sm rounded-lg transition-colors disabled:cursor-default ${
              autoWarmup.enabled
                ? "bg-emerald-50 text-emerald-700 hover:bg-emerald-100 dark:bg-emerald-900/30 dark:text-emerald-300 dark:hover:bg-emerald-900/50"
                : "bg-gray-100 text-gray-700 hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700"
            }`}
            title={
              autoWarmup.managedByAll
                ? "Auto warm-up is enabled for all accounts"
                : autoWarmup.enabled
                  ? "Disable auto warm-up for this account"
                  : "Enable auto warm-up for this account"
            }
          >
            Auto: {autoWarmup.enabled ? "on" : "off"}
          </button>
        )}
        <button
          onClick={onDelete}
          className="px-3 py-2 text-sm rounded-lg bg-red-50 dark:bg-red-900/20 hover:bg-red-100 dark:hover:bg-red-900/40 text-red-600 dark:text-red-300 transition-colors"
          title="Remove account"
        >
          ✕
        </button>
      </div>
    </div>
  );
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
  const [forceClose, setForceClose] = useState(false);
  const [reopenAfterSwitch, setReopenAfterSwitch] = useState(true);
  const [closingApp, setClosingApp] = useState(false);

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
  // Claude Desktop and the terminal can be on different accounts
  const activeAccounts = accounts.filter(isInUse);
  const otherAccounts = accounts.filter((a) => !isInUse(a));
  const pendingAccount = accounts.find((a) => a.id === pendingSwitchId);
  const shownName = (account: ProviderAccountInfo) =>
    maskedIds.has(account.id) ? "this account" : account.name;

  const handleSwitch = async (account: ProviderAccountInfo) => {
    const accountId = account.id;
    setSwitchingId(accountId);
    try {
      const isTerminalOnly = account.terminal === "saved" && account.desktop !== "saved";
      const latest = isTerminalOnly ? null : await onCheckProcesses();
      if (latest && !latest.can_switch) {
        setPendingSwitchId(accountId);
        setCloseModalOpen(true);
        return;
      }
      const note = await onSwitchAccount(accountId);
      showToast(note ?? `Switched ${meta.label} account.`, note !== null);
    } catch (err) {
      showToast(`Switch failed: ${fmtErr(err)}`, true);
    } finally {
      setSwitchingId(null);
    }
  };

  const handleConfirmCloseAndSwitch = async () => {
    setClosingApp(true);
    try {
      await onKillProcesses(forceClose);
      const after = await onCheckProcesses();
      if (!after?.can_switch) {
        showToast(
          `${meta.appName} is still running. Try enabling Force close.`,
          true
        );
        return;
      }

      const note = pendingSwitchId ? await onSwitchAccount(pendingSwitchId) : null;

      if (reopenAfterSwitch && isTauriRuntime()) {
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
          `${meta.appName} is still running. Enable Force close and try again.`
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

  const renderCard = (account: ProviderAccountWithUsage) => (
    <ProviderAccountCard
      key={account.id}
      account={account}
      appName={meta.appName}
      appRunning={hasRunning}
      masked={maskedIds.has(account.id)}
      switching={switchingId === account.id}
      switchDisabled={switchingId !== null || closingApp}
      warmingUp={isWarmingAll || warmingUpIds.has(account.id)}
      primaryLabel={meta.primaryLabel}
      secondaryLabel={meta.secondaryLabel}
      onSwitch={() => void handleSwitch(account)}
      onWarmup={() => void handleWarmup(account)}
      onRefresh={() => onRefreshSingle(account.id)}
      onRename={(n) => onRenameAccount(account.id, n)}
      onDelete={() => void handleDelete(account.id)}
      onToggleMask={() => onToggleMask(account.id)}
      autoWarmup={
        autoWarmup && {
          enabled: autoWarmup.isAllEnabled || autoWarmup.accountIds.includes(account.id),
          managedByAll: autoWarmup.isAllEnabled,
          onToggle: () => autoWarmup.onToggle(account.id),
        }
      }
    />
  );

  return (
    <>
      {loading && accounts.length === 0 ? (
        <div className="flex flex-col items-center justify-center py-20">
          <div className="animate-spin h-10 w-10 border-2 border-gray-900 dark:border-gray-100 border-t-transparent rounded-full mb-4" />
          <p className="text-gray-500 dark:text-gray-400">
            Loading {meta.label} accounts...
          </p>
        </div>
      ) : error ? (
        <div className="text-center py-20">
          <div className="text-red-600 dark:text-red-300 mb-2">
            Failed to load {meta.label} accounts
          </div>
          <p className="text-sm text-gray-500 dark:text-gray-400">{error}</p>
        </div>
      ) : accounts.length === 0 ? (
        <div className="text-center py-20">
          <div className="h-16 w-16 rounded-2xl bg-gray-100 dark:bg-gray-800 flex items-center justify-center mx-auto mb-4">
            <span className="text-3xl">👤</span>
          </div>
          <h2 className="text-xl font-semibold text-gray-900 dark:text-gray-100 mb-2">
            No {meta.label} accounts yet
          </h2>
          <p className="text-gray-500 dark:text-gray-400 max-w-md mx-auto mb-6">
            {meta.emptyHint}
          </p>
          <button
            onClick={() => {
              setAddMode("current");
              setAddError(null);
              setIsAddOpen(true);
            }}
            className="px-6 py-3 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors"
          >
            Add Account
          </button>
        </div>
      ) : (
        <div className="space-y-4">
          {activeAccounts.length > 0 && (
            <section>
              <h2 className="text-sm font-medium text-gray-500 dark:text-gray-400 uppercase tracking-wider mb-4">
                Active Account{activeAccounts.length > 1 ? "s" : ""}
              </h2>
              <div className="space-y-4">{activeAccounts.map(renderCard)}</div>
            </section>
          )}

          {otherAccounts.length > 0 && (
            <section>
              <h2 className="text-sm font-medium text-gray-500 dark:text-gray-400 uppercase tracking-wider mb-4">
                Other Accounts ({otherAccounts.length})
              </h2>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                {otherAccounts.map(renderCard)}
              </div>
            </section>
          )}
        </div>
      )}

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
                  placeholder="Leave blank to use email"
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
                          <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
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
                        <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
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

      {/* Close App & Switch Confirmation Modal */}
      {closeModalOpen && (
        <div className="fixed inset-0 bg-black/40 flex items-center justify-center z-50">
          <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-2xl w-full max-w-md mx-4 shadow-xl">
            <div className="p-5 border-b border-gray-100 dark:border-gray-800">
              <h2 className="text-lg font-semibold text-gray-900 dark:text-gray-100">
                Close {meta.appName} before switching?
              </h2>
            </div>
            <div className="p-5 space-y-3">
              <p className="text-sm text-gray-600 dark:text-gray-300">
                {processInfo?.count ?? 0} {meta.appName} process
                {(processInfo?.count ?? 0) === 1 ? " is" : "es are"} currently running.{" "}
                {pendingAccount
                  ? `Close ${meta.appName} to switch to ${shownName(pendingAccount)}.`
                  : `Close running ${meta.appName} processes now?`}
                {provider === "claude" &&
                  " Running tasks in Claude Desktop stop. Claude Code in a terminal keeps running."}
              </p>

              <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                <input
                  type="checkbox"
                  checked={reopenAfterSwitch}
                  onChange={(e) => setReopenAfterSwitch(e.target.checked)}
                  className="h-4 w-4 accent-emerald-600"
                />
                Reopen {meta.appName} after switching
              </label>

              <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                <input
                  type="checkbox"
                  checked={forceClose}
                  onChange={(e) => setForceClose(e.target.checked)}
                  className="h-4 w-4 accent-red-600"
                />
                Force close, without letting it save
              </label>
            </div>
            <div className="flex justify-end gap-3 p-5 border-t border-gray-100 dark:border-gray-800">
              <button
                onClick={() => {
                  setCloseModalOpen(false);
                  setPendingSwitchId(null);
                }}
                disabled={closingApp}
                className="px-4 py-2 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200"
              >
                Cancel
              </button>
              <button
                onClick={() => void handleConfirmCloseAndSwitch()}
                disabled={closingApp}
                className={`px-4 py-2 text-sm font-medium rounded-lg text-white disabled:opacity-50 ${
                  forceClose
                    ? "bg-red-600 hover:bg-red-700"
                    : "bg-orange-600 hover:bg-orange-700"
                }`}
              >
                {closingApp
                  ? "Closing..."
                  : pendingAccount
                    ? `Close & Switch to ${shownName(pendingAccount)}`
                    : `Close ${meta.appName}`}
              </button>
            </div>
          </div>
        </div>
      )}

      {deleteConfirmId && (
        <div className="fixed bottom-6 left-1/2 -translate-x-1/2 px-4 py-3 bg-red-600 text-white rounded-lg shadow-lg text-sm z-50">
          Click delete again to confirm removal
        </div>
      )}
    </>
  );
}
