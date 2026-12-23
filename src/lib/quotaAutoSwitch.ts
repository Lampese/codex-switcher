import type { AccountInfo, CodexProcessInfo, UsageInfo } from "../types";
import { desktopReopenArgs } from "./desktopReopen.ts";
import { usageAuthFailure } from "./usageError.ts";
import { finishSessionRecovery, type RecoveryProgress, type RecoveryState } from "./sessionRecovery.ts";

export const AUTO_SWITCH_STORAGE_KEY = "auto-switch-exhausted-codex-account";
export const AUTO_SWITCH_INTERVAL_MS = 60_000;
export const AUTO_SWITCH_COOLDOWN_MS = 5 * 60_000;

export function readAutoSwitchEnabled(): boolean {
  try { return window.localStorage.getItem(AUTO_SWITCH_STORAGE_KEY) === "true"; }
  catch { return false; }
}

export function quotaState(usage: UsageInfo): "available" | "exhausted" | "unknown" {
  if (usage.error) return "unknown";
  // Credits can still fund requests after an included usage window is exhausted.
  if (usage.unlimited_credits === true || usage.has_credits === true) return "available";
  const windows = [
    [usage.primary_used_percent, usage.primary_window_minutes, usage.primary_resets_at],
    [usage.secondary_used_percent, usage.secondary_window_minutes, usage.secondary_resets_at],
  ].filter((window) => window.some((value) => value != null));
  if (windows.some(([used]) => used != null && Number.isFinite(used) && used >= 100)) return "exhausted";
  if (!windows.length || windows.some(([used]) => used == null || !Number.isFinite(used) || used < 0)) return "unknown";
  return "available";
}

type AccountStatus = ReturnType<typeof quotaState> | "terminal" | "recoverable" | "uncertain" | "usage-unavailable";
type SwitchReason = "quota" | "auth";
type ExcludedAccount = {
  status: "terminal" | "retry";
  revision: AccountInfo["credential_revision"];
  lastUsedAt: AccountInfo["last_used_at"];
  delay: number;
  retryAt: number;
};

export type AutoSwitchPool = Map<string, ExcludedAccount>;
type SourceObservation = {
  accountId: string;
  credentialRevision: AccountInfo["credential_revision"];
  liveRevision: string;
  firstAt: number;
};
export type AuthFailureObservation = { current: SourceObservation | null };
export type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
type UsageReading = { usage: UsageInfo; current: () => boolean };
// Card reads (false) follow the displayed revision. Automatic probes (true)
// and validation use native snapshots, but only probes advance retry backoff.
type UsageMode = boolean | "validate";
export type ReadUsage = (account: AccountInfo, invoke: Invoke, cancelled: () => boolean, probe: UsageMode) => Promise<UsageReading | null>;
export type SwitchOutcome = { status: "committed" } | { status: "rejected" | "pending"; message: string };
export type AutomaticSwitchSource = { account: AccountInfo; live_revision: string; terminal_auth_failure: boolean };
export type AutoSwitchResult = { message: string; switched: boolean };
export type AutoSwitchSelection = {
  accountId: string;
  expectedActiveId: string;
  expectedSourceRevision: string;
  expectedTargetRevision: string;
};

const FIRST_RECOVERY_DELAY_MS = 2 * AUTO_SWITCH_INTERVAL_MS;
const MAX_RECOVERY_DELAY_MS = 10 * AUTO_SWITCH_INTERVAL_MS;
export const AUTH_FAILURE_GRACE_MS = AUTO_SWITCH_INTERVAL_MS;

class TargetUnavailable extends Error {}

interface AutoSwitchDependencies {
  onAttempt?: () => void;
  invoke: Invoke;
  cancelled: () => boolean;
  active: () => boolean;
  switchAccount: (
    target: AccountInfo,
    selection: AutoSwitchSelection,
    reopen: boolean,
    reason: SwitchReason,
    validate: () => Promise<void | (() => void)>,
  ) => Promise<AutoSwitchResult>;
  pool: AutoSwitchPool;
  observation: AuthFailureObservation;
  readUsage: ReadUsage;
  now?: () => number;
  allowQuotaSwitch?: boolean;
}

function accountUsageStatus(usage: UsageInfo | null): AccountStatus {
  if (!usage) return "unknown";
  return usage.error ? usageAuthFailure(usage.error) ?? "usage-unavailable" : quotaState(usage);
}

function matchesRecord(record: ExcludedAccount, account: AccountInfo) {
  return record.revision === account.credential_revision && record.lastUsedAt === account.last_used_at;
}

export function automaticUsageAccounts<T extends AccountInfo>(accounts: T[], pool?: AutoSwitchPool): T[] {
  return pool ? accounts.filter(account => {
    const record = pool.get(account.id);
    return account.is_active || !record || !matchesRecord(record, account);
  }) : accounts;
}

export function observeAccountUsage(
  pool: AutoSwitchPool,
  account: AccountInfo,
  usage: UsageInfo,
  now: number,
  probe = false,
) {
  if (account.auth_mode === "api_key") return;
  const status = accountUsageStatus(usage);
  if (status === "available" || status === "exhausted" || status === "unknown") {
    pool.delete(account.id);
    return;
  }
  const previous = pool.get(account.id);
  if (previous && matchesRecord(previous, account) && !probe && previous.status === (status === "terminal" ? "terminal" : "retry")) return;
  const delay = status === "terminal" ? MAX_RECOVERY_DELAY_MS
    : previous?.status === "retry" && matchesRecord(previous, account)
      ? Math.min(previous.delay * 2, MAX_RECOVERY_DELAY_MS)
      : FIRST_RECOVERY_DELAY_MS;
  pool.set(account.id, {
    status: status === "terminal" ? "terminal" : "retry",
    revision: account.credential_revision,
    lastUsedAt: account.last_used_at,
    delay,
    retryAt: now + delay,
  });
}

export function createAccountCatalogue() {
  let accounts = new Map<string, AccountInfo>();
  const removals = new Map<string, number>();
  const remove = (id: string) => {
    accounts.delete(id);
    removals.set(id, (removals.get(id) ?? 0) + 1);
  };
  return {
    current: (id: string) => accounts.get(id),
    removalVersion: (id: string) => removals.get(id) ?? 0,
    remove,
    replace: (list: AccountInfo[]) => {
      const next = new Map(list.map(account => [account.id, account]));
      const removed: string[] = [];
      for (const id of accounts.keys()) {
        if (!next.has(id)) {
          remove(id);
          removed.push(id);
        }
      }
      accounts = next;
      return removed;
    },
  };
}

export function applyAccountMetadata<T extends AccountInfo>(account: T, requested: AccountInfo, metadata: AccountInfo): T {
  return account.id === requested.id && metadata.id === requested.id
    && account.credential_revision === requested.credential_revision
    && metadata.credential_revision === requested.credential_revision
    ? { ...account, plan_type: metadata.plan_type, subscription_expires_at: metadata.subscription_expires_at }
    : account;
}

function resetOnSourceRecovery(
  observation: AuthFailureObservation | undefined,
  account: AccountInfo,
  usage: UsageInfo,
) {
  const known = observation?.current;
  if (observation && known?.accountId === account.id
    && (known.credentialRevision !== (usage.credential_revision ?? account.credential_revision)
      || accountUsageStatus(usage) !== "recoverable")) {
    observation.current = null;
  }
}

interface UsageReaderOptions {
  context: () => { pool?: AutoSwitchPool; mounted: boolean; observation?: AuthFailureObservation };
  resolveAccount: (id: string) => AccountInfo | undefined;
  removalVersion: (id: string) => number;
  fromError: (account: AccountInfo, error: unknown) => UsageInfo;
  started: (account: AccountInfo, current: () => boolean) => void;
  published: (account: AccountInfo, usage: UsageInfo, current: () => boolean) => void;
  discarded: (account: AccountInfo, current: () => boolean, clearUsage: boolean) => void;
  now?: () => number;
}

/** All usage reads for a card share this ordering, including automatic probes. */
export function createAccountUsageReader({
  context, resolveAccount, removalVersion, fromError, started, published, discarded,
  now = () => performance.now(),
}: UsageReaderOptions): ReadUsage {
  let next = 0;
  const latest = new Map<string, number>();
  const read = async (
    account: AccountInfo, invoke: Invoke, cancelled: () => boolean, probe: UsageMode, retry: boolean,
  ): Promise<UsageReading | null> => {
    const version = removalVersion(account.id);
    if (version && !resolveAccount(account.id)) return null;
    const request = ++next;
    latest.set(account.id, request);
    const { pool, observation } = context();
    const isLatest = () => latest.get(account.id) === request && context().mounted
      && removalVersion(account.id) === version;
    const canPublish = () => isLatest() && !cancelled() && context().pool === pool;
    if (!probe) started(account, canPublish);
    let usage: UsageInfo;
    try {
      usage = await invoke<UsageInfo>("get_usage", { accountId: account.id, reportTray: false });
    } catch (error) {
      usage = fromError(account, error);
    }
    if (!canPublish()) {
      // A concurrent card refresh wins publication. Sample again once rather than
      // using either the discarded response or the card's cached reading.
      if (probe && retry && latest.get(account.id) !== request && !cancelled()
        && context().mounted && context().pool === pool && removalVersion(account.id) === version) {
        return read(account, invoke, cancelled, probe, false);
      }
      if (isLatest()) discarded(account, isLatest, false);
      return null;
    }
    const displayed = resolveAccount(account.id);
    if (displayed && displayed.credential_revision !== account.credential_revision
      && (!probe || !usage.credential_revision || usage.credential_revision !== account.credential_revision)) return null;
    resetOnSourceRecovery(observation, account, usage);
    if (usage.credential_revision && usage.credential_revision !== account.credential_revision) {
      discarded(account, canPublish, true);
      return null;
    }
    const reading = { usage, current: () => {
      const latestAccount = resolveAccount(account.id);
      return canPublish() && (
        latestAccount?.credential_revision === displayed?.credential_revision
        || latestAccount?.credential_revision === account.credential_revision
      );
    } };
    if (displayed && displayed.credential_revision !== account.credential_revision) {
      // A fresh native snapshot may be ahead of the auth-file watcher. It can be
      // checked for an automatic switch, but cannot update the previous card.
      return reading;
    }
    if (pool) observeAccountUsage(pool, account, usage, now(), probe === true);
    published(account, usage, canPublish);
    return reading;
  };
  return (account, invoke, cancelled, probe) => read(account, invoke, cancelled, probe, true);
}

function recoveryProbe(accounts: AccountInfo[], pool: AutoSwitchPool, now: number) {
  let probe: AccountInfo | undefined;
  let firstRetry = Infinity;
  for (const account of accounts) {
    const record = pool.get(account.id);
    if (record && matchesRecord(record, account) && record.retryAt <= now && record.retryAt < firstRetry) {
      probe = account;
      firstRetry = record.retryAt;
    }
  }
  return probe;
}

function sameSource(current: AutomaticSwitchSource | null, source: AutomaticSwitchSource): current is AutomaticSwitchSource {
  return current?.account.id === source.account.id && current.live_revision === source.live_revision;
}

export async function checkQuotaAutoSwitch({
  invoke, cancelled, active, switchAccount, pool, observation, readUsage, onAttempt,
  now = () => performance.now(), allowQuotaSwitch = true,
}: AutoSwitchDependencies): Promise<AutoSwitchResult> {
  const result = (message: string): AutoSwitchResult => ({ message, switched: false });
  const cancelledResult = () => result("Auto-switch check cancelled.");
  const readSource = () => invoke<AutomaticSwitchSource | null>("get_auto_switch_source");
  if (cancelled()) return cancelledResult();
  const source = await readSource();
  if (cancelled()) return cancelledResult();
  const chatgpt = source?.account.auth_mode !== "api_key" ? source : null;
  const sourceUsage = chatgpt ? await readUsage(chatgpt.account, invoke, cancelled, true) : null;
  if (cancelled()) return cancelledResult();
  const sourceStatus = chatgpt?.terminal_auth_failure ? "terminal"
    : accountUsageStatus(sourceUsage?.current() ? sourceUsage.usage : null);

  let confirmedRecoverable: SourceObservation | null = null;
  if (chatgpt && sourceStatus === "recoverable") {
    const current = observation.current;
    if (current?.liveRevision === chatgpt.live_revision
      && current.credentialRevision === chatgpt.account.credential_revision) {
      if (now() - current.firstAt >= AUTH_FAILURE_GRACE_MS) confirmedRecoverable = current;
    } else {
      observation.current = {
        accountId: chatgpt.account.id,
        credentialRevision: chatgpt.account.credential_revision,
        liveRevision: chatgpt.live_revision,
        firstAt: now(),
      };
    }
  } else {
    observation.current = null;
  }
  const authFailed = sourceStatus === "terminal" || confirmedRecoverable !== null;
  const shouldSwitch = !!chatgpt && (authFailed || (sourceStatus === "exhausted" && allowQuotaSwitch));
  const hasDueProbe = [...pool].some(([id, record]) =>
    id !== source?.account.id && record.retryAt <= now()
  );
  const listed = shouldSwitch || hasDueProbe;
  const accounts = listed ? await invoke<AccountInfo[]>("list_accounts") : [];
  if (cancelled()) return cancelledResult();
  if (listed) {
    const saved = new Set(accounts.map(account => account.id));
    for (const id of pool.keys()) {
      if (!saved.has(id)) pool.delete(id);
    }
  }
  const index = accounts.findIndex(account => account.id === source?.account.id);
  if (shouldSwitch && index < 0) return result("The active account changed. Checking again next minute.");
  const candidates = (index < 0 ? accounts : [...accounts.slice(index + 1), ...accounts.slice(0, index)])
    .filter(account => account.auth_mode !== "api_key");
  const probe = recoveryProbe(candidates, pool, now());

  if (!shouldSwitch || !chatgpt) {
    if (probe) {
      await readUsage(probe, invoke, cancelled, true);
      if (cancelled()) return cancelledResult();
    }
    if (!chatgpt) return result("Waiting for an active ChatGPT account.");
    if (sourceStatus === "available") return result("Monitoring quota. The active account still has capacity.");
    if (sourceStatus === "exhausted") return result("Quota exhausted. Waiting for the recent switch cooldown.");
    if (sourceStatus === "recoverable") return result("Sign-in may recover. Checking again in one minute.");
    if (sourceStatus === "uncertain") return result("Token renewal is unresolved. Waiting for Codex or a manual sign-in.");
    return result("Could not confirm the active account's quota. No switch made.");
  }

  const eligible = candidates.filter(account => {
    const record = pool.get(account.id);
    return !record || !matchesRecord(record, account);
  });
  if (probe && !eligible.some(account => account.id === probe.id)) eligible.push(probe);
  for (const target of eligible) {
    if (cancelled()) return cancelledResult();
    if (!target.credential_revision) continue;
    const reading = await readUsage(target, invoke, cancelled, true);
    if (cancelled()) return cancelledResult();
    if (!reading?.current() || accountUsageStatus(reading.usage) !== "available") continue;
    const selection: AutoSwitchSelection = {
      accountId: target.id,
      expectedActiveId: chatgpt.account.id,
      expectedSourceRevision: chatgpt.live_revision,
      expectedTargetRevision: target.credential_revision,
    };
    const requireConfirmedGrace = () => {
      if (confirmedRecoverable && observation.current !== confirmedRecoverable) {
        throw new Error("The active sign-in failure is no longer confirmed");
      }
    };
    const validateSource = async (isCancelled: () => boolean) => {
      requireConfirmedGrace();
      const current = await readSource();
      if (!sameSource(current, chatgpt)) throw new Error("The active login changed");
      const usage = current.terminal_auth_failure ? null : await readUsage(current.account, invoke, isCancelled, "validate");
      if (isCancelled()) throw new Error("Auto-switch was cancelled");
      if (!sameSource(await readSource(), chatgpt)) throw new Error("The active login changed");
      const recheck = current.terminal_auth_failure ? "terminal"
        : accountUsageStatus(usage?.current() ? usage.usage : null);
      requireConfirmedGrace();
      if (authFailed ? recheck !== "terminal" && !(confirmedRecoverable && recheck === "recoverable") : recheck !== "exhausted") {
        observation.current = null;
        throw new Error(authFailed ? "The active sign-in failure could not be confirmed" : "The active account's quota changed");
      }
      return usage;
    };
    try {
      await validateSource(cancelled);
    } catch (error) {
      return result(cancelled() ? "Auto-switch check cancelled." : `${error instanceof Error ? error.message : String(error)}. No switch made.`);
    }
    if (cancelled()) return cancelledResult();
    const processes = await invoke<CodexProcessInfo>("check_codex_processes");
    if (cancelled()) return cancelledResult();
    if (processes.blocked_reason) return result(processes.blocked_reason);
    const reopen = !processes.can_switch;
    if (reopen) {
      const desktop = await invoke<{ supported: boolean; desktop_count: number; active_count: number }>("get_codex_reopen_info");
      if (cancelled()) return cancelledResult();
      if (!desktop.supported || processes.count < 1 || desktop.active_count !== processes.count || desktop.desktop_count !== processes.count) {
        return result("Auto-switch paused. Running Codex processes cannot be reopened automatically.");
      }
    }

    let attempted = false;
    const validate = async () => {
      const stopped = () => !active();
      if (stopped()) throw new Error("Auto-switch was cancelled");
      // Check target usage first so source health and the native generations
      // are the last checks before the disruptive operation.
      const targetUsage = await readUsage(target, invoke, stopped, "validate");
      const requireTarget = () => {
        if (!targetUsage?.current() || accountUsageStatus(targetUsage.usage) !== "available") {
          throw new TargetUnavailable("The target account no longer has confirmed capacity");
        }
      };
      requireTarget();
      const sourceReading = await validateSource(stopped);
      await invoke("preflight_auto_switch", selection);
      const requireCurrent = () => {
        if (stopped()) throw new Error("Auto-switch was cancelled");
        requireConfirmedGrace();
        if (sourceReading && !sourceReading.current()) throw new Error("The active account's quota changed");
        requireTarget();
      };
      requireCurrent();
      return () => {
        requireCurrent();
        if (!attempted) onAttempt?.();
        attempted = true;
      };
    };
    try {
      const outcome = await switchAccount(target, selection, reopen, authFailed ? "auth" : "quota", validate);
      if (outcome.switched) observation.current = null;
      return outcome;
    } catch (error) {
      if (attempted || !(error instanceof TargetUnavailable)) throw error;
    }
  }
  return result(authFailed
    ? "The active account's sign-in is unavailable. No other account has confirmed capacity."
    : "No other account has confirmed available quota. Checking again next minute.");
}

export async function runAutomaticDesktopSwitch(options: {
  accountId: string;
  forceClose: boolean;
  autoResumeSessions: boolean;
  isAutoSwitchEnabled: () => boolean;
  validate: () => Promise<void | (() => void)>;
  invoke: Invoke;
  closeProcesses: (
    reopenDesktop: boolean,
    forceClose: boolean,
    requireAllDesktops: boolean,
  ) => Promise<{ processInfo: CodexProcessInfo | null; reopenToken: string | null; failedPids: number[] } | null>;
  switchAccount: () => Promise<SwitchOutcome>;
  onRecoveryStateChange: (state: RecoveryState) => void;
  showToast: (message: string, isError?: boolean) => void;
  formatError: (err: unknown) => string;
  createProgressChannel?: (onMessage: (progress: RecoveryProgress) => void) => Promise<unknown>;
}): Promise<AutoSwitchResult> {
  const { forceClose, autoResumeSessions, validate, invoke, closeProcesses, switchAccount,
    onRecoveryStateChange, showToast, formatError, createProgressChannel, isAutoSwitchEnabled } = options;
  let prepared = false;
  let closeStarted = false;
  let count = 0;
  let token: string | null = null;
  let activation: SwitchOutcome["status"] = "rejected";
  const requireEnabled = () => {
    if (!isAutoSwitchEnabled()) throw new Error("Auto-switch was turned off");
  };
  const reopen = async () => {
    const ticket = token;
    token = null;
    if (ticket) await invoke("reopen_closed_codex_desktop", desktopReopenArgs(ticket));
  };
  try {
    requireEnabled();
    if (autoResumeSessions) {
      prepared = true;
      count = await invoke<number>("prepare_codex_session_recovery");
    }
    requireEnabled();
    const beforeClose = await validate();
    requireEnabled();
    beforeClose?.();
    closeStarted = true;
    const closed = await closeProcesses(true, forceClose, true);
    token = closed?.reopenToken ?? null;
    if (!closed?.processInfo?.can_switch || closed.processInfo.blocked_reason || closed.failedPids.length > 0) {
      throw new Error(closed?.processInfo?.blocked_reason ?? "Could not verify that Codex closed");
    }
    if (!token) {
      throw new Error("No desktop reopen token was captured. Review Codex and open it manually if needed.");
    }

    const beforeSwitch = await validate();
    requireEnabled();
    beforeSwitch?.();
    activation = "pending";
    const outcome = await switchAccount();
    activation = outcome.status;
    if (outcome.status !== "committed") throw new Error(outcome.message);

    try {
      await reopen();
    } catch (error) {
      throw new Error(`Account switched, but Codex could not reopen. ${formatError(error)}`);
    }
    if (count > 0) {
      const current = await invoke<AutomaticSwitchSource | null>("get_auto_switch_source");
      if (current?.account.id !== options.accountId) {
        throw new Error("The active account changed; interrupted conversations were not resumed");
      }
    }
    showToast("Account switched. Codex desktop reopened.");
    await finishSessionRecovery({
      preparedCount: count,
      reopened: true,
      enabled: autoResumeSessions,
      hasAccountSwitch: true,
      invoke,
      onStateChange: onRecoveryStateChange,
      formatError,
      createProgressChannel,
    });
    return { switched: true, message: "Account switched. Codex desktop reopened." };
  } catch (error) {
    let message = formatError(error);
    if (activation === "pending") {
      message = `The credential update could not be confirmed. Review the login before reopening Codex. ${message}`;
    } else if (activation === "rejected" && token) {
      try {
        await reopen();
        message = `Automatic switch cancelled. Codex reopened. ${message}`;
      } catch (reopenError) {
        message = `Automatic switch cancelled and Codex could not reopen. ${message}. ${formatError(reopenError)}`;
      }
    }
    if (prepared) {
      try {
        await invoke("cancel_codex_session_recovery");
        prepared = false;
      } catch (cancelError) {
        message += ` Could not cancel session recovery: ${formatError(cancelError)}`;
      }
    }
    // Only advance to another candidate before closure and after cleanup.
    if (!closeStarted && !prepared && error instanceof TargetUnavailable) throw error;
    showToast(message, true);
    return { switched: activation === "committed", message };
  }
}
