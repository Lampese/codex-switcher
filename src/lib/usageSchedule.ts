import type { UsageInfo } from "../types";

const INTERVAL_MS = 5 * 60_000;
const MAX_WAIT_MS = 30 * 60_000;

export interface UsageCheck {
  at: number;
  failures: number;
  resetsAt?: number | null;
}

/** When to read a quota again: every five minutes, less and less often while it
 * cannot be read, but always once the known 5h window resets. */
export function nextUsageCheck({ at, failures, resetsAt }: UsageCheck): number {
  const wait = Math.min(INTERVAL_MS * 2 ** Math.max(failures - 1, 0), MAX_WAIT_MS);
  const reset = (resetsAt ?? 0) * 1000;
  return reset > at ? Math.min(reset, at + wait) : at + wait;
}

/** What to show after an automatic check: a failed one does not hide a reading whose 5h window still runs. */
export function keepValidUsage(before: UsageInfo | undefined, after: UsageInfo, now: number): UsageInfo {
  const isValid = before && !before.error && (before.primary_resets_at ?? 0) * 1000 > now;
  return after.error && isValid ? before : after;
}

/** Reads each account's quota with one request at a time and knows when the next one is due. */
export function createUsageReader(request: (accountId: string) => Promise<UsageInfo>) {
  const running = new Map<string, Promise<UsageInfo>>();
  const checks = new Map<string, UsageCheck>();
  const answers = new Map<string, UsageInfo>();

  const start = (accountId: string) => {
    const record = (usage?: UsageInfo) => {
      const last = checks.get(accountId);
      const isRead = usage && !usage.error;
      checks.set(accountId, {
        at: Date.now(),
        failures: isRead ? 0 : (last?.failures ?? 0) + 1,
        resetsAt: isRead ? usage.primary_resets_at : last?.resetsAt,
      });
    };
    const reading = request(accountId)
      .then(
        (usage) => {
          record(usage);
          answers.set(accountId, keepValidUsage(answers.get(accountId), usage, Date.now()));
          return usage;
        },
        (err) => {
          record();
          throw err;
        }
      )
      .finally(() => running.delete(accountId));
    running.set(accountId, reading);
    return reading;
  };

  return {
    /** Shares a request that is under way, unless the answer has to be newer than this call. */
    async read(accountId: string, isFresh: boolean): Promise<UsageInfo> {
      if (isFresh) await running.get(accountId)?.catch(() => {});
      return running.get(accountId) ?? start(accountId);
    },
    /** The last answer, for a tab that is opened again before the next one is due. */
    last(accountId: string): UsageInfo | undefined {
      return answers.get(accountId);
    },
    /** An account that was never read is due at once. */
    isDue(accountId: string): boolean {
      const last = checks.get(accountId);
      return !running.has(accountId) && (!last || Date.now() >= nextUsageCheck(last));
    },
  };
}
