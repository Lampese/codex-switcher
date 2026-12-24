import { lazy, Suspense, useState, useEffect, useLayoutEffect, useCallback, useMemo, useRef } from "react";
import { useQuotaAutoSwitch } from "./hooks/useQuotaAutoSwitch";
import { AUTO_SWITCH_STORAGE_KEY, readAutoSwitchEnabled, runAutomaticDesktopSwitch } from "./lib/quotaAutoSwitch";
import { useAccounts } from "./hooks/useAccounts";
import { useProviderAccounts } from "./hooks/useProviderAccounts";
import { useAntigravity } from "./hooks/useAntigravity";
import { useClaudeAutoWarmup } from "./hooks/useClaudeAutoWarmup";
import { useProviderTimedWarmup } from "./hooks/useProviderTimedWarmup";
import { useDesktopReopen } from "./hooks/useDesktopReopen";
import { useCodexClosePreference } from "./hooks/useCodexClosePreference";
import { SessionRecoveryPanel } from "./components/SessionRecoveryPanel";
import { SettingsWithDiagnostics } from "./components/RoutingDiagnostics";
import { keepProcessInfo } from "./lib/processInfo";
import { readsQuotaAlone } from "./lib/antigravity";
import { selectTrayTab } from "./lib/trayTitle";
import { ProviderCycle } from "./components/ProviderCycle";
import { CLAUDE_REOPEN_STORAGE_KEY, desktopReopenArgs, finishForceClose } from "./lib/desktopReopen";
import { ANTIGRAVITY_CLOSE_PREFERENCE_STORAGE_KEY, CLAUDE_CLOSE_PREFERENCE_STORAGE_KEY } from "./lib/codexClosePreference";
import { useForceCloseCodexProcesses } from "./hooks/useForceCloseCodexProcesses";
import { AccountList, type AccountSort } from "./components/AccountList";
import { AccountCard } from "./components/AccountCard";
import { UpdateChecker } from "./components/UpdateChecker";
import { WindowResizeBorders } from "./components/WindowResizeBorders";
import { SwitcherIcon } from "./components/SwitcherIcon";
import { BetaBadge } from "./components/BetaBadge";
import { CloseAppDialog } from "./components/CloseAppDialog";
import { MaskIcon } from "./components/MaskIcon";
import { WarmupActions } from "./components/WarmupActions";
import type { AccountInfo, AccountWithUsage, CodexProcessInfo, DockDisplayMode, ExternalProvider, ProviderTab, ProviderWarmupSummary, UsageInfo, WarmupOutcome } from "./types";
import {
  exportFullBackupFile,
  importFullBackupFile,
  isTauriRuntime,
  invokeBackend,
} from "./lib/platform";
import {
  applyTheme,
  readStoredTheme,
  THEME_CHANGED_EVENT,
  THEME_STORAGE_KEY,
  type ThemeMode,
} from "./lib/theme";
import {
  AUTO_WARMUP_ACCOUNTS_STORAGE_KEY,
  AUTO_WARMUP_ALL_CHANGED_EVENT,
  AUTO_WARMUP_LEDGER_STORAGE_KEY,
  TIMED_WARMUP_LEDGER_STORAGE_KEY,
  readAutoWarmupAllEnabled,
  readTimedWarmupEnabled,
  readTimedWarmupTimes,
  writeAutoWarmupAllEnabled,
  writeTimedWarmupEnabled,
  writeTimedWarmupTimes,
} from "./lib/autoWarmup";
import {
  getAutoWarmupWindowKey,
  getAutoWarmupWindowKind,
  getDueAutoWarmupWindow,
  type AutoWarmupWindow,
  type AutoWarmupWindowKind,
} from "./lib/autoWarmupPolicy";
import { readProviderMaskedIds, toggleAllMasks, writeProviderMaskedIds } from "./lib/providerMasks";
import { getTauriWindow } from "./lib/tauriWindow";
import { finishSessionRecovery, readAutoResumeSessions, writeAutoResumeSessions, type RecoveryState } from "./lib/sessionRecovery";
import "./App.css";
import "./switcher.css";
import "./dashboard.css";
import type { AccountLayout } from "./components/AccountList";

const AddAccountModal = lazy(() => import("./components/AddAccountModal").then(m => ({ default: m.AddAccountModal })));
const AntigravityTab = lazy(() => import("./components/AntigravityTab").then(m => ({ default: m.AntigravityTab })));
const ProviderTabView = lazy(() => import("./components/ProviderTabView").then(m => ({ default: m.ProviderTabView })));

const AUTO_WARMUP_CHECK_INTERVAL_MS = 30 * 1000;
const AUTO_WARMUP_RETRY_BACKOFF_MS = 60 * 1000;
const LIMIT_FULL_THRESHOLD = 99.5;
const LIST_VIEW_KEY = "switcher-list-view";
const SWITCH_ACCOUNT_BLOCKED_EVENT = "switch-account-blocked";
const CLOSE_BEHAVIOR_REQUESTED_EVENT = "close-behavior-requested";
interface SwitchAccountBlockedPayload {
  /** Left out for Codex. */
  provider?: ExternalProvider;
  accountId?: string;
  error?: string;
}
interface CloseBehaviorRequestedPayload {
  requestId?: number;
}
type AutoWarmupLedger = Record<
  string,
  {
    lastSuccessfulWarmupAt?: number;
    lastAutoWindowKey?: string;
    lastAutoWindowKind?: AutoWarmupWindowKind;
  }
>;
// Desktop auto warm-ups run in the native scheduler (src-tauri/src/auto_warmup.rs)
// because macOS suspends this webview while the window is closed to the menu bar.
const NATIVE_AUTO_WARMUP_STARTED_EVENT = "auto-warmup-started";
const NATIVE_AUTO_WARMUP_FINISHED_EVENT = "auto-warmup-finished";
interface NativeAutoWarmupStartedPayload {
  accountId: string;
}
interface NativeAutoWarmupFinishedPayload {
  accountId: string;
  accountName: string;
  kind: AutoWarmupWindowKind;
  entry: AutoWarmupLedger[string] | null;
  error: string | null;
}
const isMacOs =
  typeof navigator !== "undefined" &&
  /(Mac|iPhone|iPod|iPad)/i.test(navigator.userAgent);

function readStoredStringArray(key: string): string[] {
  if (typeof window === "undefined") return [];
  try {
    const parsed = JSON.parse(window.localStorage.getItem(key) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter((item) => typeof item === "string") : [];
  } catch {
    return [];
  }
}

const PROVIDER_AUTO_WARMUP_FINISHED_EVENT = "provider-auto-warmup-finished";
interface ProviderAutoWarmupFinishedPayload {
  provider: ExternalProvider;
  accountId: string;
  accountName: string;
  outcome: WarmupOutcome | null;
  error: string | null;
}

const isLinux = typeof navigator !== "undefined" && /Linux/i.test(navigator.userAgent);

function describeDetails(summary: ProviderWarmupSummary): string {
  const { unconfirmed_accounts: unconfirmed, skipped_accounts: skipped } = summary;
  return (
    (unconfirmed > 0 ? `, ${unconfirmed} without a confirmed window` : "") +
    (skipped > 0 ? `, ${skipped} skipped (window already open, week used up or no Claude Code)` : "")
  );
}

function readStoredAutoWarmupLedger(): AutoWarmupLedger {
  if (typeof window === "undefined") return {};
  try {
    const parsed = JSON.parse(window.localStorage.getItem(AUTO_WARMUP_LEDGER_STORAGE_KEY) ?? "{}");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};

    const entries: Array<[string, AutoWarmupLedger[string]]> = [];
    for (const [accountId, value] of Object.entries(parsed)) {
      if (!value || typeof value !== "object" || Array.isArray(value)) continue;

      const entry: AutoWarmupLedger[string] = {};
      if (
        "lastSuccessfulWarmupAt" in value &&
        typeof value.lastSuccessfulWarmupAt === "number"
      ) {
        entry.lastSuccessfulWarmupAt = value.lastSuccessfulWarmupAt;
      }
      if ("lastAutoWindowKey" in value && typeof value.lastAutoWindowKey === "string") {
        entry.lastAutoWindowKey = value.lastAutoWindowKey;
      }
      if (
        "lastAutoWindowKind" in value &&
        (value.lastAutoWindowKind === "session" || value.lastAutoWindowKind === "weekly")
      ) {
        entry.lastAutoWindowKind = value.lastAutoWindowKind;
      }

      if (Object.keys(entry).length > 0) entries.push([accountId, entry]);
    }
    return Object.fromEntries(entries);
  } catch {
    return {};
  }
}

function readStoredTimedWarmupLedger(): Record<string, string> {
  if (typeof window === "undefined") return {};
  try {
    const parsed = JSON.parse(window.localStorage.getItem(TIMED_WARMUP_LEDGER_STORAGE_KEY) ?? "{}");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    return Object.fromEntries(
      Object.entries(parsed).filter(
        (entry): entry is [string, string] =>
          typeof entry[0] === "string" && typeof entry[1] === "string"
      )
    );
  } catch {
    return {};
  }
}

function isLimitFull(usedPercent: number | null | undefined): boolean {
  return usedPercent !== null && usedPercent !== undefined && usedPercent >= LIMIT_FULL_THRESHOLD;
}

function getTimedWarmupTargets(accounts: AccountWithUsage[]): AccountWithUsage[] {
  return accounts.filter(
    (account) =>
      account.usage &&
      !account.usageLoading &&
      !account.usage.error &&
      !isLimitFull(account.usage.secondary_used_percent)
  );
}

interface ListState {
  /** `null` while the search is closed. */
  searchQuery: string | null;
  sort: AccountSort;
}
const INITIAL_LIST_STATE: ListState = { searchQuery: null, sort: "deadline_asc" };

function App() {
  const {
    accounts,
    loading,
    error,
    loadAccounts,
    refreshUsage,
    refreshSingleUsage,
    warmupAccount,
    warmupAllAccounts,
    switchAccount,
    deleteAccount,
    renameAccount,
    importFromFile,
    exportAccountsSlimText,
    importAccountsSlimText,
    startOAuthLogin,
    completeOAuthLogin,
    cancelOAuthLogin,
    loadMaskedAccountIds,
    saveMaskedAccountIds,
  } = useAccounts();

  const [onlyAppTab, setOnlyAppTab] = useState<ProviderTab | null>(null);
  const [pickedTab, setActiveProvider] = useState<ProviderTab | null>(null);
  const activeProvider = pickedTab ?? onlyAppTab ?? "codex";
  useEffect(() => {
    void invokeBackend<ProviderTab | null>("get_only_app_tab", { usesAntigravity: readsQuotaAlone() })
      .then(setOnlyAppTab)
      .catch(() => {});
  }, []);
  // A click reports its tab itself, also one on the tab already shown
  const shownAlone = pickedTab === null ? activeProvider : null;
  useEffect(() => {
    if (shownAlone) selectTrayTab(shownAlone, false);
  }, [shownAlone]);
  const pickTab = (tab: ProviderTab) => {
    setActiveProvider(tab);
    selectTrayTab(tab, true);
  };
  const activeExternalProvider = activeProvider === "claude" ? activeProvider : null;
  // Its account is chosen in Antigravity itself, so there is no list to manage
  const isAntigravity = activeProvider === "antigravity";
  const providerState = useProviderAccounts(activeExternalProvider);
  const claudeAuto = useClaudeAutoWarmup(activeProvider === "claude");
  const [providerMaskedIds, setProviderMaskedIds] = useState(readProviderMaskedIds);
  useEffect(() => writeProviderMaskedIds(providerMaskedIds), [providerMaskedIds]);
  const [providerAddOpen, setProviderAddOpen] = useState(false);
  const [providerCloseOpen, setProviderCloseOpen] = useState(false);
  const [antigravityCloseOpen, setAntigravityCloseOpen] = useState(false);
  const [antigravityOpening, setAntigravityOpening] = useState(false);
  const [providerPendingSwitchId, setProviderPendingSwitchId] = useState<string | null>(null);
  const [providerRefreshing, setProviderRefreshing] = useState(false);
  const [providerWarmingAll, setProviderWarmingAll] = useState(false);
  const [providerOpeningApp, setProviderOpeningApp] = useState(false);
  const [isAddModalOpen, setIsAddModalOpen] = useState(false);
  const [reloginAccount, setReloginAccount] = useState<AccountInfo | null>(null);
  const [isConfigModalOpen, setIsConfigModalOpen] = useState(false);
  const [configModalMode, setConfigModalMode] = useState<"slim_export" | "slim_import">(
    "slim_export"
  );
  const [configPayload, setConfigPayload] = useState("");
  const [configModalError, setConfigModalError] = useState<string | null>(null);
  const [configCopied, setConfigCopied] = useState(false);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [deleteConfirmId, setDeleteConfirmId] = useState<string | null>(null);
  const [processInfo, setProcessInfo] = useState<CodexProcessInfo | null>(null);
  const [pendingSwitchAccountId, setPendingSwitchAccountId] = useState<string | null>(null);
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [isOpeningCodex, setIsOpeningCodex] = useState(false);
  const [isExportingSlim, setIsExportingSlim] = useState(false);
  const [isImportingSlim, setIsImportingSlim] = useState(false);
  const [isExportingFull, setIsExportingFull] = useState(false);
  const [isImportingFull, setIsImportingFull] = useState(false);
  const [isWarmingAll, setIsWarmingAll] = useState(false);
  const [warmingUpId, setWarmingUpId] = useState<string | null>(null);
  const [refreshSuccess, setRefreshSuccess] = useState(false);
  const [warmupToast, setWarmupToast] = useState<{
    message: string;
    isError: boolean;
  } | null>(null);
  const [autoWarmupAllEnabled, setAutoWarmupAllEnabled] = useState(() => {
    return readAutoWarmupAllEnabled();
  });
  const [autoWarmupAccountIds, setAutoWarmupAccountIds] = useState<Set<string>>(
    () => new Set(readStoredStringArray(AUTO_WARMUP_ACCOUNTS_STORAGE_KEY))
  );
  const [autoWarmupLedger, setAutoWarmupLedger] =
    useState<AutoWarmupLedger>(() => readStoredAutoWarmupLedger());
  const [autoWarmupRunningIds, setAutoWarmupRunningIds] = useState<Set<string>>(
    new Set()
  );
  const [timedWarmupEnabled, setTimedWarmupEnabled] = useState(() =>
    readTimedWarmupEnabled()
  );
  const [timedWarmupTimes, setTimedWarmupTimes] = useState<string[]>(() =>
    readTimedWarmupTimes()
  );
  const [timedWarmupRunning, setTimedWarmupRunning] = useState(false);
  const [maskedAccounts, setMaskedAccounts] = useState<Set<string>>(new Set());
  const listedCount = (activeExternalProvider ? providerState.accounts : accounts).length;
  const isAccountSearchEnabled = !isAntigravity && listedCount > 0;
  const [listStates, setListStates] = useState<Record<ProviderTab, ListState>>({
    codex: INITIAL_LIST_STATE,
    claude: INITIAL_LIST_STATE,
    antigravity: INITIAL_LIST_STATE,
  });
  const { searchQuery, sort } = listStates[activeProvider];
  const changeListState = useCallback(
    (next: Partial<ListState>) =>
      setListStates((prev) => ({
        ...prev,
        [activeProvider]: { ...prev[activeProvider], ...next },
      })),
    [activeProvider]
  );
  const [isActionsMenuOpen, setIsActionsMenuOpen] = useState(false);
  const [isNavMenuOpen, setIsNavMenuOpen] = useState(false);
  const [diagnosticsOpen, setDiagnosticsOpen] = useState(false);
  const [layout, setLayout] = useState<AccountLayout>(() => {
    try {
      const saved = localStorage.getItem(LIST_VIEW_KEY);
      return saved === "list" || saved === "grid" ? saved : "dashboard";
    } catch { return "dashboard"; }
  });
  const changeLayout = (next: AccountLayout) => {
    setLayout(next);
    try { localStorage.setItem(LIST_VIEW_KEY, next); } catch { /* Session only */ }
  };
  const [isSettingsOpen, setIsSettingsOpen] = useState(false);
  const [autoResumeSessions, setAutoResumeSessions] = useState(() => readAutoResumeSessions());
  const [recoveryState, setRecoveryState] = useState<RecoveryState | null>(null);
  const [autoSwitchEnabled, setAutoSwitchEnabled] = useState(readAutoSwitchEnabled);
  const autoSwitchEnabledRef = useRef(autoSwitchEnabled);
  autoSwitchEnabledRef.current = autoSwitchEnabled;
  const [isCompletingForceClose, setIsCompletingForceClose] = useState(false);
  const toastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const forceCloseInFlightRef = useRef(false);
  const providerSwitchInFlightRef = useRef(false);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void import("@tauri-apps/api/event").then(async ({ listen }) => {
      const stop = await listen("desktop-reopen-settings-requested", () => {
        // The app menu asks for a setting of Codex
        setActiveProvider("codex");
        setIsSettingsOpen(true);
      });
      if (disposed) stop();
      else unlisten = stop;
    }).catch((err) => console.error("Failed to listen for settings requests:", err));
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const actionsMenuRef = useRef<HTMLDivElement | null>(null);
  const navMenuRef = useRef<HTMLDivElement | null>(null);
  const [themeMode, setThemeMode] = useState<ThemeMode>(readStoredTheme);
  const [isWindowMaximized, setIsWindowMaximized] = useState(false);
  const [closeBehaviorPromptOpen, setCloseBehaviorPromptOpen] = useState(false);
  const [closeBehaviorDontAskAgain, setCloseBehaviorDontAskAgain] = useState(false);
  const [isCompletingCloseBehavior, setIsCompletingCloseBehavior] = useState(false);
  const dockPrompt = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const prompt = dockPrompt.current;
    if (!prompt || !closeBehaviorPromptOpen) return;
    // The Dock choice must remain actionable over a modal Settings window.
    prompt.showModal();
    return () => prompt.close();
  }, [closeBehaviorPromptOpen]);
  const accountsRef = useRef(accounts);
  const autoWarmupAccountIdsRef = useRef(autoWarmupAccountIds);
  const autoWarmupLedgerRef = useRef(autoWarmupLedger);
  const autoWarmupRunningIdsRef = useRef(autoWarmupRunningIds);
  const autoWarmupRetryAfterRef = useRef<Record<string, number>>({});
  const timedWarmupRunningRef = useRef(timedWarmupRunning);
  // Tracks the last calendar date (YYYY-MM-DD) each scheduled time fired on,
  // so each time triggers at most once per day.
  const timedWarmupLastFireRef = useRef<Record<string, string>>(readStoredTimedWarmupLedger());

  useEffect(() => {
    accountsRef.current = accounts;
  }, [accounts]);

  useEffect(() => {
    // An empty list may still be loading
    if (listedCount > 0 && !isAccountSearchEnabled && searchQuery) {
      changeListState({ searchQuery: "" });
    }
  }, [changeListState, isAccountSearchEnabled, listedCount, searchQuery]);

  useEffect(() => {
    autoWarmupAccountIdsRef.current = autoWarmupAccountIds;
  }, [autoWarmupAccountIds]);

  useEffect(() => {
    autoWarmupRunningIdsRef.current = autoWarmupRunningIds;
  }, [autoWarmupRunningIds]);

  useEffect(() => {
    timedWarmupRunningRef.current = timedWarmupRunning;
  }, [timedWarmupRunning]);

  useEffect(() => {
    try {
      writeTimedWarmupEnabled(timedWarmupEnabled);
    } catch {
      // Ignore storage errors; timed warm-up still works for the current session.
    }
  }, [timedWarmupEnabled]);

  useEffect(() => {
    try {
      writeTimedWarmupTimes(timedWarmupTimes);
    } catch {
      // Ignore storage errors; timed warm-up still works for the current session.
    }
  }, [timedWarmupTimes]);

  useEffect(() => {
    if (loading || error) return;

    const validAccountIds = new Set(accounts.map((account) => account.id));

    setAutoWarmupAccountIds((prev) => {
      const next = new Set(Array.from(prev).filter((id) => validAccountIds.has(id)));
      return next.size === prev.size ? prev : next;
    });

    setAutoWarmupLedger((prev) => {
      const next = Object.fromEntries(
        Object.entries(prev).filter(([accountId]) => validAccountIds.has(accountId))
      );
      return Object.keys(next).length === Object.keys(prev).length ? prev : next;
    });

    for (const accountId of Object.keys(autoWarmupRetryAfterRef.current)) {
      if (!validAccountIds.has(accountId)) {
        delete autoWarmupRetryAfterRef.current[accountId];
      }
    }
  }, [accounts, error, loading]);

  useEffect(() => {
    autoWarmupLedgerRef.current = autoWarmupLedger;
    try {
      window.localStorage.setItem(
        AUTO_WARMUP_LEDGER_STORAGE_KEY,
        JSON.stringify(autoWarmupLedger)
      );
    } catch {
      // Ignore storage errors; auto warm-up still works for the current session.
    }
  }, [autoWarmupLedger]);

  useEffect(() => {
    try {
      writeAutoWarmupAllEnabled(autoWarmupAllEnabled);
    } catch {
      // Ignore storage errors; auto warm-up still works for the current session.
    }

    if (isTauriRuntime()) {
      void import("@tauri-apps/api/event")
        .then(({ emit }) => emit(AUTO_WARMUP_ALL_CHANGED_EVENT, autoWarmupAllEnabled))
        .catch((err) => console.error("Failed to sync tray auto warm-up:", err));
      // The ledger rides along so history from older builds migrates in the
      // same write that enables the native scheduler (newer entries win).
      void invokeBackend("set_auto_warmup_config", {
        enabledAll: autoWarmupAllEnabled,
        ledger: autoWarmupLedgerRef.current,
      }).catch((err) => console.error("Failed to sync native auto warm-up:", err));
    }
  }, [autoWarmupAllEnabled]);

  useEffect(() => {
    try {
      window.localStorage.setItem(
        AUTO_WARMUP_ACCOUNTS_STORAGE_KEY,
        JSON.stringify(Array.from(autoWarmupAccountIds))
      );
    } catch {
      // Ignore storage errors; auto warm-up still works for the current session.
    }

    if (isTauriRuntime()) {
      void invokeBackend("set_auto_warmup_config", {
        accountIds: Array.from(autoWarmupAccountIds),
        ledger: autoWarmupLedgerRef.current,
      }).catch((err) => console.error("Failed to sync native auto warm-up:", err));
    }
  }, [autoWarmupAccountIds]);

  const handleTitlebarDrag = useCallback(
    (event: React.MouseEvent<HTMLDivElement>) => {
      if (!isTauriRuntime() || event.button !== 0) return;
      void getTauriWindow()?.startDragging();
    },
    []
  );

  const handleTitlebarDoubleClick = useCallback(() => {
    if (!isTauriRuntime()) return;
    void getTauriWindow()?.toggleMaximize();
  }, []);

  const toggleMask = (accountId: string) => {
    setMaskedAccounts((prev) => {
      const next = new Set(prev);
      if (next.has(accountId)) {
        next.delete(accountId);
      } else {
        next.add(accountId);
      }
      void saveMaskedAccountIds(Array.from(next));
      return next;
    });
  };

  const allMasked =
    accounts.length > 0 && accounts.every((account) => maskedAccounts.has(account.id));

  const toggleMaskAll = () => {
    setMaskedAccounts((prev) => {
      const shouldMaskAll = !accounts.every((account) => prev.has(account.id));
      const next = shouldMaskAll ? new Set(accounts.map((account) => account.id)) : new Set<string>();
      void saveMaskedAccountIds(Array.from(next));
      return next;
    });
  };

  const checkProcesses = useCallback(async () => {
    try {
      const info = await invokeBackend<CodexProcessInfo>("check_codex_processes");
      setProcessInfo((prev) => keepProcessInfo(prev, info));
      return info;
    } catch (err) {
      console.error("Failed to check processes:", err);
      return null;
    }
  }, []);

  // Check processes on mount and periodically
  useEffect(() => {
    checkProcesses();
    const interval = setInterval(checkProcesses, 5000);
    return () => clearInterval(interval);
  }, [checkProcesses]);

  // Load masked accounts from storage on mount
  useEffect(() => {
    loadMaskedAccountIds().then((ids) => {
      if (ids.length > 0) {
        setMaskedAccounts(new Set(ids));
      }
    });
  }, [loadMaskedAccountIds]);

  useEffect(() => {
    if (!isActionsMenuOpen) return;

    const handleClickOutside = (event: MouseEvent) => {
      if (!actionsMenuRef.current) return;
      if (!actionsMenuRef.current.contains(event.target as Node)) {
        setIsActionsMenuOpen(false);
      }
    };

    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, [isActionsMenuOpen]);

  useEffect(() => {
    if (!isNavMenuOpen) return;

    const handleClickOutside = (event: MouseEvent) => {
      if (!navMenuRef.current) return;
      if (!navMenuRef.current.contains(event.target as Node)) {
        setIsNavMenuOpen(false);
      }
    };

    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, [isNavMenuOpen]);

  useEffect(() => {
    applyTheme(themeMode);
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, themeMode);
    } catch {
      // Ignore storage errors; theme still works for current session.
    }

    if (isTauriRuntime()) {
      void import("@tauri-apps/api/event")
        .then(({ emit }) => emit(THEME_CHANGED_EVENT, themeMode))
        .catch((err) => console.error("Failed to sync tray theme:", err));
    }
  }, [themeMode]);

  useEffect(() => {
    if (!isTauriRuntime() || isMacOs) return;

    const appWindow = getTauriWindow();
    if (!appWindow) return;

    let unlisten: (() => void) | undefined;

    const syncMaximizedState = async () => {
      try {
        setIsWindowMaximized(await appWindow.isMaximized());
      } catch (err) {
        console.error("Failed to read window state:", err);
      }
    };

    void syncMaximizedState();

    appWindow
      .onResized(() => {
        void syncMaximizedState();
      })
      .then((fn) => {
        unlisten = fn;
      })
      .catch((err) => {
        console.error("Failed to watch window resize:", err);
      });

    return () => {
      unlisten?.();
    };
  }, []);

  const handleSwitch = async (accountId: string) => {
    if (autoSwitcher.switching.current || forceCloseInFlightRef.current) return;
    autoSwitcher.cancelCheck();
    try {
      setSwitchingId(accountId);
      const latestProcessInfo = await checkProcesses();
      if (!latestProcessInfo) {
        showWarmupToast("Could not check running Codex processes. Try again.", true);
        return;
      }
      if (!latestProcessInfo.can_switch) {
        setPendingSwitchAccountId(accountId);
        setForceCloseConfirmOpen(true);
        return;
      }

      await switchAccount(accountId);
    } catch (err) {
      console.error("Failed to switch account:", err);
      const latestProcessInfo = await checkProcesses();
      if (latestProcessInfo && !latestProcessInfo.can_switch) {
        setPendingSwitchAccountId(accountId);
        setForceCloseConfirmOpen(true);
      } else {
        showWarmupToast(`Switch failed: ${formatWarmupError(err)}`, true);
      }
    } finally {
      setSwitchingId(null);
    }
  };

  const handleDelete = async (accountId: string) => {
    if (deleteConfirmId !== accountId) {
      setDeleteConfirmId(accountId);
      setTimeout(() => setDeleteConfirmId(null), 3000);
      return;
    }

    try {
      await deleteAccount(accountId);
      setDeleteConfirmId(null);
    } catch (err) {
      console.error("Failed to delete account:", err);
    }
  };

  const handleRefresh = async () => {
    setIsRefreshing(true);
    setRefreshSuccess(false);
    try {
      await refreshUsage(undefined, { refreshMetadata: true });
      setRefreshSuccess(true);
      setTimeout(() => setRefreshSuccess(false), 2000);
    } finally {
      setIsRefreshing(false);
    }
  };

  const showWarmupToast = useCallback((message: string, isError = false) => {
    if (toastTimerRef.current) clearTimeout(toastTimerRef.current);
    setWarmupToast({ message, isError });
    toastTimerRef.current = setTimeout(() => setWarmupToast(null), isError ? 10000 : 2500);
  }, []);

  const formatWarmupError = useCallback((err: unknown) => {
    if (!err) return "Unknown error";
    if (err instanceof Error && err.message) return err.message;
    if (typeof err === "string") return err;
    try {
      return JSON.stringify(err);
    } catch {
      return "Unknown error";
    }
  }, []);

  const markSuccessfulWarmup = useCallback(
    (accountId: string, timestamp = Date.now(), window?: AutoWarmupWindow) => {
      delete autoWarmupRetryAfterRef.current[accountId];
      setAutoWarmupLedger((prev) => ({
        ...prev,
        [accountId]: {
          lastSuccessfulWarmupAt: timestamp,
          ...(window
            ? {
                lastAutoWindowKey: getAutoWarmupWindowKey(window),
                lastAutoWindowKind: window.kind,
              }
            : {}),
        },
      }));
    },
    []
  );

  const {
    forceCloseConfirmOpen,
    setForceCloseConfirmOpen,
    isForceClosingCodex: isKillingCodex,
    closeCodexProcesses,
  } = useForceCloseCodexProcesses({
    processCount: processInfo?.count ?? 0,
    checkProcesses,
    showToast: showWarmupToast,
    formatError: formatWarmupError,
  });
  const isForceClosingCodex = isKillingCodex || isCompletingForceClose;
  const desktopReopen = useDesktopReopen(forceCloseConfirmOpen);
  const codexClose = useCodexClosePreference(forceCloseConfirmOpen);
  const claudeReopen = useDesktopReopen(
    providerCloseOpen,
    CLAUDE_REOPEN_STORAGE_KEY,
    !isLinux,
    desktopReopen.preference
  );
  const claudeClose = useCodexClosePreference(
    providerCloseOpen,
    CLAUDE_CLOSE_PREFERENCE_STORAGE_KEY,
    codexClose.preference
  );
  const antigravityClose = useCodexClosePreference(
    antigravityCloseOpen,
    ANTIGRAVITY_CLOSE_PREFERENCE_STORAGE_KEY,
    codexClose.preference,
    true
  );
  const savePreference = (save: () => void) => {
    try {
      save();
    } catch (err) {
      showWarmupToast(`Could not save preference: ${formatWarmupError(err)}`, true);
    }
  };

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let unlistenAutoWarmup: (() => void) | undefined;
    let unlistenCloseBehavior: (() => void) | undefined;

    void (async () => {
      if (!isTauriRuntime()) return;
      const { listen } = await import("@tauri-apps/api/event");
      unlisten = await listen<SwitchAccountBlockedPayload>(
        SWITCH_ACCOUNT_BLOCKED_EVENT,
        async (event) => {
          const provider = event.payload?.provider;
          if (
            provider
              ? providerSwitchInFlightRef.current
              : forceCloseInFlightRef.current || autoSwitcher.switching.current
          ) {
            showWarmupToast("An account switch is already in progress. Try again when it finishes.", true);
            return;
          }
          if (provider) {
            setActiveProvider(provider);
            setProviderPendingSwitchId(event.payload.accountId ?? null);
            setProviderCloseOpen(true);
            return;
          }
          autoSwitcher.cancelCheck();
          const latestProcessInfo = await checkProcesses();
          const accountId = event.payload?.accountId;

          if (accountId && latestProcessInfo && !latestProcessInfo.can_switch) {
            setPendingSwitchAccountId(accountId);
            setForceCloseConfirmOpen(true);
            return;
          }

          if (accountId && latestProcessInfo?.can_switch) {
            try {
              setSwitchingId(accountId);
              await switchAccount(accountId);
              setPendingSwitchAccountId(null);
              showWarmupToast("Switched account from tray.");
            } catch (err) {
              console.error("Failed to retry tray account switch:", err);
              showWarmupToast(`Switch failed: ${formatWarmupError(err)}`, true);
            } finally {
              setSwitchingId(null);
            }
            return;
          }

          showWarmupToast(
            event.payload?.error || "Account switch was blocked.",
            true
          );
        }
      );
      unlistenAutoWarmup = await listen<boolean>(
        AUTO_WARMUP_ALL_CHANGED_EVENT,
        ({ payload }) => {
          if (typeof payload === "boolean") {
            setAutoWarmupAllEnabled(payload);
          }
        }
      );
      unlistenCloseBehavior = await listen<CloseBehaviorRequestedPayload>(
        CLOSE_BEHAVIOR_REQUESTED_EVENT,
        ({ payload }) => {
          const requestId = payload?.requestId;
          if (typeof requestId === "number") {
            void invokeBackend("ack_close_behavior_prompt", { requestId });
          }
          setCloseBehaviorDontAskAgain(false);
          setCloseBehaviorPromptOpen(true);
        }
      );
    })();

    return () => {
      unlisten?.();
      unlistenAutoWarmup?.();
      unlistenCloseBehavior?.();
    };
  }, [checkProcesses, formatWarmupError, setForceCloseConfirmOpen, showWarmupToast, switchAccount]);

  const handleCloseBehaviorChoice = useCallback(
    async (mode: DockDisplayMode) => {
      try {
        setIsCompletingCloseBehavior(true);
        await invokeBackend("complete_close_behavior", {
          mode,
          dontAskAgain: closeBehaviorDontAskAgain,
        });
        setCloseBehaviorPromptOpen(false);
      } catch (err) {
        console.error("Failed to complete close behavior:", err);
        showWarmupToast(`Close failed: ${formatWarmupError(err)}`, true);
      } finally {
        setIsCompletingCloseBehavior(false);
      }
    },
    [closeBehaviorDontAskAgain, formatWarmupError, showWarmupToast]
  );

  const saveAutoResumeSessions = (enabled: boolean) => {
    try {
      writeAutoResumeSessions(enabled);
      setAutoResumeSessions(enabled);
    } catch (err) {
      showWarmupToast(`Could not save auto-resume preference: ${formatWarmupError(err)}`, true);
    }
  };

  const handleForceCloseConfirm = async () => {
    if (forceCloseInFlightRef.current || desktopReopen.checking) return;
    forceCloseInFlightRef.current = true;
    const accountId = pendingSwitchAccountId;
    const shouldReopen = desktopReopen.available && desktopReopen.reopen;
    let preparedRecoveryCount = 0;
    let reopened = false;
    let closeStarted = false;
    setIsCompletingForceClose(true);
    try {
      if (accountId && autoResumeSessions && shouldReopen) {
        preparedRecoveryCount = await invokeBackend<number>("prepare_codex_session_recovery");
      }
      try {
        desktopReopen.rememberSelection();
      } catch (err) {
        showWarmupToast(`Could not save preference: ${formatWarmupError(err)}`, true);
      }
      try {
        codexClose.rememberSelection();
      } catch (err) {
        showWarmupToast(`Could not save close preference: ${formatWarmupError(err)}`, true);
      }
      closeStarted = true;
      const result = await closeCodexProcesses(shouldReopen, codexClose.forceClose);
      if (!result?.processInfo?.can_switch) {
        if (preparedRecoveryCount > 0) {
          await invokeBackend("cancel_codex_session_recovery").catch(() => undefined);
        }
        return;
      }

      await finishForceClose(
        { canSwitch: true, reopenToken: result.reopenToken },
        accountId ? async () => {
          setSwitchingId(accountId);
          await switchAccount(accountId);
          showWarmupToast(`Switched account after ${codexClose.forceClose ? "force closing" : "closing"} Codex.`);
        } : null,
        async (token) => {
          try {
            await invokeBackend("reopen_closed_codex_desktop", {
              ...desktopReopenArgs(token),
              recoverGoals: preparedRecoveryCount > 0,
              expectedAccountId: accountId,
            });
            reopened = true;
            showWarmupToast(accountId ? "Account switched. Codex desktop reopened." : "Codex desktop reopened.");
          } catch (err) {
            showWarmupToast(`Codex closed${accountId ? " and account switched" : ""}, but reopening failed: ${formatWarmupError(err)}`, true);
          }
        },
      );
      const recoveryCount = preparedRecoveryCount;
      preparedRecoveryCount = 0;
      await finishSessionRecovery({
        preparedCount: recoveryCount,
        reopened,
        enabled: autoResumeSessions,
        hasAccountSwitch: !!accountId,
        invoke: invokeBackend,
        onStateChange: setRecoveryState,
        formatError: formatWarmupError,
      });
      if (shouldReopen && !result.reopenToken) {
        showWarmupToast("No closed desktop app could be identified for reopening. Open Codex manually.", true);
      }
    } catch (err) {
      if (preparedRecoveryCount > 0) {
        await invokeBackend("cancel_codex_session_recovery").catch(() => undefined);
      }
      // The target is cleared below, so an open dialog would only close Codex.
      setForceCloseConfirmOpen(false);
      console.error("Failed to close Codex and switch account:", err);
      showWarmupToast(closeStarted
        ? `Switch failed after closing Codex: ${formatWarmupError(err)}`
        : `Could not check running conversations, so Codex was left open and the account was not switched: ${formatWarmupError(err)}`, true);
    } finally {
      setPendingSwitchAccountId(null);
      setSwitchingId(null);
      setIsCompletingForceClose(false);
      forceCloseInFlightRef.current = false;
      void checkProcesses();
    }
  };

  const autoSwitcher = useQuotaAutoSwitch({
    enabled: autoSwitchEnabled,
    blocked: () => forceCloseInFlightRef.current || switchingId !== null || forceCloseConfirmOpen || isSettingsOpen || diagnosticsOpen || !!document.querySelector(".dash-manage[open]") || isAddModalOpen || reloginAccount !== null || loading,
    switchAccount: async (target, sourceId, reopen) => {
      if (reopen) {
        if (forceCloseInFlightRef.current) throw new Error("Another close or switch is in progress");
        forceCloseInFlightRef.current = true;
        setIsCompletingForceClose(true);
        try {
          await runAutomaticDesktopSwitch({
            accountId: target.id,
            sourceId,
            forceClose: codexClose.preference === "force",
            autoResumeSessions,
            isAutoSwitchEnabled: () => autoSwitchEnabledRef.current,
            invoke: invokeBackend,
            closeProcesses: closeCodexProcesses,
            switchAccount: async (accountId, expectedActiveId) => {
              setSwitchingId(accountId);
              await switchAccount(accountId, expectedActiveId);
            },
            onRecoveryStateChange: setRecoveryState,
            showToast: showWarmupToast,
            formatError: formatWarmupError,
          });
        } finally {
          setSwitchingId(null);
          setIsCompletingForceClose(false);
          forceCloseInFlightRef.current = false;
          void checkProcesses();
        }
      } else {
        setSwitchingId(target.id);
        try {
          const current = await invokeBackend<AccountInfo | null>("get_live_active_account_info");
          if (current?.id !== sourceId) throw new Error("The active account changed before switching");
          if (!autoSwitchEnabledRef.current) throw new Error("Auto-switch was turned off");
          await switchAccount(target.id, sourceId);
        } finally { setSwitchingId(null); }
      }
    },
  });

  const saveAutoSwitchEnabled = (enabled: boolean) => {
    try {
      window.localStorage.setItem(AUTO_SWITCH_STORAGE_KEY, String(enabled));
      autoSwitchEnabledRef.current = enabled;
      setAutoSwitchEnabled(enabled);
    } catch (error) {
      showWarmupToast(`Could not save auto-switch preference: ${formatWarmupError(error)}`, true);
    }
  };

  const handleWarmupAccount = async (accountId: string, accountName: string) => {
    try {
      setWarmingUpId(accountId);
      await warmupAccount(accountId);
      markSuccessfulWarmup(accountId);
      showWarmupToast(`Warm-up sent for ${accountName}`);
    } catch (err) {
      console.error("Failed to warm up account:", err);
      showWarmupToast(
        `Warm-up failed for ${accountName}: ${formatWarmupError(err)}`,
        true
      );
    } finally {
      setWarmingUpId(null);
    }
  };

  const handleProviderWarmupAll = async () => {
    setProviderWarmingAll(true);
    try {
      const summary = await providerState.warmupAllAccounts();
      if (summary.total_accounts === 0) {
        showWarmupToast("No accounts available for warm-up", true);
      } else if (summary.failed_account_ids.length === 0) {
        showWarmupToast(
          summary.warmed_accounts === 0
            ? `Nothing sent${describeDetails(summary)}`
            : `Warm-up sent for ${summary.warmed_accounts} account${summary.warmed_accounts === 1 ? "" : "s"}${describeDetails(summary)}`,
          summary.unconfirmed_accounts > 0
        );
      } else {
        showWarmupToast(
          `Warmed ${summary.warmed_accounts}/${summary.total_accounts}. Failed: ${summary.failed_account_ids.length}${describeDetails(summary)}`,
          true
        );
      }
    } catch (err) {
      showWarmupToast(`Warm-up all failed: ${formatWarmupError(err)}`, true);
    } finally {
      setProviderWarmingAll(false);
    }
  };

  const refreshProviderUsage = providerState.refreshUsage;
  const warmUpClaudeOnTime = useCallback(async () => {
    try {
      const summary = await invokeBackend<ProviderWarmupSummary>("provider_warmup_all_accounts", {
        provider: "claude",
      });
      if (summary.warmed_accounts && activeExternalProvider === "claude") void refreshProviderUsage();
      if (summary.total_accounts === 0) return;
      const failed = summary.failed_account_ids.length;
      showWarmupToast(
        `Timed Claude warm-up: ${summary.warmed_accounts} ok${failed ? `, ${failed} failed` : ""}${describeDetails(summary)}`,
        failed > 0 || summary.unconfirmed_accounts > 0
      );
    } catch (err) {
      console.error("Timed Claude warm-up failed:", err);
      showWarmupToast("Timed Claude warm-up failed", true);
    }
  }, [activeExternalProvider, refreshProviderUsage, showWarmupToast]);
  const changeClaudeAuto = (next: { enabledAll?: boolean; accountIds?: string[] }) =>
    claudeAuto
      .change(next)
      .catch((err) =>
        showWarmupToast(`Could not change auto warm-up: ${formatWarmupError(err)}`, true)
      );
  const refreshProviderAccount = providerState.refreshSingleUsage;
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void (async () => {
      const { listen } = await import("@tauri-apps/api/event");
      const stop = await listen<ProviderAutoWarmupFinishedPayload>(
        PROVIDER_AUTO_WARMUP_FINISHED_EVENT,
        ({ payload }) => {
          const name = readProviderMaskedIds().has(payload.accountId)
            ? "a hidden account"
            : payload.accountName;
          if (payload.error) {
            showWarmupToast(
              `Auto warm-up failed for ${name}: ${payload.error}`,
              true
            );
            return;
          }
          const isUnconfirmed = payload.outcome === "unconfirmed";
          showWarmupToast(
            `Auto 5h warm-up sent for ${name}${isUnconfirmed ? ", without a confirmed window" : ""}`,
            isUnconfirmed
          );
          if (activeExternalProvider === payload.provider) {
            void refreshProviderAccount(payload.accountId).catch(() => {});
          }
        }
      );
      if (disposed) stop();
      else unlisten = stop;
    })().catch((err) => console.error("Failed to listen for Claude auto warm-ups:", err));
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [activeExternalProvider, refreshProviderAccount, showWarmupToast]);
  const claudeTimer = useProviderTimedWarmup("claude", warmUpClaudeOnTime);
  const antigravity = useAntigravity(isAntigravity, !isLinux, showWarmupToast);

  const handleWarmupAll = async () => {
    try {
      setIsWarmingAll(true);
      const summary = await warmupAllAccounts();
      if (summary.total_accounts === 0) {
        showWarmupToast("No accounts available for warm-up", true);
        return;
      }

      const warmedAt = Date.now();
      const failedAccountIds = new Set(summary.failed_account_ids);
      accounts.forEach((account) => {
        if (!failedAccountIds.has(account.id)) {
          markSuccessfulWarmup(account.id, warmedAt);
        }
      });

      if (summary.failed_account_ids.length === 0) {
        showWarmupToast(
          `Warm-up sent for all ${summary.warmed_accounts} account${
            summary.warmed_accounts === 1 ? "" : "s"
          }`
        );
      } else {
        showWarmupToast(
          `Warmed ${summary.warmed_accounts}/${summary.total_accounts}. Failed: ${summary.failed_account_ids.length}`,
          true
        );
      }
    } catch (err) {
      console.error("Failed to warm up all accounts:", err);
      showWarmupToast(`Warm-up all failed: ${formatWarmupError(err)}`, true);
    } finally {
      setIsWarmingAll(false);
    }
  };

  const toggleAutoWarmupAccount = (accountId: string) => {
    setAutoWarmupAccountIds((prev) => {
      const next = new Set(prev);
      if (next.has(accountId)) {
        next.delete(accountId);
      } else {
        next.add(accountId);
      }
      return next;
    });
  };

  const getDueAutoWarmupForAccount = useCallback(
    (accountId: string, usage: UsageInfo | undefined) => {
      return getDueAutoWarmupWindow(usage, autoWarmupLedgerRef.current[accountId]);
    },
    []
  );

  const formatWindowDuration = (minutes: number | null | undefined): string => {
    if (!minutes || minutes <= 0) return "";
    if (minutes < 24 * 60) {
      return `${Math.ceil(minutes / 60)}h`;
    }
    return `${Math.ceil(minutes / (24 * 60))}d`;
  };

  const getAutoWarmupLabel = useCallback(
    (
      usage: UsageInfo | undefined,
      isEnabled: boolean,
      isRunning: boolean
    ) => {
      if (isRunning) return "Warming...";
      if (!isEnabled) return "off";
      if (!usage || usage.error) return "on";

      const windowKind = getAutoWarmupWindowKind(usage);
      if (windowKind === "session" && isLimitFull(usage.secondary_used_percent)) {
        const weeklyDuration = formatWindowDuration(usage.secondary_window_minutes);
        return weeklyDuration ? `Waiting ${weeklyDuration}` : "Waiting reset";
      }
      if (windowKind === "session") {
        return formatWindowDuration(usage.primary_window_minutes) || "5h";
      }
      if (windowKind === "weekly") {
        return formatWindowDuration(usage.secondary_window_minutes) || "7d";
      }

      return "on";
    },
    []
  );

  const headerAutoWarmupLabel = useMemo(() => {
    if (autoWarmupRunningIds.size > 0) return "Auto warming...";
    return autoWarmupAllEnabled || autoWarmupAccountIds.size > 0
      ? "Auto: on"
      : "Auto: off";
  }, [autoWarmupAccountIds.size, autoWarmupAllEnabled, autoWarmupRunningIds]);

  const timedWarmupTargetsReady = useMemo(
    () =>
      accounts.length > 0 &&
      accounts.every((account) => account.usage && !account.usageLoading),
    [accounts]
  );

  const timedWarmupTargetCount = useMemo(
    () => getTimedWarmupTargets(accounts).length,
    [accounts]
  );

  const backOffAutoWarmupRetry = useCallback((accountId: string) => {
    autoWarmupRetryAfterRef.current[accountId] =
      Date.now() + AUTO_WARMUP_RETRY_BACKOFF_MS;
  }, []);

  const runAutoWarmupForAccount = useCallback(
    async (accountId: string, accountName: string) => {
      setAutoWarmupRunningIds((prev) => new Set(prev).add(accountId));

      try {
        let freshUsage: UsageInfo;
        try {
          freshUsage = await refreshSingleUsage(accountId);
        } catch (err) {
          console.error("Auto warm-up usage refresh failed:", err);
          backOffAutoWarmupRetry(accountId);
          return;
        }

        const window = getDueAutoWarmupForAccount(accountId, freshUsage);
        if (!window) return;

        await warmupAccount(accountId);
        markSuccessfulWarmup(accountId, Date.now(), window);
        const modeLabel = window.kind === "session" ? "5h" : "weekly";
        showWarmupToast(`Auto ${modeLabel} warm-up sent for ${accountName}`);
      } catch (err) {
        console.error("Auto warm-up failed:", err);
        backOffAutoWarmupRetry(accountId);
        showWarmupToast(
          `Auto warm-up failed for ${accountName}: ${formatWarmupError(err)}`,
          true
        );
      } finally {
        setAutoWarmupRunningIds((prev) => {
          const next = new Set(prev);
          next.delete(accountId);
          return next;
        });
      }
    },
    [
      backOffAutoWarmupRetry,
      formatWarmupError,
      getDueAutoWarmupForAccount,
      markSuccessfulWarmup,
      refreshSingleUsage,
      showWarmupToast,
      warmupAccount,
    ]
  );

  // Mirror the native scheduler's progress (it keeps running while this
  // webview is suspended, so these events may arrive late, after a wake-up).
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    void (async () => {
      const { listen } = await import("@tauri-apps/api/event");
      const unlistenStarted = await listen<NativeAutoWarmupStartedPayload>(
        NATIVE_AUTO_WARMUP_STARTED_EVENT,
        ({ payload }) => {
          setAutoWarmupRunningIds((prev) => new Set(prev).add(payload.accountId));
        }
      );
      const unlistenFinished = await listen<NativeAutoWarmupFinishedPayload>(
        NATIVE_AUTO_WARMUP_FINISHED_EVENT,
        ({ payload }) => {
          setAutoWarmupRunningIds((prev) => {
            const next = new Set(prev);
            next.delete(payload.accountId);
            return next;
          });

          if (payload.error) {
            showWarmupToast(
              `Auto warm-up failed for ${payload.accountName}: ${payload.error}`,
              true
            );
            return;
          }

          const entry = payload.entry;
          if (entry) {
            setAutoWarmupLedger((prev) => ({ ...prev, [payload.accountId]: entry }));
          }
          const modeLabel = payload.kind === "session" ? "5h" : "weekly";
          showWarmupToast(`Auto ${modeLabel} warm-up sent for ${payload.accountName}`);
          void refreshSingleUsage(payload.accountId).catch(() => {});
        }
      );

      if (disposed) {
        unlistenStarted();
        unlistenFinished();
      } else {
        unlisteners.push(unlistenStarted, unlistenFinished);
      }
    })();

    return () => {
      disposed = true;
      unlisteners.forEach((unlisten) => unlisten());
    };
  }, [refreshSingleUsage, showWarmupToast]);

  useEffect(() => {
    // The desktop app hands auto warm-up to the native scheduler.
    if (isTauriRuntime()) return;
    if (!autoWarmupAllEnabled && autoWarmupAccountIds.size === 0) return;

    const checkAutoWarmup = () => {
      for (const account of accountsRef.current) {
        const autoEnabled =
          autoWarmupAllEnabled || autoWarmupAccountIdsRef.current.has(account.id);
        if (!autoEnabled || autoWarmupRunningIdsRef.current.has(account.id)) continue;

        const retryAfter = autoWarmupRetryAfterRef.current[account.id];
        if (retryAfter && Date.now() < retryAfter) continue;

        if (!getDueAutoWarmupForAccount(account.id, account.usage)) continue;

        void runAutoWarmupForAccount(account.id, account.name);
      }
    };

    checkAutoWarmup();
    const interval = window.setInterval(
      checkAutoWarmup,
      AUTO_WARMUP_CHECK_INTERVAL_MS
    );

    return () => window.clearInterval(interval);
  }, [
    autoWarmupAccountIds.size,
    autoWarmupAllEnabled,
    getDueAutoWarmupForAccount,
    runAutoWarmupForAccount,
  ]);

  const runTimedWarmup = useCallback(async () => {
    const targets = getTimedWarmupTargets(accountsRef.current);
    if (targets.length === 0) return;

    setTimedWarmupRunning(true);
    try {
      const warmedAt = Date.now();
      let warmed = 0;
      let failed = 0;
      for (const account of targets) {
        try {
          await warmupAccount(account.id);
          markSuccessfulWarmup(account.id, warmedAt);
          warmed += 1;
        } catch (err) {
          console.error("Timed warm-up failed:", err);
          failed += 1;
        }
      }

      if (failed === 0) {
        showWarmupToast(
          `Timed warm-up sent for ${warmed} account${warmed === 1 ? "" : "s"}`
        );
      } else {
        showWarmupToast(`Timed warm-up: ${warmed} ok, ${failed} failed`, true);
      }
    } finally {
      setTimedWarmupRunning(false);
    }
  }, [markSuccessfulWarmup, showWarmupToast, warmupAccount]);

  useEffect(() => {
    if (!timedWarmupEnabled || timedWarmupTimes.length === 0) return;

    const checkTimedWarmup = () => {
      if (timedWarmupRunningRef.current) return;

      const now = new Date();
      const todayKey = `${now.getFullYear()}-${now.getMonth()}-${now.getDate()}`;
      const currentTime = `${String(now.getHours()).padStart(2, "0")}:${String(
        now.getMinutes()
      ).padStart(2, "0")}`;

      // Only fire during the scheduled minute itself; a missed time (e.g. while
      // asleep) is skipped rather than warmed late at the wrong moment.
      if (!timedWarmupTimes.includes(currentTime)) return;
      if (timedWarmupLastFireRef.current[currentTime] === todayKey) return;
      if (!timedWarmupTargetsReady || timedWarmupTargetCount === 0) return;

      // Mark before running so a slow warm-up can't double-fire on the next tick.
      timedWarmupLastFireRef.current[currentTime] = todayKey;
      try {
        window.localStorage.setItem(
          TIMED_WARMUP_LEDGER_STORAGE_KEY,
          JSON.stringify(timedWarmupLastFireRef.current)
        );
      } catch {
        // Ignore storage errors; timed warm-up still works for the current session.
      }
      void runTimedWarmup();
    };

    checkTimedWarmup();
    const interval = window.setInterval(
      checkTimedWarmup,
      AUTO_WARMUP_CHECK_INTERVAL_MS
    );

    return () => window.clearInterval(interval);
  }, [
    timedWarmupEnabled,
    timedWarmupTimes,
    timedWarmupTargetsReady,
    timedWarmupTargetCount,
    runTimedWarmup,
  ]);

  const handleExportSlimText = async () => {
    setConfigModalMode("slim_export");
    setConfigModalError(null);
    setConfigPayload("");
    setConfigCopied(false);
    setIsConfigModalOpen(true);

    try {
      setIsExportingSlim(true);
      const payload = await exportAccountsSlimText();
      setConfigPayload(payload);
      showWarmupToast(`Slim text exported (${accounts.length} accounts).`);
    } catch (err) {
      console.error("Failed to export slim text:", err);
      const message = err instanceof Error ? err.message : String(err);
      setConfigModalError(message);
      showWarmupToast("Slim export failed", true);
    } finally {
      setIsExportingSlim(false);
    }
  };

  const openImportSlimTextModal = () => {
    setConfigModalMode("slim_import");
    setConfigModalError(null);
    setConfigPayload("");
    setConfigCopied(false);
    setIsConfigModalOpen(true);
  };

  const handleImportSlimText = async () => {
    if (!configPayload.trim()) {
      setConfigModalError("Please paste the slim text string first.");
      return;
    }

    try {
      setIsImportingSlim(true);
      setConfigModalError(null);
      const summary = await importAccountsSlimText(configPayload);
      setMaskedAccounts(new Set());
      setIsConfigModalOpen(false);
      showWarmupToast(
        `Imported ${summary.imported_count}, skipped ${summary.skipped_count} (total ${summary.total_in_payload})`
      );
    } catch (err) {
      console.error("Failed to import slim text:", err);
      const message = err instanceof Error ? err.message : String(err);
      setConfigModalError(message);
      showWarmupToast("Slim import failed", true);
    } finally {
      setIsImportingSlim(false);
    }
  };

  const handleExportFullFile = async () => {
    try {
      setIsExportingFull(true);
      const exported = await exportFullBackupFile();
      if (!exported) return;
      showWarmupToast("Full encrypted file exported.");
    } catch (err) {
      console.error("Failed to export full encrypted file:", err);
      showWarmupToast("Full export failed", true);
    } finally {
      setIsExportingFull(false);
    }
  };

  const handleImportFullFile = async () => {
    try {
      setIsImportingFull(true);
      const summary = await importFullBackupFile();
      if (!summary) return;
      const accountList = await loadAccounts();
      await refreshUsage(accountList);
      const maskedIds = await loadMaskedAccountIds();
      setMaskedAccounts(new Set(maskedIds));
      showWarmupToast(
        `Imported ${summary.imported_count}, skipped ${summary.skipped_count} (total ${summary.total_in_payload})`
      );
    } catch (err) {
      console.error("Failed to import full encrypted file:", err);
      showWarmupToast("Full import failed", true);
    } finally {
      setIsImportingFull(false);
    }
  };

  const handleOpenCodexApp = async () => {
    try {
      setIsOpeningCodex(true);
      await invokeBackend("open_codex_app");
      showWarmupToast("Codex app opened.");
      setTimeout(() => {
        void checkProcesses();
      }, 1500);
    } catch (err) {
      console.error("Failed to open Codex app:", err);
      showWarmupToast(`Open Codex failed: ${formatWarmupError(err)}`, true);
    } finally {
      setIsOpeningCodex(false);
    }
  };

  const handleOpenProviderApp = async () => {
    setProviderOpeningApp(true);
    try {
      await providerState.openApp();
      showWarmupToast("Claude app opened.");
    } catch (err) {
      showWarmupToast(`Open Claude failed: ${formatWarmupError(err)}`, true);
    } finally {
      setProviderOpeningApp(false);
    }
  };

  const handleOpenAntigravity = async () => {
    setAntigravityOpening(true);
    try {
      await invokeBackend("antigravity_open_app");
      showWarmupToast("Antigravity opened.");
      setTimeout(() => void antigravity.checkProcesses(), 1500);
    } catch (err) {
      showWarmupToast(`Open Antigravity failed: ${formatWarmupError(err)}`, true);
    } finally {
      setAntigravityOpening(false);
    }
  };

  const handleProviderRefresh = async () => {
    setProviderRefreshing(true);
    setRefreshSuccess(false);
    try {
      if (!(await providerState.refreshUsage())) return;
      setRefreshSuccess(true);
      setTimeout(() => setRefreshSuccess(false), 2000);
    } finally {
      setProviderRefreshing(false);
    }
  };

  const hasRunningProcesses = processInfo && processInfo.count > 0;
  const pendingSwitchAccount = useMemo(
    () => accounts.find((account) => account.id === pendingSwitchAccountId),
    [accounts, pendingSwitchAccountId]
  );

  const areAllProviderMasked =
    providerState.accounts.length > 0 &&
    providerState.accounts.every((account) => providerMaskedIds.has(account.id));
  const shownApp = isAntigravity
    ? {
        name: "Antigravity",
        count: isLinux ? undefined : antigravity.processInfo?.count,
        terminals: 0,
        onClose: () => setAntigravityCloseOpen(true),
        isCloseDisabled: false,
        canOpen: !isLinux,
        onOpen: () => void handleOpenAntigravity(),
        isOpening: antigravityOpening,
        isOpenDisabled: antigravityOpening,
        allMasked: providerMaskedIds.has("antigravity"),
        onToggleMaskAll: () => setProviderMaskedIds((prev) => toggleAllMasks(prev, ["antigravity"])),
        onRefresh: antigravity.readQuota,
        isRefreshing: antigravity.running === "quota",
      }
    : activeExternalProvider
    ? {
        name: "Claude",
        count: providerState.processInfo?.count,
        terminals: providerState.processInfo?.background_count ?? 0,
        onClose: () => {
          setProviderPendingSwitchId(null);
          setProviderCloseOpen(true);
        },
        isCloseDisabled: false,
        canOpen: !isLinux,
        onOpen: () => void handleOpenProviderApp(),
        isOpening: providerOpeningApp,
        isOpenDisabled: providerOpeningApp,
        allMasked: areAllProviderMasked,
        onToggleMaskAll: () =>
          setProviderMaskedIds((prev) =>
            toggleAllMasks(prev, providerState.accounts.map((account) => account.id))
          ),
        onRefresh: () => void handleProviderRefresh(),
        isRefreshing: providerRefreshing,
      }
    : {
        name: "Codex",
        count: processInfo?.count,
        terminals: 0,
        onClose: () => {
          setPendingSwitchAccountId(null);
          setForceCloseConfirmOpen(true);
        },
        isCloseDisabled: isForceClosingCodex || autoSwitcher.busy,
        canOpen: true,
        onOpen: () => void handleOpenCodexApp(),
        isOpening: isOpeningCodex,
        isOpenDisabled: isOpeningCodex || isCompletingForceClose || switchingId !== null,
        allMasked,
        onToggleMaskAll: toggleMaskAll,
        onRefresh: () => void handleRefresh(),
        isRefreshing,
      };
  const [listToolbar, setListToolbar] = useState<HTMLDivElement | null>(null);
  const listControls = {
    listToolbar,
    layout,
    refresh: { busy: shownApp.isRefreshing, run: shownApp.onRefresh },
    auto: activeExternalProvider ? {
      enabled: !!claudeAuto.config?.enabled_all,
      disabled: !claudeAuto.config || !listedCount,
      toggle: () => void changeClaudeAuto({ enabledAll: !claudeAuto.config?.enabled_all }),
    } : {
      enabled: autoWarmupAllEnabled,
      disabled: !listedCount,
      toggle: () => setAutoWarmupAllEnabled((prev) => !prev),
    },
    onLayoutChange: changeLayout,
    searchQuery: isAccountSearchEnabled ? searchQuery : null,
    onSearchChange: (query: string) => changeListState({ searchQuery: query }),
    sort,
    onSortChange: (next: AccountSort) => changeListState({ sort: next }),
  };

  return (
    <div data-provider-theme={activeProvider} data-dashboard={!isAntigravity && layout === "dashboard"} className="switcher min-h-screen bg-gray-50 text-gray-900 dark:bg-gray-950 dark:text-gray-100">
      <WindowResizeBorders isMaximized={isWindowMaximized} />
      <header className="sw-header sticky top-0 z-40 border-b border-gray-200 bg-white dark:border-gray-800 dark:bg-gray-900">
        <div className="sw-titlebar flex h-9 items-center bg-white px-3 dark:bg-gray-900">
          <div
            onMouseDown={handleTitlebarDrag}
            onDoubleClick={handleTitlebarDoubleClick}
            className={`h-full flex-1 select-none cursor-default ${isMacOs ? "ml-18 mr-2" : "mr-3"}`}
          />
          {isTauriRuntime() && !isMacOs && (
            <div className="flex items-center gap-1">
              <button
                onClick={() => {
                  void getTauriWindow()?.minimize();
                }}
                className="flex h-8 w-8 items-center justify-center rounded-md text-gray-500 transition-colors hover:bg-gray-100 hover:text-gray-900 dark:text-gray-400 dark:hover:bg-gray-800 dark:hover:text-gray-100"
                title="Minimize"
              >
                <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                  <path d="M5 12h14" strokeWidth="2" strokeLinecap="round" />
                </svg>
              </button>
              <button
                onClick={() => {
                  void getTauriWindow()?.toggleMaximize();
                }}
                className="flex h-8 w-8 items-center justify-center rounded-md text-gray-500 transition-colors hover:bg-gray-100 hover:text-gray-900 dark:text-gray-400 dark:hover:bg-gray-800 dark:hover:text-gray-100"
                title={isWindowMaximized ? "Restore" : "Maximize"}
              >
                {isWindowMaximized ? (
                  <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                    <path d="M9 9h10v10H9z" strokeWidth="2" />
                    <path d="M5 15V5h10" strokeWidth="2" strokeLinecap="round" />
                  </svg>
                ) : (
                  <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                    <rect x="5" y="5" width="14" height="14" strokeWidth="2" />
                  </svg>
                )}
              </button>
              <button
                onClick={() => {
                  void getTauriWindow()?.close();
                }}
                className="flex h-8 w-8 items-center justify-center rounded-md text-gray-500 transition-colors hover:bg-red-500 hover:text-white dark:text-gray-400 dark:hover:bg-red-500 dark:hover:text-white"
                title="Close"
              >
                <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor">
                  <path d="M6 6l12 12M18 6L6 18" strokeWidth="2" strokeLinecap="round" />
                </svg>
              </button>
            </div>
          )}
        </div>

        <div className="sw-shell">
          <div className="sw-top">
            <div className="flex items-center gap-3 min-w-0 flex-1">
              <span className="switcher-mark"><SwitcherIcon name="switcher" /></span>
              <div className="min-w-0">
                <div className="flex items-center gap-2 flex-wrap">
                  <h1 className="text-xl font-bold text-gray-900 dark:text-gray-100 tracking-tight">
                    Switcher
                  </h1>

                </div>
              </div>
            </div>

            {isTauriRuntime() && <ProviderCycle active={activeProvider} onSelect={pickTab} />}
            <div className="sw-tools">
              {isAccountSearchEnabled && (
                <button
                  onClick={() => changeListState({ searchQuery: searchQuery === null ? "" : null })}
                  className={`flex h-10 w-10 items-center justify-center rounded-lg transition-colors shrink-0 ${
                    searchQuery !== null
                      ? "bg-gray-900 text-white hover:bg-gray-800 dark:bg-black dark:text-white dark:hover:bg-neutral-900"
                      : "bg-gray-100 text-gray-700 hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700"
                  }`}
                  title={searchQuery !== null ? "Hide account search" : "Search accounts"}
                >
                  <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                    <circle cx="11" cy="11" r="7" />
                    <path d="m20 20-3.5-3.5" strokeLinecap="round" />
                  </svg>
                </button>
              )}

              <button
                onClick={shownApp.onToggleMaskAll}
                className="flex h-10 w-10 items-center justify-center rounded-lg bg-gray-100 text-gray-700 transition-colors hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700 shrink-0"
                title={shownApp.allMasked ? "Show all account names and emails" : "Hide all account names and emails"}
              >
                <MaskIcon masked={shownApp.allMasked} />
              </button>

              <button title="Settings" onClick={() => setIsSettingsOpen(true)}><SwitcherIcon name="settings" /></button>
              <div className="relative" ref={navMenuRef}>
                <button
                  onClick={() => {
                    setIsNavMenuOpen((prev) => !prev);
                  }}
                  className={`flex h-10 w-10 items-center justify-center rounded-lg transition-colors shrink-0 ${
                    isNavMenuOpen
                      ? "bg-gray-900 text-white hover:bg-gray-800 dark:bg-black dark:text-white dark:hover:bg-neutral-900"
                      : "bg-gray-100 text-gray-700 hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700"
                  }`}
                  title="Menu"
                >
                  <svg className="h-4 w-4" viewBox="0 0 24 24" fill="currentColor">
                    <circle cx="12" cy="5" r="1.6" />
                    <circle cx="12" cy="12" r="1.6" />
                    <circle cx="12" cy="19" r="1.6" />
                  </svg>
                </button>
                {isNavMenuOpen && (
                  <div className="dash-menu absolute right-0 z-50 mt-2 w-80 rounded-xl border border-gray-200 bg-white p-2 text-gray-700 shadow-xl dark:border-neutral-800 dark:bg-black dark:text-white">
                    <div className="flex items-center flex-wrap gap-2 p-2">
                  {activeProvider !== "codex" && <BetaBadge />}
                  {shownApp.count !== undefined && (
                    <div className="inline-flex items-center gap-1">
                      <span
                        className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-xs border ${shownApp.count > 0
                            ? "bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-900/30 dark:text-amber-300 dark:border-amber-700"
                            : "text-gray-500 border-gray-300 dark:text-gray-400 dark:border-gray-700"
                          }`}
                      >
                        <span
                          className={`inline-block w-1.5 h-1.5 rounded-full ${shownApp.count > 0 ? "bg-amber-500" : "bg-gray-400"
                            }`}
                        ></span>
                        <span
                          title={
                            shownApp.terminals > 0
                              ? "Claude Code in a terminal does not get in the way of a switch and is not closed"
                              : undefined
                          }
                        >
                          {shownApp.count} {shownApp.name} running
                          {shownApp.terminals > 0 && ` · ${shownApp.terminals} in terminal`}
                        </span>
                      </span>
                      {shownApp.count > 0 && (
                        <button
                          onClick={shownApp.onClose}
                          disabled={shownApp.isCloseDisabled}
                          className="inline-flex items-center rounded-md border border-red-200 bg-red-50 px-2 py-0.5 text-xs font-medium text-red-700 transition-colors hover:bg-red-100 disabled:opacity-50 dark:border-red-800 dark:bg-red-900/20 dark:text-red-300 dark:hover:bg-red-900/30"
                          title={`Close running ${shownApp.name} processes`}
                        >
                          Close
                        </button>
                      )}
                    </div>
                  )}
                  {isTauriRuntime() && shownApp.count === 0 && shownApp.canOpen && (
                    <button
                      onClick={shownApp.onOpen}
                      disabled={shownApp.isOpenDisabled}
                      className="inline-flex items-center rounded-md border border-green-200 bg-green-50 px-2 py-0.5 text-xs font-medium text-green-700 transition-colors hover:bg-green-100 disabled:opacity-50 dark:border-green-800 dark:bg-green-900/20 dark:text-green-300 dark:hover:bg-green-900/30"
                      title={`Open ${shownApp.name} app`}
                    >
                      {shownApp.isOpening ? "Opening..." : `Open ${shownApp.name}`}
                    </button>
                  )}
                    </div>
              <button
                onClick={shownApp.onRefresh}
                disabled={shownApp.isRefreshing || (isAntigravity && (!antigravity.isInstalled || antigravity.running !== null))}
                className="flex gap-2 h-10 w-full items-center justify-center rounded-lg bg-gray-100 text-gray-700 transition-colors hover:bg-gray-200 disabled:opacity-50 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700 shrink-0"
                title={shownApp.isRefreshing ? "Refreshing all usage" : "Refresh all usage"}
              >
                <span className={shownApp.isRefreshing ? "animate-spin inline-block" : ""}>↻</span> Refresh all usage
              </button>

            <div className="sw-warmup">
              {activeExternalProvider ? (
                <WarmupActions
                  key={activeExternalProvider}
                  warmingAll={providerWarmingAll}
                  warmupDisabled={providerState.accounts.length === 0}
                  onWarmupAll={() => void handleProviderWarmupAll()}
                  autoLabel={
                    claudeAuto.config?.enabled_all || claudeAuto.config?.account_ids.length
                      ? "Auto: on"
                      : "Auto: off"
                  }
                  autoEnabled={!!claudeAuto.config?.enabled_all}
                  autoDisabled={!claudeAuto.config || providerState.accounts.length === 0}
                  autoTitle="Warm up every account when a new limit window opens"
                  onToggleAuto={() =>
                    void changeClaudeAuto({ enabledAll: !claudeAuto.config?.enabled_all })
                  }
                  timerEnabled={claudeTimer.enabled}
                  timerRunning={claudeTimer.running}
                  timerTimes={claudeTimer.times}
                  onTimerEnabledChange={claudeTimer.setEnabled}
                  onTimerTimesChange={claudeTimer.setTimes}
                />
              ) : isAntigravity ? antigravity.isInstalled && (
                <WarmupActions
                  key="antigravity"
                  isSingle
                  warmingAll={antigravity.running === "warmup"}
                  warmupDisabled={antigravity.running !== null || !antigravity.quota?.email}
                  onWarmupAll={antigravity.warmUp}
                  autoLabel={antigravity.auto?.enabled ? "Auto: on" : "Auto: off"}
                  autoEnabled={!!antigravity.auto?.enabled}
                  autoDisabled={!antigravity.canToggleAuto}
                  autoTitle="Warm up when a new limit window opens"
                  onToggleAuto={antigravity.toggleAuto}
                  timerEnabled={antigravity.timer.enabled}
                  timerRunning={antigravity.timer.running}
                  timerTimes={antigravity.timer.times}
                  onTimerEnabledChange={antigravity.timer.setEnabled}
                  onTimerTimesChange={antigravity.timer.setTimes}
                />
              ) : (
                <WarmupActions
                  key="codex"
                  warmingAll={isWarmingAll}
                  warmupDisabled={accounts.length === 0}
                  onWarmupAll={() => void handleWarmupAll()}
                  autoLabel={headerAutoWarmupLabel}
                  autoEnabled={autoWarmupAllEnabled}
                  autoDisabled={accounts.length === 0}
                  autoTitle="Warm up every account when a new limit window opens"
                  onToggleAuto={() => setAutoWarmupAllEnabled((prev) => !prev)}
                  timerEnabled={timedWarmupEnabled}
                  timerRunning={timedWarmupRunning}
                  timerTimes={timedWarmupTimes}
                  onTimerEnabledChange={setTimedWarmupEnabled}
                  onTimerTimesChange={setTimedWarmupTimes}
                />
              )}
            </div>

                    <button
                      onClick={() => {
                        setIsNavMenuOpen(false);
                        setThemeMode((prev) => (prev === "dark" ? "light" : "dark"));
                      }}
                      className="flex w-full items-center justify-between gap-2 rounded-lg px-3 py-2 text-left text-sm transition-colors hover:bg-gray-100 dark:text-white dark:hover:bg-neutral-900"
                    >
                      <span>Switch theme</span>
                      <span className="text-[11px] text-gray-400 dark:text-gray-500">
                        {themeMode === "dark" ? "☾ Dark" : "☀ Light"}
                      </span>
                    </button>
                  </div>
                )}
              </div>

            </div>
          </div>

        </div>
      </header>
      {!isAntigravity && (
        <div className="sw-shell dash-title">
          <h2>Accounts <span>{listedCount}</span></h2>
          <div className="list-toolbar" ref={setListToolbar} />
          {isTauriRuntime() && activeProvider === "codex" && (
            <button className="dash-diagnostics" aria-label="Diagnostics" title="Diagnostics"
              onClick={() => setDiagnosticsOpen(true)}>
              <SwitcherIcon name="pulse" /> Diagnostics
            </button>
          )}
              {!isAntigravity && <div className="relative flex add-group" ref={actionsMenuRef}>
                <button className="sw-primary" onClick={() => activeExternalProvider ? setProviderAddOpen(true) : setIsAddModalOpen(true)}>
                  <SwitcherIcon name="plus" /> Add account
                </button>
                <button title="Account menu" aria-label="Account ▾" aria-expanded={isActionsMenuOpen}
                  onClick={() => setIsActionsMenuOpen((prev) => !prev)}
                  className="sw-primary"
                >
                  ▾
                </button>
                {isActionsMenuOpen && (
                  <div className="absolute top-full right-0 z-50 mt-2 w-56 rounded-xl border border-gray-200 bg-white p-2 text-gray-700 shadow-xl dark:border-neutral-800 dark:bg-black dark:text-white">
                    <button
                      onClick={() => {
                        setIsActionsMenuOpen(false);
                        if (activeExternalProvider) setProviderAddOpen(true);
                        else setIsAddModalOpen(true);
                      }}
                      className="w-full rounded-lg px-3 py-2 text-left text-sm transition-colors hover:bg-gray-100 dark:text-white dark:hover:bg-neutral-900"
                    >
                      + Add Account
                    </button>
                    {!activeExternalProvider && (
                      <>
                        <button
                          onClick={() => {
                            setIsActionsMenuOpen(false);
                            void handleExportSlimText();
                          }}
                          disabled={isExportingSlim}
                          className="w-full rounded-lg px-3 py-2 text-left text-sm transition-colors hover:bg-gray-100 disabled:opacity-50 dark:text-white dark:hover:bg-neutral-900"
                        >
                          {isExportingSlim ? "Exporting..." : "Export Slim Text"}
                        </button>
                        <button
                          onClick={() => {
                            setIsActionsMenuOpen(false);
                            openImportSlimTextModal();
                          }}
                          disabled={isImportingSlim}
                          className="w-full rounded-lg px-3 py-2 text-left text-sm transition-colors hover:bg-gray-100 disabled:opacity-50 dark:text-white dark:hover:bg-neutral-900"
                        >
                          {isImportingSlim ? "Importing..." : "Import Slim Text"}
                        </button>
                        <button
                          onClick={() => {
                            setIsActionsMenuOpen(false);
                            void handleExportFullFile();
                          }}
                          disabled={isExportingFull}
                          className="w-full rounded-lg px-3 py-2 text-left text-sm transition-colors hover:bg-gray-100 disabled:opacity-50 dark:text-white dark:hover:bg-neutral-900"
                        >
                          {isExportingFull ? "Exporting..." : "Export Full Encrypted File"}
                        </button>
                        <button
                          onClick={() => {
                            setIsActionsMenuOpen(false);
                            void handleImportFullFile();
                          }}
                          disabled={isImportingFull}
                          className="w-full rounded-lg px-3 py-2 text-left text-sm transition-colors hover:bg-gray-100 disabled:opacity-50 dark:text-white dark:hover:bg-neutral-900"
                        >
                          {isImportingFull ? "Importing..." : "Import Full Encrypted File"}
                        </button>
                      </>
                    )}
                  </div>
                )}
              </div>}
        </div>
      )}

      {/* Main Content */}
      <main className="sw-shell pb-8">
        {isAntigravity && (
          <Suspense fallback={<p role="status">Loading Antigravity…</p>}>
            <AntigravityTab
              antigravity={antigravity}
              isMasked={providerMaskedIds.has("antigravity")}
              onToggleMask={() => setProviderMaskedIds((prev) => toggleAllMasks(prev, ["antigravity"]))}
              isCloseOpen={antigravityCloseOpen}
              setIsCloseOpen={setAntigravityCloseOpen}
              close={antigravityClose}
              showToast={showWarmupToast}
            />
          </Suspense>
        )}
        {activeExternalProvider ? (
          <Suspense fallback={<p role="status">Loading accounts…</p>}>
            <ProviderTabView
              key={activeExternalProvider}
              provider={activeExternalProvider}
              accounts={providerState.accounts}
              loading={providerState.loading}
              error={providerState.error}
              processInfo={providerState.processInfo}
              maskedIds={providerMaskedIds}
              isWarmingAll={providerWarmingAll}
              isAddOpen={providerAddOpen}
              setIsAddOpen={setProviderAddOpen}
              closeModalOpen={providerCloseOpen}
              setCloseModalOpen={setProviderCloseOpen}
              pendingSwitchId={providerPendingSwitchId}
              setPendingSwitchId={setProviderPendingSwitchId}
              switchInFlightRef={providerSwitchInFlightRef}
              onToggleMask={(id) =>
                setProviderMaskedIds((prev) => {
                  const next = new Set(prev);
                  if (next.has(id)) next.delete(id);
                  else next.add(id);
                  return next;
                })
              }
              onRefreshSingle={providerState.refreshSingleUsage}
              onCheckProcesses={providerState.checkProcesses}
              onKillProcesses={providerState.killProcesses}
              onOpenApp={providerState.openApp}
              onImportCurrent={providerState.importCurrent}
              onImportFile={providerState.importFromFile}
              onClearAuth={providerState.clearAuth}
              onSwitchAccount={providerState.switchAccount}
              close={claudeClose}
              reopen={claudeReopen}
              listControls={listControls}
              onDeleteAccount={providerState.deleteAccount}
              onRenameAccount={providerState.renameAccount}
              onWarmupAccount={providerState.warmupAccount}
              autoWarmup={
                claudeAuto.config
                  ? {
                      isAllEnabled: claudeAuto.config.enabled_all,
                      accountIds: claudeAuto.config.account_ids,
                      getLabel: (usage, isEnabled) => getAutoWarmupLabel(usage, isEnabled, false),
                      onToggle: (id) => {
                        const ids = claudeAuto.config?.account_ids ?? [];
                        void changeClaudeAuto({
                          accountIds: ids.includes(id)
                            ? ids.filter((other) => other !== id)
                            : [...ids, id],
                        });
                      },
                    }
                  : undefined
              }
              showToast={showWarmupToast}
            />
          </Suspense>
        ) : activeProvider === "codex" && (
        <>
        {autoSwitchEnabled && (
          <section aria-label="Automatic account switching" className="mb-4 rounded-xl border border-gray-200 bg-white p-4 text-sm dark:border-gray-700 dark:bg-gray-900">
            <div className="flex justify-between gap-4">
              <h2 className="font-semibold">Automatic account switching</h2>
              <button onClick={() => saveAutoSwitchEnabled(false)} className="underline">Turn off auto-switch</button>
            </div>
            <p role="status" className="mt-2 text-gray-600 dark:text-gray-300">{autoSwitcher.status}</p>
          </section>
        )}
        {recoveryState && (
          <SessionRecoveryPanel state={recoveryState} onDismiss={() => setRecoveryState(null)} />
        )}
        <AccountList
          accounts={accounts}
          activeAccount={accounts.find((account) => account.is_active)}
          loading={loading}
          error={error}
          emptyHint="Add your first Codex account to get started"
          hasExpiry
          {...listControls}
          renderCard={(account, dashboard) => (
            <AccountCard
              deletePending={deleteConfirmId === account.id}
              dashboard={dashboard}
              account={account}
              onRelogin={() => setReloginAccount(account)}
              onSwitch={() => handleSwitch(account.id)}
              onWarmup={() => handleWarmupAccount(account.id, account.name)}
              onDelete={() => handleDelete(account.id)}
              onRefresh={() => refreshSingleUsage(account.id, { refreshMetadata: true })}
              onRename={(newName) => renameAccount(account.id, newName)}
              switching={switchingId === account.id}
              switchDisabled={switchingId !== null || isForceClosingCodex || autoSwitcher.busy}
              appRunning={hasRunningProcesses ?? false}
              warmingUp={
                isWarmingAll ||
                warmingUpId === account.id ||
                autoWarmupRunningIds.has(account.id)
              }
              masked={maskedAccounts.has(account.id)}
              searchResult={!!listControls.searchQuery?.trim()}
              onToggleMask={() => toggleMask(account.id)}
              autoWarmupEnabled={autoWarmupAllEnabled || autoWarmupAccountIds.has(account.id)}
              autoWarmupManagedByAll={autoWarmupAllEnabled}
              autoWarmupLabel={getAutoWarmupLabel(
                account.usage,
                autoWarmupAllEnabled || autoWarmupAccountIds.has(account.id),
                autoWarmupRunningIds.has(account.id)
              )}
              onToggleAutoWarmup={() => toggleAutoWarmupAccount(account.id)}
            />
          )}
        />
        </>
        )}
      </main>

      {/* Refresh Success Toast */}
      {refreshSuccess && (
        <div className="fixed bottom-6 left-1/2 -translate-x-1/2 px-4 py-3 bg-green-600 text-white rounded-lg shadow-lg text-sm flex items-center gap-2">
          <span>✓</span> Usage refreshed successfully
        </div>
      )}

      {/* Warm-up Toast */}
      {warmupToast && (
        <div
          className={`fixed bottom-20 left-1/2 -translate-x-1/2 px-4 py-3 rounded-lg shadow-lg text-sm ${
            warmupToast.isError
              ? "bg-red-600 text-white"
              : "bg-amber-100 text-amber-900 border border-amber-300 dark:bg-amber-900/30 dark:text-amber-200 dark:border-amber-700"
          }`}
        >
          {warmupToast.message}
        </div>
      )}

      {/* Delete Confirmation Toast */}
      {deleteConfirmId && (
        <div className="fixed bottom-6 left-1/2 -translate-x-1/2 px-4 py-3 bg-red-600 text-white rounded-lg shadow-lg text-sm">
          Click delete again to confirm removal
        </div>
      )}

      <SettingsWithDiagnostics
        open={isSettingsOpen}
        diagnosticsOpen={diagnosticsOpen}
        onDiagnosticsChange={setDiagnosticsOpen}
        light={themeMode === "light"}
        onLightChange={(light) => setThemeMode(light ? "light" : "dark")}
        layout={layout}
        onLayoutChange={changeLayout}
        allMasked={shownApp.allMasked}
        onMaskAll={shownApp.onToggleMaskAll}
        accounts={accounts}
        masked={maskedAccounts}
        tab={activeProvider}
        codex={{ close: codexClose, reopen: desktopReopen }}
        claude={{ close: claudeClose, reopen: claudeReopen }}
        antigravityClose={antigravityClose}
        savePreference={savePreference}
        autoResumeSessions={autoResumeSessions}
        onAutoResumeSessionsChange={saveAutoResumeSessions}
        autoSwitchEnabled={autoSwitchEnabled}
        onAutoSwitchEnabledChange={saveAutoSwitchEnabled}
        onClose={() => setIsSettingsOpen(false)}
      />

      {forceCloseConfirmOpen && (
        <CloseAppDialog
          appName="Codex"
          desktopName="Codex desktop"
          processCount={processInfo?.count ?? 0}
          isSwitch={pendingSwitchAccount !== undefined}
          pendingName={pendingSwitchAccount?.name}
          close={codexClose}
          reopen={desktopReopen}
          isClosing={isForceClosingCodex}
          busy={isForceClosingCodex || autoSwitcher.busy}
          reopenNote="Terminal and IDE sessions will not reopen."
          onCancel={() => {
            setPendingSwitchAccountId(null);
            setForceCloseConfirmOpen(false);
          }}
          onConfirm={() => void handleForceCloseConfirm()}
        >
          {pendingSwitchAccount && (
            <div className="space-y-2 rounded-lg bg-gray-50 dark:bg-gray-800 p-3">
              <label className="flex items-start gap-2 text-sm font-medium text-gray-900 dark:text-gray-100">
                <input
                  type="checkbox"
                  checked={autoResumeSessions}
                  onChange={(event) => saveAutoResumeSessions(event.target.checked)}
                  disabled={isCompletingForceClose || desktopReopen.checking || !desktopReopen.available || !desktopReopen.reopen}
                  className="mt-0.5 h-4 w-4 shrink-0 accent-orange-600 disabled:opacity-50"
                />
                Auto-resume interrupted conversations after switching
              </label>
              <p className="text-xs text-gray-500 dark:text-gray-400">
                {desktopReopen.checking
                  ? "Checking whether Codex desktop can reopen…"
                  : !desktopReopen.available
                    ? "Requires a supported Codex desktop app to reopen."
                    : !desktopReopen.reopen
                      ? "Enable desktop reopening to auto-resume conversations. You can change this in Settings."
                      : "Continue quota-stopped chats and, on macOS and Windows, running chats interrupted by the restart. This preference is saved in Settings."}
              </p>
            </div>
          )}
        </CloseAppDialog>
      )}

      {closeBehaviorPromptOpen && (
        <dialog
          ref={dockPrompt}
          aria-label="Keep Codex Switcher in the Dock?"
          className="w-full max-w-md shadow-xl"
          onCancel={(event) => {
            event.preventDefault();
            if (!isCompletingCloseBehavior) setCloseBehaviorPromptOpen(false);
          }}
        >
          <div className="overflow-y-auto">
            <div className="p-5 border-b border-gray-100 dark:border-gray-800">
              <h2 className="text-lg font-semibold text-gray-900 dark:text-gray-100">
                Keep Codex Switcher in the Dock?
              </h2>
            </div>
            <div className="p-5 space-y-4">
              <p className="text-sm text-gray-600 dark:text-gray-300">
                When the window is closed, Codex Switcher can stay in the Dock or live only in the menu bar.
              </p>
              <p className="text-sm text-gray-600 dark:text-gray-300">
                You can always change this later from the tray popup.
              </p>
              <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                <input
                  type="checkbox"
                  checked={closeBehaviorDontAskAgain}
                  onChange={(event) => setCloseBehaviorDontAskAgain(event.target.checked)}
                  className="h-4 w-4 accent-gray-900 dark:accent-gray-100"
                />
                <span>Don't ask again</span>
              </label>
            </div>
            <div className="flex flex-col gap-2 p-5 border-t border-gray-100 dark:border-gray-800 sm:flex-row sm:justify-end">
              <button
                onClick={() => setCloseBehaviorPromptOpen(false)}
                disabled={isCompletingCloseBehavior}
                className="px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 transition-colors disabled:opacity-50"
              >
                Cancel
              </button>
              <button
                onClick={() => void handleCloseBehaviorChoice("show_in_dock")}
                disabled={isCompletingCloseBehavior}
                className="px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 transition-colors disabled:opacity-50"
              >
                Keep in Dock
              </button>
              <button
                onClick={() => void handleCloseBehaviorChoice("menu_bar_only")}
                disabled={isCompletingCloseBehavior}
                className="px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors disabled:opacity-50"
              >
                Menu Bar Only
              </button>
            </div>
          </div>
        </dialog>
      )}

      {/* Add Account Modal */}
      {(isAddModalOpen || reloginAccount !== null) && (
        <Suspense fallback={null}>
          <AddAccountModal
            key={reloginAccount?.id ?? "add-open"}
            isOpen
            reloginAccount={accounts.find((account) => account.id === reloginAccount?.id) ?? reloginAccount}
            masked={reloginAccount !== null && maskedAccounts.has(reloginAccount.id)}
            onClose={() => { setIsAddModalOpen(false); setReloginAccount(null); }}
            onImportFile={importFromFile}
            onStartOAuth={startOAuthLogin}
            onCompleteOAuth={completeOAuthLogin}
            onCancelOAuth={cancelOAuthLogin}
          />
        </Suspense>
      )}

      {/* Import/Export Config Modal */}
      {isConfigModalOpen && (
        <div className="fixed inset-0 bg-black/40 flex items-center justify-center z-50">
          <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-2xl w-full max-w-2xl mx-4 shadow-xl">
            <div className="flex items-center justify-between p-5 border-b border-gray-100 dark:border-gray-800">
              <h2 className="text-lg font-semibold text-gray-900 dark:text-gray-100">
                {configModalMode === "slim_export" ? "Export Slim Text" : "Import Slim Text"}
              </h2>
              <button
                onClick={() => setIsConfigModalOpen(false)}
                className="text-gray-400 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
              >
                ✕
              </button>
            </div>
            <div className="p-5 space-y-4">
              {configModalMode === "slim_import" ? (
                <p className="text-sm text-amber-700 dark:text-amber-200 bg-amber-50 dark:bg-amber-900/30 border border-amber-200 dark:border-amber-700 rounded-lg px-3 py-2">
                  Existing accounts are kept. Only missing accounts are imported.
                </p>
              ) : (
                <p className="text-sm text-gray-500 dark:text-gray-400">
                  This slim string contains account secrets. Keep it private.
                </p>
              )}
              <textarea
                value={configPayload}
                onChange={(e) => setConfigPayload(e.target.value)}
                readOnly={configModalMode === "slim_export"}
                placeholder={
                  configModalMode === "slim_export"
                    ? isExportingSlim
                      ? "Generating..."
                      : "Export string will appear here"
                    : "Paste config string here"
                }
                className="w-full h-48 px-4 py-3 bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-sm text-gray-800 dark:text-gray-100 placeholder-gray-400 dark:placeholder-gray-500 focus:outline-none focus:border-gray-400 dark:focus:border-gray-500 focus:ring-1 focus:ring-gray-400 dark:focus:ring-gray-500 font-mono"
              />
              {configModalError && (
                <div className="p-3 bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-700 rounded-lg text-red-600 dark:text-red-300 text-sm">
                  {configModalError}
                </div>
              )}
            </div>
            <div className="flex gap-3 p-5 border-t border-gray-100 dark:border-gray-800">
              <button
                onClick={() => setIsConfigModalOpen(false)}
                className="px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 transition-colors"
              >
                Close
              </button>
              {configModalMode === "slim_export" ? (
                <button
                  onClick={async () => {
                    if (!configPayload) return;
                    try {
                      await navigator.clipboard.writeText(configPayload);
                      setConfigCopied(true);
                      setTimeout(() => setConfigCopied(false), 1500);
                    } catch {
                      setConfigModalError("Clipboard unavailable. Please copy manually.");
                    }
                  }}
                  disabled={!configPayload || isExportingSlim}
                  className="px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors disabled:opacity-50"
                >
                  {configCopied ? "Copied" : "Copy String"}
                </button>
              ) : (
                <button
                  onClick={handleImportSlimText}
                  disabled={isImportingSlim}
                  className="px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors disabled:opacity-50"
                >
                  {isImportingSlim ? "Importing..." : "Import Missing Accounts"}
                </button>
              )}
            </div>
          </div>
        </div>
      )}
      <UpdateChecker />

    </div>
  );
}

export default App;
