import { useCallback, useState, useRef, useEffect } from "react";
import type { AccountResetCredits, AccountWithUsage } from "../types";
import { invokeBackend } from "../lib/platform";
import { AccountUsageStats } from "./AccountUsageStats";
import { ResetCreditsMenu } from "./ResetCreditsMenu";
import { getResetCreditsDisplayCount, queueResetCreditsCheck } from "../lib/resetCredits";
import { needsRelogin } from "../lib/usageError";
import { UsageBar } from "./UsageBar";

const RESET_CREDITS_REFRESH_INTERVAL_MS = 6 * 60 * 60 * 1000;
const USAGE_STATS_OPEN_STORAGE_KEY_PREFIX = "usage-stats-open:";

interface AccountCardProps {
  account: AccountWithUsage;
  onSwitch: () => void;
  onRelogin: () => void;
  onWarmup: () => Promise<void>;
  onDelete: () => void;
  onRefresh: () => Promise<unknown>;
  onRename: (newName: string) => Promise<void>;
  switching?: boolean;
  switchDisabled?: boolean;
  codexRunning?: boolean;
  warmingUp?: boolean;
  masked?: boolean;
  onToggleMask?: () => void;
  autoWarmupEnabled?: boolean;
  autoWarmupManagedByAll?: boolean;
  autoWarmupLabel?: string;
  onToggleAutoWarmup?: () => void;
  autoSwitchIncluded?: boolean;
  onToggleAutoSwitch?: (accountId: string) => void;
}

function toggleButtonClass(enabled: boolean) {
  return `px-3 py-2 text-xs font-medium rounded-lg transition-colors whitespace-nowrap ${
    enabled
      ? "bg-emerald-50 dark:bg-emerald-900/20 enabled:hover:bg-emerald-100 dark:enabled:hover:bg-emerald-900/40 text-emerald-700 dark:text-emerald-300"
      : "bg-gray-100 dark:bg-gray-800 enabled:hover:bg-gray-200 dark:enabled:hover:bg-gray-700 text-gray-600 dark:text-gray-300"
  } disabled:opacity-60`;
}

function formatLastRefresh(date: Date | null): string {
  if (!date) return "Never";
  const now = new Date();
  const diff = Math.floor((now.getTime() - date.getTime()) / 1000);
  if (diff < 5) return "Just now";
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return date.toLocaleDateString();
}

function getSubscriptionStatus(timestamp: string | null | undefined): {
  label: string;
  className: string;
} {
  if (!timestamp) {
    return {
      label: "Expiry unavailable",
      className: "text-gray-400 dark:text-gray-500",
    };
  }

  const expiryDate = new Date(timestamp);
  const formattedDate = new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
  }).format(expiryDate);

  const remainingMs = expiryDate.getTime() - Date.now();
  if (remainingMs <= 0) {
    return {
      label: `Expired ${formattedDate}`,
      className: "text-red-500 dark:text-red-400",
    };
  }

  if (remainingMs <= 3 * 24 * 60 * 60 * 1000) {
    return {
      label: `Until ${formattedDate}`,
      className: "text-red-500 dark:text-red-400",
    };
  }

  if (remainingMs <= 7 * 24 * 60 * 60 * 1000) {
    return {
      label: `Until ${formattedDate}`,
      className: "text-amber-500 dark:text-amber-400",
    };
  }

  return {
    label: `Until ${formattedDate}`,
    className: "text-gray-400 dark:text-gray-500",
  };
}

function BlurredText({ children, blur }: { children: React.ReactNode; blur: boolean }) {
  return (
    <span
      className={`transition-all duration-200 select-none ${blur ? "blur-sm" : ""}`}
      style={blur ? { userSelect: "none" } : undefined}
    >
      {children}
    </span>
  );
}

export function AccountCard({
  account,
  onSwitch,
  onRelogin,
  onWarmup,
  onDelete,
  onRefresh,
  onRename,
  switching,
  switchDisabled,
  codexRunning = false,
  warmingUp,
  masked = false,
  onToggleMask,
  autoWarmupEnabled = false,
  autoWarmupManagedByAll = false,
  autoWarmupLabel,
  onToggleAutoWarmup,
  autoSwitchIncluded = true,
  onToggleAutoSwitch,
}: AccountCardProps) {
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [lastRefresh, setLastRefresh] = useState<Date | null>(
    account.usage && !account.usage.error ? new Date() : null
  );
  const [isEditing, setIsEditing] = useState(false);
  const [editName, setEditName] = useState(account.name);
  const [resetCredits, setResetCredits] = useState<AccountResetCredits | null>(null);
  const [resetCreditsError, setResetCreditsError] = useState(false);
  const [resetCreditsFailures, setResetCreditsFailures] = useState(0);
  const [resetCreditsLoading, setResetCreditsLoading] = useState(false);
  const [statsOpen, setStatsOpen] = useState<boolean>(() => {
    if (typeof window === "undefined") return account.is_active;
    try {
      const stored = window.localStorage.getItem(
        `${USAGE_STATS_OPEN_STORAGE_KEY_PREFIX}${account.id}`
      );
      if (stored !== null) return stored === "1";
    } catch {
      // Fall back to default.
    }
    return account.is_active;
  });
  const inputRef = useRef<HTMLInputElement>(null);
  const resetRequestSeq = useRef(0);

  const toggleStatsOpen = () => {
    setStatsOpen((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem(
          `${USAGE_STATS_OPEN_STORAGE_KEY_PREFIX}${account.id}`,
          next ? "1" : "0"
        );
      } catch {
        // Ignore storage errors; stats still toggle for the current session.
      }
      return next;
    });
  };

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

  const handleRefresh = async () => {
    setIsRefreshing(true);
    try {
      await onRefresh();
      void loadResetCredits();
    } finally {
      setIsRefreshing(false);
    }
  };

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

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Enter") {
      handleRename();
    } else if (e.key === "Escape") {
      setEditName(account.name);
      setIsEditing(false);
    }
  };

  const planDisplay = account.plan_type
    ? account.plan_type.charAt(0).toUpperCase() + account.plan_type.slice(1)
    : account.auth_mode === "api_key"
      ? "API Key"
      : "Unknown";

  const planColors: Record<string, string> = {
    pro: "bg-indigo-50 text-indigo-700 border-indigo-200 dark:bg-indigo-900/30 dark:text-indigo-300 dark:border-indigo-700",
    plus: "bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-900/30 dark:text-emerald-300 dark:border-emerald-700",
    team: "bg-blue-50 text-blue-700 border-blue-200 dark:bg-blue-900/30 dark:text-blue-300 dark:border-blue-700",
    enterprise: "bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-900/30 dark:text-amber-300 dark:border-amber-700",
    free: "bg-gray-50 text-gray-600 border-gray-200 dark:bg-gray-800 dark:text-gray-300 dark:border-gray-700",
    api_key: "bg-orange-50 text-orange-700 border-orange-200 dark:bg-orange-900/30 dark:text-orange-300 dark:border-orange-700",
  };

  const planKey = account.plan_type?.toLowerCase() || "api_key";
  const planColorClass = planColors[planKey] || planColors.free;
  const showSubscriptionStatus =
    account.auth_mode === "chat_g_p_t" && account.plan_type?.toLowerCase() !== "free";
  const subscriptionStatus = getSubscriptionStatus(account.subscription_expires_at);
  const compactResetCredits = !account.is_active;
  const showAutoSwitch = onToggleAutoSwitch && account.auth_mode === "chat_g_p_t";
  const hasResetCredits = getResetCreditsDisplayCount(resetCredits) > 0;

  const loadResetCredits = useCallback(async () => {
    const requestId = ++resetRequestSeq.current;

    if (account.auth_mode !== "chat_g_p_t") {
      setResetCredits(null);
      setResetCreditsError(false);
      return;
    }

    setResetCreditsLoading(true);
    try {
      const credits = await queueResetCreditsCheck(() =>
        invokeBackend<AccountResetCredits>("get_account_reset_credits", {
          accountId: account.id,
        })
      );
      if (requestId !== resetRequestSeq.current) return;
      setResetCredits(credits);
      setResetCreditsError(false);
      setResetCreditsFailures(0);
    } catch (error) {
      if (requestId !== resetRequestSeq.current) return;
      console.warn("Could not check reset credits:", error);
      // Preserve the last confirmed count rather than implying zero resets.
      setResetCreditsError(true);
      setResetCreditsFailures((failures) => Math.min(failures + 1, 4));
    } finally {
      if (requestId === resetRequestSeq.current) setResetCreditsLoading(false);
    }
  }, [account.auth_mode, account.id]);

  useEffect(() => {
    setResetCredits(null);
    setResetCreditsError(false);
    setResetCreditsFailures(0);

    void loadResetCredits();
    const timer = window.setInterval(() => {
      void loadResetCredits();
    }, RESET_CREDITS_REFRESH_INTERVAL_MS);

    return () => {
      resetRequestSeq.current += 1;
      window.clearInterval(timer);
    };
  }, [loadResetCredits]);

  useEffect(() => {
    if (!resetCreditsError || resetCreditsFailures < 1 || resetCreditsFailures > 3) return;
    // Bound transient retries (5m, 15m, 30m); the ordinary 6h poll still runs.
    const delays = [5, 15, 30] as const;
    const timer = window.setTimeout(
      () => void loadResetCredits(),
      (delays[resetCreditsFailures - 1] ?? 30) * 60 * 1000,
    );
    return () => window.clearTimeout(timer);
  }, [loadResetCredits, resetCreditsError, resetCreditsFailures]);

  return (
    <div
      className={`relative rounded-xl border p-5 transition-all duration-200 ${
        account.is_active
          ? "bg-white dark:bg-gray-900 border-emerald-400 shadow-sm"
          : "bg-white dark:bg-gray-900 border-gray-200 dark:border-gray-700 hover:border-gray-300 dark:hover:border-gray-600"
      }`}
    >
      {/* Header: only action buttons and plan badge reserve space beside the name.
          On the narrow cards the reset-credit pill gets a row of its own; on the
          full-width active card it sits beside the plan badge and wraps to its
          own line when the window is too narrow for both. */}
      <div className="mb-3 min-w-0">
        <div className="mb-1 flex min-w-0 flex-wrap items-center gap-2">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {account.is_active && (
              <span className="flex h-2 w-2 shrink-0">
                <span className="relative inline-flex h-2 w-2 rounded-full bg-green-500"></span>
              </span>
            )}
            {isEditing ? (
              <input
                ref={inputRef}
                type="text"
                value={editName}
                onChange={(e) => setEditName(e.target.value)}
                onBlur={handleRename}
                onKeyDown={handleKeyDown}
                className="min-w-0 w-full rounded border border-gray-300 bg-gray-100 px-2 py-0.5 font-semibold text-gray-900 focus:border-gray-500 focus:outline-none dark:border-gray-700 dark:bg-gray-800 dark:text-gray-100 dark:focus:border-gray-500"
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
                <BlurredText blur={masked}>{account.name}</BlurredText>
              </h3>
            )}
          </div>

          <div className="flex shrink-0 items-center justify-end gap-2">
            {/* Refresh */}
            <button
              onClick={handleRefresh}
              disabled={isRefreshing}
              className="p-1 text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300 transition-colors disabled:opacity-50"
              title="Refresh usage"
            >
              <span className={`inline-block h-4 w-4 text-base leading-none ${isRefreshing ? "animate-spin" : ""}`}>↻</span>
            </button>
            {/* Eye toggle */}
            {onToggleMask && (
              <button
                onClick={onToggleMask}
                className="p-1 text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
                title={masked ? "Show info" : "Hide info"}
              >
                {masked ? (
                  <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M13.875 18.825A10.05 10.05 0 0112 19c-4.478 0-8.268-2.943-9.543-7a9.97 9.97 0 011.563-3.029m5.858.908a3 3 0 114.243 4.243M9.878 9.878l4.242 4.242M9.88 9.88l-3.29-3.29m7.532 7.532l3.29 3.29M3 3l3.59 3.59m0 0A9.953 9.953 0 0112 5c4.478 0 8.268 2.943 9.543 7a10.025 10.025 0 01-4.132 5.411m0 0L21 21" />
                  </svg>
                ) : (
                  <svg className="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M15 12a3 3 0 11-6 0 3 3 0 016 0z" />
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M2.458 12C3.732 7.943 7.523 5 12 5c4.478 0 8.268 2.943 9.542 7-1.274 4.057-5.064 7-9.542 7-4.477 0-8.268-2.943-9.542-7z" />
                  </svg>
                )}
              </button>
            )}
            {/* Plan badge */}
            <span
              className={`px-2.5 py-1 text-xs font-medium rounded-full border ${planColorClass}`}
            >
              {planDisplay}
            </span>
          </div>

          {hasResetCredits && !compactResetCredits && (
            <div className="flex basis-full justify-end md:basis-auto">
              <ResetCreditsMenu compact={false} resetCredits={resetCredits} />
            </div>
          )}
        </div>

        {account.email && (
          <p className="min-w-0 truncate text-sm text-gray-500 dark:text-gray-400">
            <BlurredText blur={masked}>{account.email}</BlurredText>
          </p>
        )}
        {hasResetCredits && compactResetCredits && (
          <div className="mt-1 flex min-w-0 justify-end">
            <ResetCreditsMenu
              compact={compactResetCredits}
              resetCredits={resetCredits}
            />
          </div>
        )}
        {resetCreditsError && (
          <button
            type="button"
            onClick={() => void loadResetCredits()}
            disabled={resetCreditsLoading}
            title="Reset credits could not be checked. Your reset count may be out of date."
            className="mt-1 text-[11px] text-amber-700 underline decoration-dotted disabled:opacity-50 dark:text-amber-300"
          >
            {resetCreditsLoading ? "Checking resets…" : "Resets not verified · Retry"}
          </button>
        )}
      </div>

      {/* Usage */}
      <div className="mb-3">
        <UsageBar usage={account.usage} loading={isRefreshing || account.usageLoading} />
      </div>

      {account.auth_mode === "chat_g_p_t" && needsRelogin(account.usage?.error) && (
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg bg-amber-50 p-3 text-sm text-amber-800 dark:bg-amber-900/20 dark:text-amber-200">
          <span>Your login needs renewing.</span>
          <button
            onClick={onRelogin}
            disabled={switching || switchDisabled}
            className="rounded-lg border border-amber-300 px-3 py-1.5 font-medium hover:bg-amber-100 dark:border-amber-700 dark:hover:bg-amber-900/40 disabled:opacity-50"
          >
            Re-login
          </button>
        </div>
      )}

      {/* Last refresh time */}
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs mb-3">
        <div className="text-gray-400 dark:text-gray-500">
          Last updated: {formatLastRefresh(lastRefresh)}
        </div>
        {showSubscriptionStatus && (
          <div className={`text-right ${subscriptionStatus.className}`}>
            {subscriptionStatus.label}
          </div>
        )}
      </div>

      {/* Actions */}
      <div className={`flex gap-2 mt-3 ${showAutoSwitch ? "flex-wrap" : ""}`}>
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
            disabled={switching || switchDisabled}
            className={`flex-1 flex items-center justify-center gap-1.5 px-4 py-2 text-sm font-medium rounded-lg transition-colors disabled:opacity-50 disabled:cursor-not-allowed ${
              codexRunning
                ? "bg-blue-100 hover:bg-blue-200 dark:bg-blue-900/30 dark:hover:bg-blue-900/50 text-blue-800 dark:text-blue-300"
                : "bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900"
            }`}
            title={codexRunning ? "Close running Codex processes and switch account" : undefined}
          >
            {codexRunning && !switching && (
              <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} aria-hidden="true">
                <path strokeLinecap="round" strokeLinejoin="round" d="M12 9v4m0 4h.01M10.3 3.9 1.8 18.1A2 2 0 003.5 21h17a2 2 0 001.7-2.9L13.7 3.9a2 2 0 00-3.4 0Z" />
              </svg>
            )}
            {switching ? "Switching..." : "Switch"}
          </button>
        )}
        <button
          onClick={() => {
            void onWarmup();
          }}
          disabled={warmingUp}
          className={`px-3 py-2 text-sm rounded-lg transition-colors ${
            warmingUp
              ? "bg-amber-100 dark:bg-amber-900/30 text-amber-500 dark:text-amber-300"
              : "bg-amber-50 dark:bg-amber-900/20 hover:bg-amber-100 dark:hover:bg-amber-900/40 text-amber-700 dark:text-amber-300"
          }`}
          title={warmingUp ? "Sending warm-up request..." : "Send minimal warm-up request"}
        >
          ⚡
        </button>
        {onToggleAutoWarmup && (
          <button
            onClick={onToggleAutoWarmup}
            disabled={autoWarmupManagedByAll}
            className={toggleButtonClass(autoWarmupEnabled)}
            title={
              autoWarmupManagedByAll
                ? "Auto warm-up is enabled for all accounts"
                : autoWarmupEnabled
                  ? "Disable auto warm-up for this account"
                : "Enable auto warm-up for this account"
            }
          >
            <span className="flex items-center gap-1">
              <span>♻</span>
              <span>{autoWarmupLabel ?? (autoWarmupEnabled ? "on" : "off")}</span>
            </span>
          </button>
        )}
        {showAutoSwitch && (
          <button
            onClick={() => onToggleAutoSwitch(account.id)}
            disabled={switchDisabled}
            className={toggleButtonClass(autoSwitchIncluded)}
            title={`Automatic switching for this account is ${autoSwitchIncluded ? "on" : "off"}`}
            aria-label="Include this account in automatic switching"
            aria-pressed={autoSwitchIncluded}
          >
            🔀
          </button>
        )}
        <button
          onClick={toggleStatsOpen}
          className={`px-3 py-2 text-sm rounded-lg transition-colors ${
            statsOpen
              ? "bg-indigo-50 dark:bg-indigo-900/20 hover:bg-indigo-100 dark:hover:bg-indigo-900/40 text-indigo-600 dark:text-indigo-300"
              : "bg-gray-100 dark:bg-gray-800 hover:bg-gray-200 dark:hover:bg-gray-700 text-gray-600 dark:text-gray-300"
          }`}
          title={statsOpen ? "Hide usage statistics" : "Show usage statistics"}
        >
          <svg
            className="h-4 w-4"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
          >
            <path d="M4 19V5" strokeLinecap="round" />
            <path d="M4 19h16" strokeLinecap="round" />
            <path d="M8 15l3-4 3 2 4-6" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
        </button>
        <button
          onClick={onDelete}
          className="px-3 py-2 text-sm rounded-lg bg-red-50 dark:bg-red-900/20 hover:bg-red-100 dark:hover:bg-red-900/40 text-red-600 dark:text-red-300 transition-colors"
          title="Remove account"
        >
          ✕
        </button>
      </div>

      <AccountUsageStats
        accountId={account.id}
        enabled={account.auth_mode === "chat_g_p_t"}
        open={statsOpen}
        usage={account.usage}
        usageLoading={account.usageLoading}
      />
    </div>
  );
}
