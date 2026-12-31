import { useCallback, useState, useRef, useEffect } from "react";
import { t } from "../i18n";
import type { AccountResetCredits, AccountWithUsage } from "../types";
import { invokeBackend } from "../lib/platform";
import { AccountUsageStats } from "./AccountUsageStats";
import { ResetCreditsMenu, type AutomaticReset } from "./ResetCreditsMenu";
import { getResetCreditsDisplayCount, queueResetCreditsCheck } from "../lib/resetCredits";
import { needsRelogin } from "../lib/usageError";
import { MaskIcon } from "./MaskIcon";
import { UsageBar } from "./UsageBar";

const RESET_CREDITS_REFRESH_INTERVAL_MS = 6 * 60 * 60 * 1000;
const USAGE_STATS_OPEN_STORAGE_KEY_PREFIX = "usage-stats-open:";

type CodexOnly = "auth_mode" | "subscription_expires_at";

interface AccountCardProps {
  /** Accounts of other providers than Codex have no auth mode. */
  account: Omit<AccountWithUsage, CodexOnly> & Partial<Pick<AccountWithUsage, CodexOnly>>;
  /** Shown as the active account, though a switch may still have something to do. */
  isCurrent?: boolean;
  appName?: string;
  /** Second line under the name. */
  details?: string | null;
  switchLabel?: string;
  needsSignIn?: boolean;
  onSwitch: () => void;
  onRelogin?: () => void;
  onWarmup: () => Promise<void>;
  onDelete: () => void;
  onRefresh: () => Promise<unknown>;
  onRename: (newName: string) => Promise<void>;
  switching?: boolean;
  switchDisabled?: boolean;
  /** The switch has to close the app first. */
  appRunning?: boolean;
  warmingUp?: boolean;
  masked?: boolean;
  onToggleMask?: () => void;
  automaticReset?: AutomaticReset;
  autoWarmupSaving?: boolean;
  autoWarmupEnabled?: boolean;
  autoWarmupManagedByAll?: boolean;
  autoWarmupLabel?: string;
  onToggleAutoWarmup?: () => void;
}

function formatLastRefresh(date: Date | null): string {
  if (!date) return t("Never");
  const now = new Date();
  const diff = Math.floor((now.getTime() - date.getTime()) / 1000);
  if (diff < 5) return t("Just now");
  if (diff < 60) return `${diff}${t("s ago")}`;
  if (diff < 3600) return `${Math.floor(diff / 60)}${t("m ago")}`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}${t("h ago")}`;
  return date.toLocaleDateString();
}

function getSubscriptionStatus(timestamp: string | null | undefined): {
  label: string;
  className: string;
} {
  if (!timestamp) {
    return {
      label: t("Expiry unavailable"),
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
      label: `${t("Expired")} ${formattedDate}`,
      className: "text-red-500 dark:text-red-400",
    };
  }

  if (remainingMs <= 3 * 24 * 60 * 60 * 1000) {
    return {
      label: `${t("Until")} ${formattedDate}`,
      className: "text-red-500 dark:text-red-400",
    };
  }

  if (remainingMs <= 7 * 24 * 60 * 60 * 1000) {
    return {
      label: `${t("Until")} ${formattedDate}`,
      className: "text-amber-500 dark:text-amber-400",
    };
  }

  return {
    label: `${t("Until")} ${formattedDate}`,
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
  isCurrent = account.is_active,
  appName = "Codex",
  details,
  switchLabel = t("Switch"),
  needsSignIn = false,
  onSwitch,
  onRelogin,
  onWarmup,
  onDelete,
  onRefresh,
  onRename,
  switching,
  switchDisabled,
  appRunning = false,
  warmingUp,
  masked = false,
  onToggleMask,
  automaticReset,
  autoWarmupSaving = false,
  autoWarmupEnabled = false,
  autoWarmupManagedByAll = false,
  autoWarmupLabel,
  onToggleAutoWarmup,
}: AccountCardProps) {
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [lastRefresh, setLastRefresh] = useState<Date | null>(
    account.usage && !account.usage.error ? new Date() : null
  );
  const [isEditing, setIsEditing] = useState(false);
  const [editName, setEditName] = useState(account.name);
  const [codexResetCredits, setResetCredits] = useState<AccountResetCredits | null>(null);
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

  // The active card can show another account after a switch. End a rename meant for the old one.
  const renamingId = useRef(account.id);
  useEffect(() => {
    if (renamingId.current === account.id) return;
    renamingId.current = account.id;
    setIsEditing(false);
  }, [account.id]);

  const handleRename = async () => {
    if (renamingId.current !== account.id) return;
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
      : t("Unknown");

  const planColors: Record<string, string> = {
    max: "bg-purple-50 text-purple-700 border-purple-200 dark:bg-purple-900/30 dark:text-purple-300 dark:border-purple-700",
    pro: "bg-indigo-50 text-indigo-700 border-indigo-200 dark:bg-indigo-900/30 dark:text-indigo-300 dark:border-indigo-700",
    plus: "bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-900/30 dark:text-emerald-300 dark:border-emerald-700",
    team: "bg-blue-50 text-blue-700 border-blue-200 dark:bg-blue-900/30 dark:text-blue-300 dark:border-blue-700",
    enterprise: "bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-900/30 dark:text-amber-300 dark:border-amber-700",
    free: "bg-gray-50 text-gray-600 border-gray-200 dark:bg-gray-800 dark:text-gray-300 dark:border-gray-700",
    api_key: "bg-orange-50 text-orange-700 border-orange-200 dark:bg-orange-900/30 dark:text-orange-300 dark:border-orange-700",
  };

  const planKey = account.plan_type?.toLowerCase() || (account.auth_mode ? "api_key" : "free");
  // "max 20x" has the color of "max"
  const planColorClass = planColors[planKey.split(" ")[0]] || planColors.free;
  const showSubscriptionStatus =
    account.auth_mode === "chat_g_p_t" && account.plan_type?.toLowerCase() !== "free";
  const subscriptionStatus = getSubscriptionStatus(account.subscription_expires_at);
  const resetCredits = codexResetCredits ?? account.usage?.reset_credits ?? null;
  const warmupStatus = autoWarmupLabel ?? (autoWarmupEnabled ? t("on") : t("off"));
  const showResetMenu = getResetCreditsDisplayCount(resetCredits) > 0 || !!automaticReset;
  const resetMenu = showResetMenu && (
    <ResetCreditsMenu
      accountName={masked ? null : account.name}
      automatic={automaticReset}
      resetCredits={resetCredits}
      unverified={resetCreditsError}
    />
  );
  const lastReset = automaticReset?.last;
  const previousReset = useRef(lastReset?.at);
  useEffect(() => {
    if (lastReset?.outcome !== "reset" || previousReset.current === lastReset.at) return;
    previousReset.current = lastReset.at;
    void onRefresh().catch(() => {});
  }, [lastReset?.at, lastReset?.outcome, onRefresh]);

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
  }, [loadResetCredits, lastReset?.at, lastReset?.outcome]);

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
      className={`@container relative rounded-xl border p-3 sm:p-5 transition-all duration-200 ${
        isCurrent
          ? "bg-white dark:bg-gray-900 border-emerald-400 shadow-sm"
          : "bg-white dark:bg-gray-900 border-gray-200 dark:border-gray-700 hover:border-gray-300 dark:hover:border-gray-600"
      }`}
    >
      {/* Keep the name and email together. Use the card width, since a
          two-column desktop can have less room per card than a phone. */}
      <div className="mb-3 min-w-0">
        <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {isCurrent && (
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
                title={masked ? undefined : `${account.name} — ${t("click to rename")}`}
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
              title={t("Refresh usage")}
            >
              <span className={`inline-block h-4 w-4 text-base leading-none ${isRefreshing ? "animate-spin" : ""}`}>↻</span>
            </button>
            {/* Eye toggle */}
            {onToggleMask && (
              <button
                onClick={onToggleMask}
                className="p-1 text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
                title={masked ? t("Show info") : t("Hide info")}
              >
                <MaskIcon masked={masked} />
              </button>
            )}
            {/* Plan badge */}
            <span
              className={`px-2.5 py-1 text-xs font-medium rounded-full border ${planColorClass}`}
            >
              {planDisplay}
            </span>
          </div>

          {resetMenu && (
            <div className="order-last flex min-w-0 max-w-full basis-full justify-end @min-[32rem]:order-none @min-[32rem]:max-w-1/2 @min-[32rem]:basis-auto">
              {resetMenu}
            </div>
          )}
          {account.email && (
            <p className="min-w-0 basis-full truncate text-sm text-gray-500 dark:text-gray-400">
              <BlurredText blur={masked}>{account.email}</BlurredText>
            </p>
          )}
        </div>
        {details && <p className="mt-0.5 text-xs text-gray-500 dark:text-gray-400">{details}</p>}
        {resetCreditsError && (
          <button
            type="button"
            onClick={() => void loadResetCredits()}
            disabled={resetCreditsLoading}
            title={t("Reset credits could not be checked. Your reset count may be out of date.")}
            className="mt-1 text-[11px] text-amber-700 underline decoration-dotted disabled:opacity-50 dark:text-amber-300"
          >
            {resetCreditsLoading ? t("Checking resets…") : t("Resets not verified · Retry")}
          </button>
        )}
      </div>

      {/* A rejected saved login gets one explanation and a direct action. */}
      {account.auth_mode === "chat_g_p_t" && onRelogin && needsRelogin(account.usage?.error) ? (
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg bg-amber-50 p-3 text-sm text-amber-800 dark:bg-amber-900/20 dark:text-amber-200">
          <span role="status" className="min-w-0 flex-[1_1_12rem]">{t("Your session in Switcher expired. Other apps may still be signed in.")}</span>
          <button
            onClick={onRelogin}
            disabled={switching || switchDisabled}
            className="rounded-lg border border-amber-300 px-3 py-1.5 font-medium hover:bg-amber-100 dark:border-amber-700 dark:hover:bg-amber-900/40 disabled:opacity-50"
          >
            {t("Sign in again")}
          </button>
        </div>
      ) : (
        <div className="mb-3">
          <UsageBar
            usage={account.usage}
            loading={isRefreshing || account.usageLoading}
            isProvider={!account.auth_mode}
          />
        </div>
      )}

      {/* Last refresh time */}
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs mb-3">
        <div className="text-gray-500 dark:text-gray-400">
          {t("Last updated: {0}", formatLastRefresh(lastRefresh))}
        </div>
        {showSubscriptionStatus && (
          <div className={`text-right ${subscriptionStatus.className}`}>
            {subscriptionStatus.label}
          </div>
        )}
      </div>

      {/* Actions */}
      <div className="flex flex-wrap gap-1.5 sm:gap-2 mt-3 max-[380px]:[&>button]:px-2">
        {account.is_active ? (
          <button
            disabled
            className="flex-1 whitespace-nowrap px-2 sm:px-4 py-2 text-sm font-medium rounded-lg bg-gray-100 dark:bg-gray-800 text-gray-500 dark:text-gray-400 border border-gray-200 dark:border-gray-700 cursor-default"
          >
            {t("✓ Active")}
          </button>
        ) : (
          <button
            onClick={onSwitch}
            disabled={switching || switchDisabled || needsSignIn}
            className={`flex-1 flex items-center justify-center gap-1.5 px-2 sm:px-4 py-2 text-sm font-medium rounded-lg transition-colors disabled:opacity-50 disabled:cursor-not-allowed ${
              appRunning
                ? "bg-blue-100 hover:bg-blue-200 dark:bg-blue-900/30 dark:hover:bg-blue-900/50 text-blue-800 dark:text-blue-300"
                : "bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900"
            }`}
            title={
              needsSignIn
                ? t("Sign in to this account once in {0}, then it can be switched to", appName)
                : appRunning
                  ? `${t("Close running")} ${appName} ${t("processes and switch account")}`
                  : undefined
            }
          >
            {appRunning && !switching && (
              <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} aria-hidden="true">
                <path strokeLinecap="round" strokeLinejoin="round" d="M12 9v4m0 4h.01M10.3 3.9 1.8 18.1A2 2 0 003.5 21h17a2 2 0 001.7-2.9L13.7 3.9a2 2 0 00-3.4 0Z" />
              </svg>
            )}
            {switching ? t("Switching...") : needsSignIn ? t("Sign-in needed") : switchLabel}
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
          title={warmingUp ? t("Sending warm-up request...") : t("Send minimal warm-up request")}
        >
          ⚡
        </button>
        {onToggleAutoWarmup && (
          <button
            onClick={onToggleAutoWarmup}
            aria-pressed={autoWarmupEnabled}
            aria-label={t("Auto warm-up, {0}", warmupStatus)}
            disabled={autoWarmupManagedByAll || autoWarmupSaving}
            className={`px-2 py-2 text-xs font-medium rounded-lg transition-colors whitespace-nowrap ${
              autoWarmupEnabled
                ? "bg-emerald-50 dark:bg-emerald-900/20 text-emerald-700 dark:text-emerald-300"
                : "bg-gray-100 dark:bg-gray-800 hover:bg-gray-200 dark:hover:bg-gray-700 text-gray-600 dark:text-gray-300"
            } disabled:opacity-60`}
            title={
              autoWarmupManagedByAll
                ? t("Auto warm-up is enabled for all accounts")
                : autoWarmupEnabled
                  ? t("Disable auto warm-up for this account")
                : t("Enable auto warm-up for this account")
            }
          >
            <span className="flex items-center gap-1">
              <span className="@min-[24rem]:hidden">{t("Auto")}</span>
              <span className="hidden @min-[24rem]:inline">{t("Auto warm-up")}</span>
              <span>{warmupStatus}</span>
            </span>
          </button>
        )}
        {account.auth_mode && (
          <button
            onClick={toggleStatsOpen}
            className={`px-3 py-2 text-sm rounded-lg transition-colors ${
              statsOpen
                ? "bg-indigo-50 dark:bg-indigo-900/20 hover:bg-indigo-100 dark:hover:bg-indigo-900/40 text-indigo-600 dark:text-indigo-300"
                : "bg-gray-100 dark:bg-gray-800 hover:bg-gray-200 dark:hover:bg-gray-700 text-gray-600 dark:text-gray-300"
            }`}
            title={statsOpen ? t("Hide usage statistics") : t("Show usage statistics")}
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
        )}
        <button
          onClick={onDelete}
          className="px-3 py-2 text-sm rounded-lg bg-red-50 dark:bg-red-900/20 hover:bg-red-100 dark:hover:bg-red-900/40 text-red-600 dark:text-red-300 transition-colors"
          title={t("Remove account")}
        >
          ✕
        </button>
      </div>

      {account.auth_mode && (
        <AccountUsageStats
          accountId={account.id}
          enabled={account.auth_mode === "chat_g_p_t"}
          open={statsOpen}
          usage={account.usage}
          usageLoading={account.usageLoading}
        />
      )}
    </div>
  );
}
