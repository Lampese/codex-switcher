import type { AntigravityQuota, AntigravityWarmup, UsageInfo } from "../types";

const OUTCOMES = {
  started: "5h window started",
  already_open: "already open",
  unconfirmed: "message sent, window not confirmed",
  skipped: "nothing sent",
  failed: "failed",
};

const READS_KEY = "codex-switcher-antigravity-reads-quota";
const TIMED_EMAIL_KEY = "codex-switcher-antigravity-timed-email";
const MINUTE_MS = 60_000;
/** Waits after a reading, and after one, two and more failures in a row. */
const WAIT_MINUTES = [5, 10, 20, 30];

/** Whether the quota may be read without a click. True once the user has read it. */
export function readsQuotaAlone(): boolean {
  try {
    return window.localStorage.getItem(READS_KEY) === "true";
  } catch {
    return false;
  }
}

export function allowQuotaReads(): void {
  try {
    window.localStorage.setItem(READS_KEY, "true");
  } catch {
    // Then it needs a click after each start of the app.
  }
}

/** Whom the timer warms up: the account that was shown when it was switched on. */
export function readTimedEmail(): string | null {
  try {
    return window.localStorage.getItem(TIMED_EMAIL_KEY);
  } catch {
    return null;
  }
}

export function writeTimedEmail(email: string): void {
  window.localStorage.setItem(TIMED_EMAIL_KEY, email);
}

/** Google does not say how often is fine, so an open tab reads every five minutes at most. */
export function isQuotaDue(last: { at: number; failures: number } | null, now: number): boolean {
  if (!last) return true;
  const wait = WAIT_MINUTES[Math.min(last.failures, WAIT_MINUTES.length - 1)];
  return now - last.at >= wait * MINUTE_MS;
}

/** One line for all groups of models, and whether one of them needs a look. */
export function describeAntigravityWarmup(
  { groups }: AntigravityWarmup,
  translate: (text: string) => string = (text) => text,
) {
  if (groups.length === 0) {
    return {
      message: translate("Antigravity: another account is signed in now. Nothing was sent. Press again to warm it up"),
      isProblem: true,
    };
  }
  const message = groups
    .map(({ group, outcome, detail }) => `${group}: ${translate(OUTCOMES[outcome])}${detail ? ` (${detail})` : ""}`)
    .join(". ");
  const isProblem = groups.some(({ outcome }) => outcome !== "started" && outcome !== "already_open");
  return { message: `Antigravity: ${message}`, isProblem };
}

/** The quota in the form that the usage bars take. */
export function antigravityUsage({ windows }: AntigravityQuota): UsageInfo {
  return {
    account_id: "antigravity",
    plan_type: null,
    primary_used_percent: null,
    primary_window_minutes: null,
    primary_resets_at: null,
    secondary_used_percent: null,
    secondary_window_minutes: null,
    secondary_resets_at: null,
    windows,
    has_credits: null,
    unlimited_credits: null,
    credits_balance: null,
    error: null,
  };
}
