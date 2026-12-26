import { dayKey, formatTokens, formatExactResetTime, formatResetTime, formatWindowDuration } from "./lib/usageFormat";
import { useCallback, useEffect, useRef, useState } from "react";
import type {
  AntigravityAuto,
  AntigravityQuota,
  AccountInfo,
  AccountUsageStats,
  DockDisplayMode,
  ExternalProvider,
  ProviderAccountInfo,
  ProviderTab,
  UsageInfo,
} from "./types";
import { QuotaTrack } from "./components/QuotaTrack";
import { BetaBadge } from "./components/BetaBadge";
import { SwitcherIcon } from "./components/SwitcherIcon";
import { ProviderCycle } from "./components/ProviderCycle";
import { RUNNING_GUARD_PREFIX } from "./lib/providers";
import { allowQuotaReads, antigravityUsage, readsQuotaAlone } from "./lib/antigravity";
import { useClaudeAutoWarmup } from "./hooks/useClaudeAutoWarmup";
import { PROVIDER_ACCOUNTS_CHANGED_EVENT } from "./hooks/useProviderAccounts";
import { readCarryChats } from "./lib/claudeChats";
import { selectTrayTab } from "./lib/trayTitle";
import { invokeBackend, isTauriRuntime } from "./lib/platform";
import { readProviderMaskedIds } from "./lib/providerMasks";
import { describeSides, findActive, isTerminalSwitch } from "./lib/providerSides";
import {
  applyTheme,
  syncThemeFromStorage,
  THEME_CHANGED_EVENT,
  type ThemeMode,
} from "./lib/theme";
import {
  AUTO_WARMUP_ALL_CHANGED_EVENT,
  readAutoWarmupAllEnabled,
  writeAutoWarmupAllEnabled,
} from "./lib/autoWarmup";

const TRAY_REFRESH_EVENT = "tray-refresh";
const ACCOUNTS_CHANGED_EVENT = "accounts-changed";
const SWITCH_ACCOUNT_BLOCKED_EVENT = "switch-account-blocked";

function formatError(err: unknown): string {
  if (!err) return "Unknown error";
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === "string") return err;
  try {
    return JSON.stringify(err);
  } catch {
    return "Unknown error";
  }
}

// "plus" -> "Plus". Returns null when there is no usable plan label.
function formatPlan(plan: string | null): string | null {
  const trimmed = plan?.trim();
  if (!trimmed) return null;
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
}

function TrayStats({ stats }: { stats: AccountUsageStats }) {
  const tokens = new Map(stats.daily.map(day => [day.date, day.tokens]));
  const days = Array.from({ length: 35 }, (_, i) => tokens.get(dayKey(i)));

  function stat(label: string, period: number) {
    // Five consecutive periods, ending with today's or this week's total.
    const values = Array.from({ length: 5 }, (_, i) =>
      days.slice((4 - i) * period, (5 - i) * period).reduce<number | null>((sum, n) => sum === null || n == null ? null : sum + n, 0)
    );
    const peak = Math.max(1, ...values.map(n => n ?? 0));
    return (
      <span className="stat" title={period === 1 ? "Last five days · tokens per day" : "Last five weeks · tokens per 7 days"}>
        <span className="spark" aria-hidden="true">
          {values.map((n, i) => <i key={i} style={{ height: `${100 * (n ?? 0) / peak}%` }} />)}
        </span>
        <span><b>{formatTokens(values[4])}</b><small>{label}</small></span>
      </span>
    );
  }

  return <span className="stats">{stat("Today", 1)}{stat("Last 7 days", 7)}</span>;
}

function retainUsageForAccounts<T extends { id: string }>(
  usageById: Record<string, UsageInfo>,
  accounts: T[]
): Record<string, UsageInfo> {
  return Object.fromEntries(
    accounts.flatMap((account) =>
      usageById[account.id] ? [[account.id, usageById[account.id]]] : []
    )
  );
}

interface ShownWindow {
  shortLabel?: string;
  label: string;
  used: number;
  resetAt: number | null;
}

function shownWindows(usage: UsageInfo | undefined): ShownWindow[] {
  if (!usage || usage.error) return [];
  const windows = [
    {
      label: formatWindowDuration(usage.primary_window_minutes || 300) + " limit",
      shortLabel: usage.primary_window_minutes === 300 ? "5h" : undefined,
      used: usage.primary_used_percent,
      resetAt: usage.primary_resets_at,
    },
    {
      label: "Weekly",
      shortLabel: "Weekly",
      used: usage.secondary_used_percent,
      resetAt: usage.secondary_resets_at,
    },
    // The limits of single models come on top of these two
    ...(usage.windows ?? [])
      .filter((window) => !["five_hour", "seven_day"].includes(window.id))
      .map((window) => ({
        label: window.label,
        used: window.used_percent,
        resetAt: window.resets_at,
      })),
  ];
  return windows.filter((window): window is ShownWindow => window.used != null);
}

function activeFirst<T>(list: T[], active: T | undefined | null) {
  if (!active || active === list[0]) return list;
  return [active, ...list.filter(item => item !== active)];
}

function TrayMenu() {
  const [activeTab, setActiveTab] = useState<ProviderTab>("codex");
  const [accounts, setAccounts] = useState<AccountInfo[]>([]);
  const [providerAccounts, setProviderAccounts] = useState<ProviderAccountInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [usageById, setUsageById] = useState<Record<string, UsageInfo>>({});
  const [providerUsageById, setProviderUsageById] = useState<Record<string, UsageInfo>>({});
  const [statsById, setStatsById] = useState<Record<string, AccountUsageStats>>({});
  const [refreshing, setRefreshing] = useState(false);
  const [autoWarmupAllEnabled, setAutoWarmupAllEnabled] = useState(readAutoWarmupAllEnabled);
  const [dockDisplayMode, setDockDisplayMode] = useState<DockDisplayMode | null>(null);

  const activeTabRef = useRef(activeTab);
  activeTabRef.current = activeTab;
  const openingsRef = useRef(0);
  const tabPicksRef = useRef(0);
  const providerRequestRef = useRef(0);
  const maskRevision = useRef(0);
  const [codexMasks, setCodexMasks] = useState<Set<string> | null>(null);
  const [maskedIds, setMaskedIds] = useState(readProviderMaskedIds);
  const claudeAuto = useClaudeAutoWarmup(activeTab === "claude");
  const [antigravityQuota, setAntigravityQuota] = useState<AntigravityQuota | null>(null);
  /** Another account may be signed in since the last reading. */
  const [isAntigravityCurrent, setIsAntigravityCurrent] = useState(false);
  const antigravityLoadRef = useRef(0);
  const [antigravityAuto, setAntigravityAuto] = useState<AntigravityAuto | null>(null);

  const loadUsage = useCallback(async (list: AccountInfo[]) => {
    await Promise.all(
      list.map(async (account) => {
        try {
          const usage = await invokeBackend<UsageInfo>("get_usage", {
            accountId: account.id,
          });
          setUsageById((prev) => ({ ...prev, [account.id]: usage }));
        } catch (err) {
          setUsageById((prev) => ({
            ...prev,
            [account.id]: {
              account_id: account.id,
              plan_type: account.plan_type,
              primary_used_percent: null,
              primary_window_minutes: null,
              primary_resets_at: null,
              secondary_used_percent: null,
              secondary_window_minutes: null,
              secondary_resets_at: null,
              has_credits: null,
              unlimited_credits: null,
              credits_balance: null,
              error: formatError(err),
            },
          }));
        }
      })
    );
  }, []);

  const loadProviderUsage = useCallback(
    async (provider: ExternalProvider, list: ProviderAccountInfo[]) => {
      await Promise.all(
        list.map(async (account) => {
          try {
            const usage = await invokeBackend<UsageInfo>("provider_get_usage", {
              provider,
              accountId: account.id,
            });
            setProviderUsageById((prev) => ({ ...prev, [account.id]: usage }));
            if (usage.plan_type) {
              setProviderAccounts((prev) =>
                prev.map((a) =>
                  a.id === account.id ? { ...a, plan_type: usage.plan_type } : a
                )
              );
            }
          } catch (err) {
            setProviderUsageById((prev) => ({
              ...prev,
              [account.id]: {
                account_id: account.id,
                plan_type: account.plan_type,
                primary_used_percent: null,
                primary_window_minutes: null,
                primary_resets_at: null,
                secondary_used_percent: null,
                secondary_window_minutes: null,
                secondary_resets_at: null,
                has_credits: null,
                unlimited_credits: null,
                credits_balance: null,
                error: formatError(err),
              },
            }));
          }
        })
      );
    },
    []
  );

  const loadActiveStats = useCallback(async (list: AccountInfo[]) => {
    const active = list.find((account) => account.is_active);
    if (!active) return;

    try {
      const stats = await invokeBackend<AccountUsageStats>("get_account_usage_stats", {
        accountId: active.id,
      });
      setStatsById((prev) => ({ ...prev, [active.id]: stats }));
    } catch (err) {
      setStatsById((prev) => ({
        ...prev,
        [active.id]: {
          account_id: active.id,
          available: false,
          source: "Codex usage stats via ChatGPT backend",
          generated_at: null,
          stats_as_of: null,
          summary: {
            lifetime_tokens: null,
            peak_daily_tokens: null,
            longest_task_seconds: null,
            current_streak_days: null,
            longest_streak_days: null,
          },
          activity: {
            fast_mode_percent: null,
            reasoning_effort: null,
            reasoning_effort_percent: null,
            skills_explored: null,
            total_skills_used: null,
            total_threads: null,
          },
          daily: [],
          top_invocations: [],
          reset_credits: null,
          error: formatError(err),
        },
      }));
    }
  }, []);

  const loadDockDisplayMode = useCallback(async () => {
    try {
      const mode = await invokeBackend<DockDisplayMode | null>("get_dock_display_mode");
      setDockDisplayMode(mode);
    } catch {
      setDockDisplayMode(null);
    }
  }, []);

  const readCodexAccounts = useCallback(async () => {
    const revision = ++maskRevision.current;
    const [list, masks] = await Promise.all([
      invokeBackend<AccountInfo[]>("list_accounts"),
      invokeBackend<string[]>("get_masked_account_ids").catch(() => null),
    ]);
    if (revision === maskRevision.current) setCodexMasks(masks ? new Set(masks) : null);
    setAccounts(list);
    setUsageById(prev => retainUsageForAccounts(prev, list));
    setError(null);
    return list;
  }, []);

  const loadCodex = useCallback(async () => {
    try {
      void loadDockDisplayMode();
      const list = await readCodexAccounts();
      void loadUsage(list);
      void loadActiveStats(list);
    } catch (err) {
      setError(formatError(err));
    } finally {
      if (activeTabRef.current === "codex") setLoading(false);
    }
  }, [loadActiveStats, loadDockDisplayMode, loadUsage, readCodexAccounts]);

  /** Returns null when the tab changed or a newer list was asked for meanwhile. */
  const fetchProviderAccounts = useCallback(async (provider: ExternalProvider) => {
    const request = ++providerRequestRef.current;
    const isCurrent = () =>
      request === providerRequestRef.current && activeTabRef.current === provider;
    try {
      const list = await invokeBackend<ProviderAccountInfo[]>("provider_list_accounts", {
        provider,
      });
      if (!isCurrent()) return null;
      setMaskedIds(readProviderMaskedIds());
      setProviderAccounts(list);
      setProviderUsageById((prev) => retainUsageForAccounts(prev, list));
      setError(null);
      return list;
    } catch (err) {
      if (isCurrent()) setError(formatError(err));
      return null;
    }
  }, []);

  const loadProvider = useCallback(
    async (provider: ExternalProvider) => {
      // A switch can end after another tab was opened
      if (activeTabRef.current !== provider) return;
      setLoading(true);
      const list = await fetchProviderAccounts(provider);
      if (list) void loadProviderUsage(provider, list);
      if (activeTabRef.current === provider) setLoading(false);
    },
    [fetchProviderAccounts, loadProviderUsage]
  );

  /** Runs Google's agy, so without a click only once the user has read the usage before. */
  const loadAntigravity = useCallback(async (isAsked: boolean) => {
    const request = ++antigravityLoadRef.current;
    // An older answer can come in after a newer one
    const isLatest = () => request === antigravityLoadRef.current;
    const isShown = () => isLatest() && activeTabRef.current === "antigravity";
    setMaskedIds(readProviderMaskedIds());
    setIsAntigravityCurrent(false);
    try {
      const auto = await invokeBackend<AntigravityAuto>("antigravity_auto");
      if (!isLatest()) return;
      setAntigravityAuto(auto);
      if (!isAsked && (!isShown() || !readsQuotaAlone())) return;
      if (isAsked) allowQuotaReads();
      const quota = await invokeBackend<AntigravityQuota>("antigravity_read_quota", { isAsked });
      if (!isLatest()) return;
      setAntigravityQuota(quota);
      setIsAntigravityCurrent(true);
      if (isShown()) setError(null);
    } catch (err) {
      if (isShown()) setError(formatError(err));
    } finally {
      if (isShown()) setLoading(false);
    }
  }, []);

  const load = useCallback(async () => {
    if (activeTab === "codex") {
      await loadCodex();
    } else if (activeTab === "antigravity") {
      await loadAntigravity(false);
    } else {
      await loadProvider(activeTab);
    }
  }, [activeTab, loadAntigravity, loadCodex, loadProvider]);

  useEffect(() => {
    void load();
  }, [load]);

  const openTab = useCallback((tab: ProviderTab) => {
    tabPicksRef.current++;
    if (tab === activeTabRef.current) return;
    setError(null);
    // The other provider's accounts must not show under this tab
    setProviderAccounts([]);
    if (tab === "antigravity") setLoading(true);
    setActiveTab(tab);
  }, []);

  const hideCodexNames = useCallback(() => {
    // The same tray webview is shown again before the refresh event arrives.
    maskRevision.current++;
    setCodexMasks(null);
  }, []);

  useEffect(() => {
    const syncMasks = () => setMaskedIds(readProviderMaskedIds());
    window.addEventListener("blur", hideCodexNames);
    window.addEventListener("storage", syncMasks);
    return () => {
      window.removeEventListener("blur", hideCodexNames);
      window.removeEventListener("storage", syncMasks);
    };
  }, [hideCodexNames]);

  /** The tab comes first: loading Claude's can make macOS ask for its keychain entries. */
  const handleOpened = useCallback(async () => {
    hideCodexNames();
    setMaskedIds(readProviderMaskedIds());
    const opening = ++openingsRef.current;
    antigravityLoadRef.current++;
    setIsAntigravityCurrent(false);
    const picks = tabPicksRef.current;
    const shownTab = activeTabRef.current;
    const tab = await invokeBackend<ProviderTab | null>("get_only_app_tab", {
      usesAntigravity: readsQuotaAlone(),
    }).catch(() => null);
    if (opening !== openingsRef.current) return;
    const isPicked = picks !== tabPicksRef.current;
    if (!isPicked && tab && tab !== shownTab) openTab(tab);
    else if (activeTabRef.current === shownTab) await load();
  }, [hideCodexNames, load, openTab]);

  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    try {
      if (activeTab === "codex") {
        const list = await readCodexAccounts();
        await Promise.all([loadUsage(list), loadActiveStats(list)]);
      } else if (activeTab === "antigravity") {
        await loadAntigravity(true);
      } else {
        const list = await fetchProviderAccounts(activeTab);
        if (list) await loadProviderUsage(activeTab, list);
      }
    } catch (err) {
      setError(formatError(err));
    } finally {
      setRefreshing(false);
    }
  }, [activeTab, fetchProviderAccounts, loadActiveStats, loadAntigravity, loadProviderUsage, loadUsage, readCodexAccounts]);

  const handleAutoWarmupToggle = useCallback(async () => {
    const next = !autoWarmupAllEnabled;
    setAutoWarmupAllEnabled(next);
    try {
      if (isTauriRuntime()) {
        await invokeBackend("set_auto_warmup_config", { enabledAll: next });
      }
      writeAutoWarmupAllEnabled(next);
      if (isTauriRuntime()) {
        const { emit } = await import("@tauri-apps/api/event");
        await emit(AUTO_WARMUP_ALL_CHANGED_EVENT, next);
      }
    } catch (err) {
      setAutoWarmupAllEnabled(!next);
      setError(formatError(err));
    }
  }, [autoWarmupAllEnabled]);

  const handleDockDisplayMode = useCallback(
    async (mode: DockDisplayMode) => {
      const previous = dockDisplayMode;
      setDockDisplayMode(mode);
      try {
        const next = await invokeBackend<DockDisplayMode | null>("set_dock_display_mode", {
          mode,
        });
        setDockDisplayMode(next);
      } catch (err) {
        setDockDisplayMode(previous);
        setError(formatError(err));
      }
    },
    [dockDisplayMode]
  );

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    const unlisteners: (() => void)[] = [];

    void (async () => {
      const { listen } = await import("@tauri-apps/api/event");
      // The tab can change while a listener is still being set up
      const keep = (unlisten: () => void) => {
        if (disposed) unlisten();
        else unlisteners.push(unlisten);
      };
      keep(
        await listen(TRAY_REFRESH_EVENT, () => {
          syncThemeFromStorage();
          setAutoWarmupAllEnabled(readAutoWarmupAllEnabled());
          void handleOpened();
        })
      );
      keep(
        await listen<string[]>("codex-masks-changed", ({ payload }) => {
          maskRevision.current++;
          setCodexMasks(new Set(payload));
        })
      );
      keep(
        await listen(ACCOUNTS_CHANGED_EVENT, () => {
          if (activeTabRef.current === "codex") void load();
        })
      );
      keep(
        await listen<AntigravityAuto>("antigravity-auto-changed", ({ payload }) =>
          setAntigravityAuto(payload)
        )
      );
      keep(
        await listen<ThemeMode>(THEME_CHANGED_EVENT, ({ payload }) => {
          if (payload === "light" || payload === "dark") {
            applyTheme(payload);
          }
        })
      );
      keep(
        await listen<boolean>(AUTO_WARMUP_ALL_CHANGED_EVENT, ({ payload }) => {
          if (typeof payload === "boolean") {
            setAutoWarmupAllEnabled(payload);
          }
        })
      );
    })();

    return () => {
      disposed = true;
      unlisteners.forEach((unlisten) => unlisten());
    };
  }, [load, handleOpened]);

  const handleSwitch = useCallback(
    async (account: { id: string; is_active: boolean }) => {
      const provider = activeTab === "claude" ? activeTab : undefined;
      if (account.is_active) {
        void invokeBackend("hide_tray_window");
        return;
      }
      try {
        setSwitchingId(account.id);
        setError(null);
        const { emit } = await import("@tauri-apps/api/event");
        if (provider) {
          const note = await invokeBackend<string | null>("provider_switch_account", {
            provider,
            accountId: account.id,
            carryChats: readCarryChats(),
          });
          await emit(PROVIDER_ACCOUNTS_CHANGED_EVENT);
          await loadProvider(provider);
          if (note) {
            setError(note);
            return;
          }
        } else {
          const note = await invokeBackend<string | null>("switch_account", { accountId: account.id });
          await emit(ACCOUNTS_CHANGED_EVENT);
          if (note) {
            setError(note);
            return;
          }
        }
        void invokeBackend("hide_tray_window");
      } catch (err) {
        const message = formatError(err);
        if (message.startsWith(RUNNING_GUARD_PREFIX)) {
          const { emit } = await import("@tauri-apps/api/event");
          await emit(SWITCH_ACCOUNT_BLOCKED_EVENT, {
            provider,
            accountId: account.id,
            error: message,
          });
          void invokeBackend("open_main_window");
          return;
        }
        setError(message);
      } finally {
        setSwitchingId(null);
      }
    },
    [activeTab, loadProvider]
  );

  const renderRow = (
    account: Pick<AccountInfo, "id" | "name" | "email" | "plan_type" | "is_active">,
    usage: UsageInfo | undefined,
    {
      isCurrent,
      isMasked = false,
      details,
      stats,
    }: {
      isCurrent: boolean;
      isMasked?: boolean;
      details?: string | null;
      stats?: AccountUsageStats;
    }
  ) => {
    const plan = formatPlan(account.plan_type);
    const windows = shownWindows(usage);
    const name = isMasked ? "••••••" : account.name;
    const subtitle = [
      !isMasked && account.email !== name && account.email,
      isCurrent && plan,
    ].filter(Boolean).join(" · ");

    return (
      <button
        key={account.id}
        onClick={() => void handleSwitch(account)}
        disabled={switchingId !== null}
        aria-pressed={isCurrent}
        className={isCurrent ? "account current" : "account"}
      >
        <span className="summary">
          <span className="avatar" aria-hidden="true">{Array.from(name).slice(0, 2).join("").toUpperCase()}</span>
          <span className="who">
            <b title={name}>{name}</b>
            {subtitle && <small title={subtitle}>{subtitle}</small>}
          </span>
          <span className="badge">
            {switchingId === account.id ? "…" : isCurrent ? <><i />Active</> : plan}
          </span>
        </span>
        {windows.length > 0 ? (
          <span className={isCurrent ? "block" : "mini"}>
            {windows.map((w, index) => {
              const remaining = Math.min(100, Math.max(0, 100 - w.used));
              const reset = formatResetTime(w.resetAt);
              const countdown = reset === "now" ? "Resets now" : reset ? `Resets in ${reset}` : "";
              const title = [w.label, `${remaining.toFixed(0)}% left`, countdown, formatExactResetTime(w.resetAt)]
                .filter(Boolean).join(" · ");
              return (
                <span key={index} className={isCurrent ? "block" : undefined} title={title}>
                  {isCurrent ? (
                    <>
                      <span className="meter">
                        {w.label}<small>{countdown}</small><b>{remaining.toFixed(0)}%</b>
                      </span>
                      <QuotaTrack remaining={remaining} />
                    </>
                  ) : (
                    <>
                      <span className="label">{w.shortLabel ?? w.label}</span>
                      <QuotaTrack remaining={remaining} />
                      <b>{remaining.toFixed(0)}%</b>
                    </>
                  )}
                </span>
              );
            })}
          </span>
        ) : usage?.error ? (
          <small className="detail">Usage unavailable</small>
        ) : null}
        {!isMasked && details && <small className="detail">{details}</small>}
        {isCurrent && stats?.available && <TrayStats stats={stats} />}
      </button>
    );
  };

  const activeProviderAccount = findActive(providerAccounts);
  const auto =
    activeTab === "codex"
      ? {
          isOn: autoWarmupAllEnabled,
          isDisabled: accounts.length === 0,
          onToggle: () => void handleAutoWarmupToggle(),
        }
      : activeTab === "antigravity"
        ? antigravityAuto && {
            isOn: antigravityAuto.enabled,
            isDisabled: !antigravityAuto.enabled && !(isAntigravityCurrent && antigravityQuota?.email),
            onToggle: () =>
              void invokeBackend<AntigravityAuto>("antigravity_auto", {
                enabled: !antigravityAuto.enabled,
                email: antigravityQuota?.email,
              })
                .then(setAntigravityAuto)
                .catch((err) => setError(formatError(err))),
          }
        : claudeAuto.config && {
          isOn: claudeAuto.config.enabled_all,
          isDisabled: providerAccounts.length === 0,
          onToggle: () =>
            void claudeAuto
              .change({ enabledAll: !claudeAuto.config?.enabled_all })
              .catch((err) => setError(formatError(err))),
        };

  return (
    <div className="tray" data-provider-theme={activeTab}>
      <header>
        <span className="switcher-mark"><SwitcherIcon name="switcher" /></span>
        <h1>Switcher</h1>
        {activeTab !== "codex" && <BetaBadge />}
        {auto && (
          <button
            className="auto"
            role="switch"
            aria-checked={auto.isOn}
            onClick={auto.onToggle}
            disabled={auto.isDisabled}
            title={`${auto.isOn ? "Disable" : "Enable"} auto warm-up${activeTab === "antigravity" ? "" : " for all accounts"}`}
          >
            Auto<i />
          </button>
        )}
        <button
          className={refreshing ? "refresh busy" : "refresh"}
          onClick={() => void handleRefresh()}
          disabled={refreshing}
          title="Refresh usage"
          aria-label="Refresh usage"
        >
          <svg viewBox="0 0 24 24"><path d="M20 11a8 8 0 1 0-2 6M20 4v7h-7" /></svg>
        </button>
      </header>

      <ProviderCycle
        active={activeTab}
        onSelect={tab => {
          openTab(tab);
          selectTrayTab(tab, true);
        }}
      />

      <main key={activeTab} tabIndex={0} aria-label="Accounts">
      {loading ? (
          <div className="px-2 py-6 text-center text-xs text-gray-500 dark:text-gray-400">
            Loading...
          </div>
        ) : activeTab === "codex" ? (
          accounts.length === 0 ? (
            <div className="px-2 py-6 text-center text-xs text-gray-500 dark:text-gray-400">
              No accounts configured. Open Switcher to add one.
            </div>
          ) : (
            activeFirst(accounts, accounts.find(account => account.is_active)).map((account) =>
              renderRow(account, usageById[account.id], {
                isCurrent: account.is_active,
                isMasked: codexMasks?.has(account.id) ?? true,
                stats: statsById[account.id],
              })
            )
          )
        ) : activeTab === "antigravity" ? (
          antigravityQuota ? (
            renderRow(
              {
                id: "antigravity",
                name: antigravityQuota.email ?? "Account signed in to Antigravity",
                email: null,
                plan_type: null,
                is_active: true,
              },
              antigravityUsage(antigravityQuota),
              { isCurrent: true, isMasked: maskedIds.has("antigravity") }
            )
          ) : (
            <div className="px-2 py-6 text-center text-xs text-gray-500 dark:text-gray-400">
              Usage not read yet. Select ↻ to read it.
            </div>
          )
        ) : providerAccounts.length === 0 ? (
          <div className="px-2 py-6 text-center text-xs text-gray-500 dark:text-gray-400">
            No accounts configured. Open Switcher to add one.
          </div>
        ) : (
          activeFirst(providerAccounts, activeProviderAccount).map((account) => {
            const sides = describeSides(account);
            return renderRow(account, providerUsageById[account.id], {
              isCurrent: account === activeProviderAccount,
              isMasked: maskedIds.has(account.id),
              details: sides && account.desktop && isTerminalSwitch(account)
                  ? `${sides} (click to switch terminal)`
                  : sides,
            });
          })
        )}
      </main>

      {error && <div role="alert" className="tray-error">{error}</div>}

      {dockDisplayMode && (
        <div className="flex items-center gap-1 border-t border-gray-100 px-1.5 py-1.5 dark:border-gray-800">
          <span className="px-1.5 text-[11px] font-medium text-gray-500 dark:text-gray-400">
            Dock
          </span>
          <button
            onClick={() => void handleDockDisplayMode("show_in_dock")}
            className={`rounded-md px-2 py-1 text-[11px] font-semibold transition-colors ${
              dockDisplayMode === "show_in_dock"
                ? "bg-gray-900 text-white dark:bg-gray-100 dark:text-gray-900"
                : "bg-gray-100 text-gray-700 hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700"
            }`}
          >
            Show
          </button>
          <button
            onClick={() => void handleDockDisplayMode("menu_bar_only")}
            className={`rounded-md px-2 py-1 text-[11px] font-semibold transition-colors ${
              dockDisplayMode === "menu_bar_only"
                ? "bg-gray-900 text-white dark:bg-gray-100 dark:text-gray-900"
                : "bg-gray-100 text-gray-700 hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700"
            }`}
          >
            Menu Bar
          </button>
        </div>
      )}

      <footer>
        <button className="open" onClick={() => void invokeBackend("open_main_window")}>
          Open Codex Switcher
          <svg viewBox="0 0 24 24"><path d="M6 18 18 6M6 6h12v12" /></svg>
        </button>
        <button className="quit" onClick={() => void invokeBackend("quit_app")}>Quit</button>
      </footer>
    </div>
  );
}

export default TrayMenu;
