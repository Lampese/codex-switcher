import { clockOptions, type ClockFormat } from "./clockFormat.ts";
import { timeZoneOptions } from "./displayTimeZone.ts";
import type { AccountResetCredit, AccountResetCredits } from "../types";

interface ResetCreditDateTimeFormatOptions {
  compact?: boolean;
  clock?: ClockFormat;
  locale?: string;
  timeZone?: string;
}

function expiryTimestamp(credit: AccountResetCredit): number | null {
  if (!credit.expires_at) return null;
  const timestamp = new Date(credit.expires_at).getTime();
  return Number.isNaN(timestamp) ? null : timestamp;
}

export function getAvailableResetCredits(
  resetCredits: AccountResetCredits | null,
  now = Date.now(),
): AccountResetCredit[] {
  if (!resetCredits) return [];

  return resetCredits.credits
    .map((credit, index) => ({ credit, index, timestamp: expiryTimestamp(credit) }))
    .filter(({ credit, timestamp }) => {
      if (credit.status.toLowerCase() !== "available" || credit.redeem_started_at || credit.redeemed_at) return false;
      return timestamp === null || timestamp > now;
    })
    .sort((a, b) => {
      if (a.timestamp === null && b.timestamp === null) return a.index - b.index;
      if (a.timestamp === null) return 1;
      if (b.timestamp === null) return -1;
      return a.timestamp - b.timestamp || a.index - b.index;
    })
    .map(({ credit }) => credit);
}

/** Show a confirmed count even if individual credit expiry rows are omitted. */
export function getResetCreditsDisplayCount(
  resetCredits: AccountResetCredits | null,
  now = Date.now(),
): number {
  if (!resetCredits) return 0;
  // Claude's come one by one, and an old reading can outlive some of them.
  if (resetCredits.credits[0]?.reset_type === "claude") {
    return getAvailableResetCredits(resetCredits, now).length;
  }
  const reported = resetCredits.available_count;
  const count = Number.isFinite(reported) ? Math.max(0, Math.floor(reported)) : 0;
  return count;
}

export function getResetCreditDetails(resetCredits: AccountResetCredits | null, now = Date.now()) {
  const count = getResetCreditsDisplayCount(resetCredits, now);
  const available = count ? getAvailableResetCredits(resetCredits, now).slice(0, count) : [];
  // A cached summary can outlive the credit that supplied its date. Only use
  // the aggregate expiry when no individual rows were provided.
  const summary = !resetCredits?.credits.length && resetCredits?.next_expires_at;
  const nextExpiry = available[0]?.expires_at ??
    (count && summary && Date.parse(summary) > now ? summary : null);
  return { count, available, nextExpiry };
}

// Account cards mount together, but OAuth refresh is serialized by the backend.
// Queue their independent credit checks instead of causing lock contention.
let resetCreditsQueue: Promise<void> = Promise.resolve();

export function queueResetCreditsCheck<T>(request: () => Promise<T>): Promise<T> {
  // The backend bounds the GET duration. Never retry OAuth error strings that
  // are not emitted by upstream, and let a failed check release the queue.
  const next = resetCreditsQueue.then(request);
  resetCreditsQueue = next.then(
    () => undefined,
    () => undefined,
  );
  return next;
}

export function formatResetCreditDateTime(
  expiresAt: string | null,
  options: ResetCreditDateTimeFormatOptions = {},
): string {
  if (!expiresAt) return "No expiry";

  const expiry = new Date(expiresAt);
  if (Number.isNaN(expiry.getTime())) return "Expiry unavailable";

  return new Intl.DateTimeFormat(options.locale, {
    month: "short",
    day: "numeric",
    ...(options.compact ? {} : { year: "numeric" }),
    ...clockOptions(options.clock),
    ...(options.timeZone ? { timeZone: options.timeZone } : timeZoneOptions()),
  }).format(expiry);
}
