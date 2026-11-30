import type { AccountInfo, CodexProcessInfo, UsageInfo } from "../types";
import { finishForceClose } from "./desktopReopen.ts";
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

type AccountStatus = ReturnType<typeof quotaState> | "terminal" | "recoverable" | "usage-unavailable";
type SwitchReason = "quota" | "auth";
type ExcludedAccount =
  | { status: "terminal"; lastUsedAt: AccountInfo["last_used_at"] }
  | { status: "retry"; delay: number; retryAt: number };

export type AutoSwitchPool = Map<string, ExcludedAccount>;

const FIRST_RECOVERY_DELAY_MS = 2 * AUTO_SWITCH_INTERVAL_MS;
const MAX_RECOVERY_DELAY_MS = 10 * AUTO_SWITCH_INTERVAL_MS;

interface AutoSwitchDependencies {
  invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  cancelled: () => boolean;
  switchAccount: (target: AccountInfo, sourceId: string, reopen: boolean, reason: SwitchReason) => Promise<void>;
  pool?: AutoSwitchPool;
  now?: () => number;
  allowQuotaSwitch?: boolean;
}

function accountUsageStatus(usage: UsageInfo): AccountStatus {
  return usage.error ? usageAuthFailure(usage.error) ?? "usage-unavailable" : quotaState(usage);
}

async function readAccountStatus(invoke: AutoSwitchDependencies["invoke"], accountId: string): Promise<AccountStatus> {
  try {
    return accountUsageStatus(await invoke<UsageInfo>("get_usage", { accountId }));
  } catch (error) {
    const message = error instanceof Error ? error.message : typeof error === "string" ? error : null;
    return usageAuthFailure(message) ?? "usage-unavailable";
  }
}

function recordAccountStatus(pool: AutoSwitchPool, account: AccountInfo, status: AccountStatus, now: number) {
  const previous = pool.get(account.id);
  if (status === "terminal") {
    pool.set(account.id, { status, lastUsedAt: account.last_used_at });
  } else if (status === "recoverable" || status === "usage-unavailable") {
    if (previous?.status === "terminal" && previous.lastUsedAt === account.last_used_at) return;
    const delay = previous?.status === "retry"
      ? Math.min(previous.delay * 2, MAX_RECOVERY_DELAY_MS)
      : FIRST_RECOVERY_DELAY_MS;
    pool.set(account.id, { status: "retry", delay, retryAt: now + delay });
  } else {
    pool.delete(account.id);
  }
}

function inAutomaticPool(pool: AutoSwitchPool, account: AccountInfo) {
  const record = pool.get(account.id);
  return !record || (record.status === "terminal" && account.last_used_at !== record.lastUsedAt);
}

export function automaticUsageAccounts<T extends AccountInfo>(accounts: T[], pool?: AutoSwitchPool): T[] {
  return pool ? accounts.filter(account => account.is_active || inAutomaticPool(pool, account)) : accounts;
}

export function observeAccountUsage(pool: AutoSwitchPool, account: AccountInfo, usage: UsageInfo, now: number) {
  if (account.auth_mode === "api_key") return;
  const status = accountUsageStatus(usage);
  // The failover check owns the retry schedule. Card results can exclude a
  // newly failed account, or return it to the pool after a successful read.
  const observingExistingRetry = pool.get(account.id)?.status === "retry";
  if (observingExistingRetry && (status === "recoverable" || status === "usage-unavailable")) return;
  recordAccountStatus(pool, account, status, now);
}

function recoveryProbe(accounts: AccountInfo[], pool: AutoSwitchPool, now: number) {
  let probe: AccountInfo | undefined;
  let earliestRetry = Infinity;
  for (const account of accounts) {
    const record = pool.get(account.id);
    if (record?.status === "retry" && record.retryAt <= now && record.retryAt < earliestRetry) {
      probe = account;
      earliestRetry = record.retryAt;
    }
  }
  return probe;
}

export async function checkQuotaAutoSwitch({
  invoke,
  cancelled,
  switchAccount,
  pool = new Map(),
  now = Date.now,
  allowQuotaSwitch = true,
}: AutoSwitchDependencies): Promise<{ message: string; switched: boolean }> {
  const result = (message: string, switched = false) => ({ message, switched });
  const cancelledResult = () => result("Auto-switch check cancelled.");
  if (cancelled()) return cancelledResult();
  const active = await invoke<AccountInfo | null>("get_active_account_info");
  if (!active || active.auth_mode === "api_key") return result("Waiting for an active ChatGPT account.");
  if (cancelled()) return cancelledResult();

  const sourceStatus = await readAccountStatus(invoke, active.id);
  if (cancelled()) return cancelledResult();
  recordAccountStatus(pool, active, sourceStatus, now());
  const authFailed = sourceStatus === "terminal" || sourceStatus === "recoverable";
  const shouldSwitch = authFailed || (sourceStatus === "exhausted" && allowQuotaSwitch);
  const hasDueProbe = [...pool].some(([id, record]) =>
    id !== active.id && record.status === "retry" && record.retryAt <= now()
  );
  let accounts: AccountInfo[];
  if (shouldSwitch || hasDueProbe) {
    accounts = await invoke<AccountInfo[]>("list_accounts");
  } else {
    accounts = [];
  }
  if (cancelled()) return cancelledResult();

  const index = accounts.findIndex((account) => account.id === active.id);
  if (shouldSwitch && index < 0) return result("The active account changed. Checking again next minute.");
  const candidates = (index < 0 ? accounts : [...accounts.slice(index + 1), ...accounts.slice(0, index)])
    .filter((account) => account.auth_mode !== "api_key");
  const probe = recoveryProbe(candidates, pool, now());

  if (!shouldSwitch) {
    if (probe) {
      const status = await readAccountStatus(invoke, probe.id);
      if (cancelled()) return cancelledResult();
      recordAccountStatus(pool, probe, status, now());
    }
    if (sourceStatus === "available") return result("Monitoring quota. The active account still has capacity.");
    if (sourceStatus === "exhausted") return result("Quota exhausted. Waiting for the recent switch cooldown.");
    return result("Could not confirm the active account's quota. No switch made.");
  }

  const eligible = candidates.filter((account) => inAutomaticPool(pool, account));
  // Check accounts already in the pool first. Try at most one due recovery
  // probe if none of them can take over.
  if (probe) eligible.push(probe);
  for (const candidate of eligible) {
    if (cancelled()) return cancelledResult();
    const status = await readAccountStatus(invoke, candidate.id);
    if (cancelled()) return cancelledResult();
    recordAccountStatus(pool, candidate, status, now());
    if (status !== "available") continue;

    // A candidate request can take several seconds. Recheck the source
    // identity and the original reason for switching before touching Codex.
    const current = await invoke<AccountInfo | null>("get_active_account_info");
    if (current?.id !== active.id) return result("The active account changed. No automatic switch made.");
    if (cancelled()) return cancelledResult();
    const recheck = await readAccountStatus(invoke, active.id);
    if (cancelled()) return cancelledResult();
    if (recheck !== sourceStatus) recordAccountStatus(pool, active, recheck, now());
    if (authFailed ? recheck !== "terminal" && recheck !== "recoverable" : recheck !== "exhausted") {
      return result(authFailed
        ? "The active account's sign-in failure could not be confirmed. No switch made."
        : "The active account's quota changed. No switch needed.");
    }
    const processes = await invoke<CodexProcessInfo>("check_codex_processes");
    if (cancelled()) return cancelledResult();
    let reopen = !processes.can_switch;
    if (reopen) {
      const desktop = await invoke<{ supported: boolean; desktop_count: number; active_count?: number }>("get_codex_reopen_info");
      if (desktop.active_count === 0) {
        reopen = false;
      } else {
        const activeRoots = desktop.active_count ?? processes.count;
        if (
          !desktop.supported ||
          desktop.desktop_count < 1 ||
          typeof activeRoots !== "number" ||
          desktop.desktop_count !== activeRoots
        ) {
          return result("Auto-switch paused: running Codex processes cannot be reopened automatically.");
        }
      }
    }
    if (cancelled()) return cancelledResult();
    await switchAccount(candidate, active.id, reopen, authFailed ? "auth" : "quota");
    return result(authFailed
      ? "Switched accounts because the previous sign-in is unavailable."
      : "Account switched automatically. Quota switching resumes in five minutes.", true);
  }
  return result(authFailed
    ? "The active account's sign-in is unavailable. No other account has confirmed capacity."
    : "No other account has confirmed available quota. Checking again next minute.");
}

export async function runAutomaticDesktopSwitch(options: {
  accountId: string;
  sourceId: string;
  forceClose: boolean;
  autoResumeSessions: boolean;
  isAutoSwitchEnabled: () => boolean;
  invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  closeProcesses: (
    reopenDesktop: boolean,
    forceClose: boolean,
    requireAllDesktops: boolean,
  ) => Promise<{ processInfo: CodexProcessInfo | null; reopenToken: string | null } | null>;
  switchAccount: (accountId: string, sourceId: string) => Promise<void>;
  onRecoveryStateChange: (state: RecoveryState) => void;
  showToast: (message: string, isError?: boolean) => void;
  formatError: (err: unknown) => string;
  createProgressChannel?: (onMessage: (progress: RecoveryProgress) => void) => Promise<unknown>;
}): Promise<void> {
  const {
    accountId,
    sourceId,
    forceClose,
    autoResumeSessions,
    isAutoSwitchEnabled,
    invoke,
    closeProcesses,
    switchAccount,
    onRecoveryStateChange,
    showToast,
    formatError,
    createProgressChannel,
  } = options;
  let preparedRecoveryCount = 0;
  let reopened = false;
  try {
    const current = await invoke<AccountInfo | null>("get_active_account_info");
    if (current?.id !== sourceId) throw new Error("The active account changed before closing Codex");
    if (!isAutoSwitchEnabled()) throw new Error("Auto-switch was turned off before closing Codex");
    if (autoResumeSessions) {
      preparedRecoveryCount = await invoke<number>("prepare_codex_session_recovery");
    }
    const result = await closeProcesses(true, forceClose, true);
    if (!result?.processInfo?.can_switch) {
      throw new Error("Could not close Codex; no account switch was made");
    }
    if (!result.reopenToken) {
      throw new Error("Codex closed, but no desktop reopen token was captured; no account switch was made");
    }
    await finishForceClose(
      { canSwitch: true, reopenToken: result.reopenToken },
      async () => {
        const activeBeforeSwitch = await invoke<AccountInfo | null>("get_active_account_info");
        if (activeBeforeSwitch?.id !== sourceId) throw new Error("The active account changed before switching");
        await switchAccount(accountId, sourceId);
        showToast(`Switched account after ${forceClose ? "force closing" : "closing"} Codex.`);
      },
      async (token) => {
        try {
          await invoke("reopen_closed_codex_desktop", { token });
          reopened = true;
          showToast("Account switched. Codex desktop reopened.");
        } catch (err) {
          showToast(`Codex closed and account switched, but reopening failed: ${formatError(err)}`, true);
        }
      },
    );
    const recoveryCount = preparedRecoveryCount;
    preparedRecoveryCount = 0;
    await finishSessionRecovery({
      preparedCount: recoveryCount,
      reopened,
      enabled: autoResumeSessions,
      hasAccountSwitch: true,
      invoke,
      onStateChange: onRecoveryStateChange,
      formatError,
      createProgressChannel,
    });
    if (!reopened) throw new Error("Account switched, but Codex did not reopen; open Codex manually");
  } catch (err) {
    if (preparedRecoveryCount > 0) {
      await invoke("cancel_codex_session_recovery").catch(() => undefined);
    }
    showToast(`Switch failed after closing Codex: ${formatError(err)}`, true);
    throw err;
  }
}
