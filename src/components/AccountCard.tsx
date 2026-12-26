import type { DashboardRow } from "./AccountList";
import { SwitcherIcon } from "./SwitcherIcon";
import { RoutingMatch } from "./RoutingMatch";
import { useCallback, useLayoutEffect, useState, useRef, useEffect } from "react";
import type { AccountResetCredits, AccountWithUsage } from "../types";
import { invokeBackend } from "../lib/platform";
import { AccountUsageStats } from "./AccountUsageStats";
import { ResetCreditsMenu } from "./ResetCreditsMenu";
import { getResetCreditsDisplayCount, queueResetCreditsCheck } from "../lib/resetCredits";
import { needsRelogin } from "../lib/usageError";
import { MaskIcon } from "./MaskIcon";
import { UsageBar } from "./UsageBar";

const RESET_CREDITS_REFRESH_INTERVAL_MS = 6 * 60 * 60 * 1000;
const USAGE_STATS_OPEN_STORAGE_KEY_PREFIX = "usage-stats-open:";

type CodexOnly = "auth_mode" | "subscription_expires_at";

interface AccountCardProps {
  deletePending?: boolean;
  dashboard?: DashboardRow;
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
  searchResult?: boolean;
  onToggleMask?: () => void;
  autoWarmupEnabled?: boolean;
  autoWarmupManagedByAll?: boolean;
  autoWarmupLabel?: string;
  onToggleAutoWarmup?: () => void;
}

function formatLastRefresh(date: Date | null): string {
  if (!date) return "Never";
  const now = new Date();
  const diff = Math.floor((now.getTime() - date.getTime()) / 1000);
  if (diff < 5) return "Just now";
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return date.toLocaleDateString("en-US");
}

let expiryFormatter: Intl.DateTimeFormat | undefined;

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
  expiryFormatter ??= new Intl.DateTimeFormat("en-US", {
    month: "short",
    day: "numeric",
    year: "numeric",
  });
  const formattedDate = expiryFormatter.format(expiryDate);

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


export function AccountCard({
  dashboard,
  deletePending,
  account,
  isCurrent = account.is_active,
  appName = "Codex",
  details,
  switchLabel = "Switch",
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
  masked: maskEnabled = false,
  searchResult = false,
  onToggleMask,
  autoWarmupEnabled = false,
  autoWarmupManagedByAll = false,
  autoWarmupLabel,
  onToggleAutoWarmup,
}: AccountCardProps) {
  const [managing, setManaging] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const entry = useRef<HTMLElement>(null);
  useEffect(() => {
    if (managing) dialog.current?.showModal();
    else dialog.current?.close();
  }, [managing]);
  useEffect(() => { setManaging(false); }, [account.id, !!dashboard]);
  useLayoutEffect(() => {
    const row = entry.current;
    const stack = row?.parentElement;
    if (!dashboard?.expanded || !row || !stack) return;
    // Keep the selected row visible as both accordion panels resize.
    const follow = () => {
      const area = stack.getBoundingClientRect();
      const bounds = row.getBoundingClientRect();
      const delta = bounds.top < area.top || bounds.height > area.height
        ? bounds.top - area.top : Math.max(0, bounds.bottom - area.bottom);
      if (Math.abs(delta) >= 1) stack.scrollTop += delta;
    };
    follow();
    const transitions = row.querySelector(".dash-detail")?.getAnimations() ?? [];
    if (!transitions.length) return;
    const observer = new ResizeObserver(follow);
    observer.observe(row);
    const stop = () => observer.disconnect();
    void Promise.allSettled(transitions.map(animation => animation.finished)).then(stop);
    stack.addEventListener("wheel", stop, { once: true });
    return () => {
      stop();
      stack.removeEventListener("wheel", stop);
    };
  }, [dashboard?.expanded]);
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [lastRefresh, setLastRefresh] = useState<Date | null>(
    () => account.usage && !account.usage.error ? new Date() : null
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

  const showSubscriptionStatus =
    account.auth_mode === "chat_g_p_t" && account.plan_type?.toLowerCase() !== "free";
  const subscriptionStatus = getSubscriptionStatus(account.subscription_expires_at);
  const resetCredits = codexResetCredits ?? account.usage?.reset_credits ?? null;
  const compactResetCredits = !account.is_active;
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
    if (account.auth_mode !== "chat_g_p_t") return;
    const timer = window.setInterval(() => {
      void loadResetCredits();
    }, RESET_CREDITS_REFRESH_INTERVAL_MS);

    return () => {
      resetRequestSeq.current += 1;
      window.clearInterval(timer);
    };
  }, [account.auth_mode, loadResetCredits]);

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

  const masked = maskEnabled && (!searchResult || managing);
  const controls = (!dashboard || managing) && (
    <>
      <div className="sw-identity">
        <span className="sw-avatar" aria-hidden="true">
          {masked ? "••" : Array.from(account.name).slice(0, 2).join("").toUpperCase()}
        </span>
        <div className="mb-1 flex min-w-0 flex-wrap items-center gap-2">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {isEditing && !masked ? (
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
                {masked ? "Hidden account" : account.name}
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
              <span className={isRefreshing ? "block animate-spin" : "block"}><SwitcherIcon name="refresh" /></span>
            </button>
            {/* Eye toggle */}
            {onToggleMask && (
              <button
                onClick={onToggleMask}
                className="p-1 text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
                title={maskEnabled ? "Show info" : "Hide info"}
              >
                <MaskIcon masked={maskEnabled} />
              </button>
            )}
            {/* Plan badge */}
            <span
              className="sw-plan"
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

        {!masked && account.email && account.email !== account.name && (
          <p className="sw-email truncate">
            {account.email}
          </p>
        )}
        {!masked && details && <p className="mt-0.5 text-xs text-gray-500 dark:text-gray-400">{details}</p>}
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
      <div className="sw-usage">
        <UsageBar
          usage={account.usage}
          loading={isRefreshing || account.usageLoading}
          isProvider={!account.auth_mode}
        />
      </div>

      {account.auth_mode === "chat_g_p_t" && needsRelogin(account.usage?.error) && (
        <div className="sw-wide flex flex-wrap items-center justify-between gap-2 rounded-lg bg-amber-50 p-3 text-sm text-amber-800 dark:bg-amber-900/20 dark:text-amber-200">
          <span>Your login needs renewing.</span>
          <button
            onClick={() => { setManaging(false); onRelogin?.(); }}
            disabled={switching || switchDisabled}
            className="rounded-lg border border-amber-300 px-3 py-1.5 font-medium hover:bg-amber-100 dark:border-amber-700 dark:hover:bg-amber-900/40 disabled:opacity-50"
          >
            Re-login
          </button>
        </div>
      )}

      {/* Last refresh time */}
      <div className="sw-meta">
        <div className="text-gray-400 dark:text-gray-500">
          Updated {formatLastRefresh(lastRefresh)}
        </div>
        {showSubscriptionStatus && (
          <div className={`text-right ${subscriptionStatus.className}`}>
            {subscriptionStatus.label}
          </div>
        )}
      </div>

      {/* Actions */}
      <div className="sw-actions">
        {account.auth_mode === "chat_g_p_t" && <RoutingMatch id={account.id} />}
        {account.is_active ? (
          <button
            disabled
            className="sw-current"
          >
            Active
          </button>
        ) : (
          <button
            onClick={() => { setManaging(false); onSwitch(); }}
            disabled={switching || switchDisabled || needsSignIn}
            className="sw-switch"
            title={
              needsSignIn
                ? `Sign in to this account once in ${appName}, then it can be switched to`
                : appRunning
                  ? `Close running ${appName} processes and switch account`
                  : undefined
            }
          >
            {appRunning && !switching && (
              <svg className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} aria-hidden="true">
                <path strokeLinecap="round" strokeLinejoin="round" d="M12 9v4m0 4h.01M10.3 3.9 1.8 18.1A2 2 0 003.5 21h17a2 2 0 001.7-2.9L13.7 3.9a2 2 0 00-3.4 0Z" />
              </svg>
            )}
            {switching ? "Switching..." : needsSignIn ? "Sign-in needed" : switchLabel}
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
          <SwitcherIcon name="bolt" />
        </button>
        {onToggleAutoWarmup && (
          <button
            onClick={onToggleAutoWarmup}
            disabled={autoWarmupManagedByAll}
            className={`px-3 py-2 text-xs font-medium rounded-lg transition-colors whitespace-nowrap ${
              autoWarmupEnabled
                ? "bg-emerald-50 dark:bg-emerald-900/20 text-emerald-700 dark:text-emerald-300"
                : "bg-gray-100 dark:bg-gray-800 hover:bg-gray-200 dark:hover:bg-gray-700 text-gray-600 dark:text-gray-300"
            } disabled:opacity-60`}
            title={
              autoWarmupManagedByAll
                ? "Auto warm-up is enabled for all accounts"
                : autoWarmupEnabled
                  ? "Disable auto warm-up for this account"
                : "Enable auto warm-up for this account"
            }
          >
            <span className="flex items-center gap-1">
              <SwitcherIcon name="refresh" />
              <span>{autoWarmupLabel ?? (autoWarmupEnabled ? "on" : "off")}</span>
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
        )}
        <button
          onClick={onDelete}
          className="px-3 py-2 text-sm rounded-lg bg-red-50 dark:bg-red-900/20 hover:bg-red-100 dark:hover:bg-red-900/40 text-red-600 dark:text-red-300 transition-colors"
          title="Remove account"
        >
          {managing && deletePending ? "Confirm removal" : <SwitcherIcon name="trash" />}
        </button>
      </div>

    </>
  );

  const stats = account.auth_mode && (
    <AccountUsageStats
      chart={dashboard?.chart}
      onManage={() => setManaging(true)}
      accountId={account.id}
      enabled={account.auth_mode === "chat_g_p_t"}
      open={statsOpen && (!dashboard || managing)}
      usage={account.usage}
      usageLoading={account.usageLoading}
    />
  );

  if (!dashboard) {
    return <div className="sw-card" data-active={isCurrent}>{controls}{stats}</div>;
  }

  return (
    <article ref={entry} className="dash-entry" data-open={dashboard.expanded}>
      <button className="dash-head" aria-expanded={dashboard.expanded} onClick={dashboard.toggle}>
        <SwitcherIcon name="chevron" />
        <span className="dash-avatar" aria-hidden="true">
          {masked ? "••" : Array.from(account.name).slice(0, 2).join("").toUpperCase()}
        </span>
        <span className="dash-who">
          <b title={masked ? undefined : account.name}>{masked ? "Hidden account" : account.name}</b>
          <small title={masked ? undefined : account.email || undefined}>
            {masked ? appName : account.email && account.email !== account.name ? account.email : details || planDisplay || appName}
          </small>
        </span>
        {isCurrent ? <span className="dash-active">Active</span> : <span className="dash-plan">{planDisplay}</span>}
      </button>
      <div className="dash-detail" inert={!dashboard.expanded}>
        <div className="dash-clip">
          <div className="dash-inside">
            <UsageBar usage={account.usage} loading={isRefreshing || account.usageLoading} isProvider={!account.auth_mode} />
            {account.auth_mode === "chat_g_p_t" && <RoutingMatch id={account.id} hideEmpty />}
            <div className="dash-footer">
              <button onClick={() => setManaging(true)}>Manage</button>
              {(!isCurrent || needsSignIn) && (
                <button onClick={onSwitch} disabled={switching || switchDisabled || needsSignIn}
                  title={appRunning ? `Close running ${appName} processes and switch account` : undefined}>
                  {appRunning && <SwitcherIcon name="alert" />}
                  {switching ? "Switching…" : needsSignIn ? "Sign-in needed" : switchLabel}
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
      <dialog className="dash-manage" ref={dialog} aria-label="Manage account"
        onClose={() => setManaging(false)}>
        {managing && <div className="dash-manage-title"><h2>Manage account</h2>
          <button onClick={() => dialog.current?.close()} aria-label="Close account details">✕</button>
        </div>}
        <div className="manage-scroll">
          {controls}
          {stats}
        </div>
      </dialog>
    </article>
  );
}
