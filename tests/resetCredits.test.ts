import assert from "node:assert/strict";
import test from "node:test";
import {
  formatResetCreditDateTime,
  getAvailableResetCredits,
  getResetCreditDetails,
  getResetCreditsDisplayCount,
  queueResetCreditsCheck,
} from "../src/lib/resetCredits.ts";
import type { AccountResetCredit, AccountResetCredits } from "../src/types/index.ts";

function credit(
  id: string,
  status: string,
  expiresAt: string | null,
): AccountResetCredit {
  return {
    id,
    reset_type: "codex_rate_limits",
    status,
    granted_at: null,
    expires_at: expiresAt,
    redeem_started_at: null,
    redeemed_at: null,
    title: null,
    description: null,
  };
}

test("available reset credits exclude redeemed and expired rows and sort by expiry", () => {
  const resetCredits: AccountResetCredits = {
    available_count: 4,
    next_expires_at: "2026-07-28T08:30:00Z",
    credits: [
      credit("no-expiry", "available", null),
      credit("later", "available", "2026-07-30T08:30:00Z"),
      credit("redeemed", "redeemed", "2026-07-28T08:30:00Z"),
      credit("expired", "available", "2026-07-26T08:30:00Z"),
      credit("earlier", "available", "2026-07-28T08:30:00Z"),
    ],
  };

  const available = getAvailableResetCredits(
    resetCredits,
    new Date("2026-07-27T08:30:00Z").getTime(),
  );

  assert.deepEqual(available.map(({ id }) => id), ["earlier", "later", "no-expiry"]);
});

test("reset expiry includes both date and local time", () => {
  assert.equal(
    formatResetCreditDateTime("2026-07-28T08:30:00Z", {
      locale: "en-US",
      timeZone: "UTC",
    }),
    "Jul 28, 2026, 8:30 AM",
  );
  assert.equal(
    formatResetCreditDateTime("2026-07-28T08:30:00Z", {
      compact: true,
      locale: "en-US",
      timeZone: "UTC",
    }),
    "Jul 28, 8:30 AM",
  );
});

test("missing and malformed expiry values remain visible", () => {
  assert.equal(formatResetCreditDateTime(null), "No expiry");
  assert.equal(formatResetCreditDateTime("not-a-date"), "Expiry unavailable");
});

test("shows reset count even if API omits expiry rows", () => {
  const resets: AccountResetCredits = {
    available_count: 2,
    next_expires_at: "2026-12-01T00:00:00Z",
    credits: [],
  };
  assert.equal(getAvailableResetCredits(resets).length, 0);
  assert.equal(getResetCreditsDisplayCount(resets), 2);
});

test("keeps reported count without double counting known resets", () => {
  const now = new Date("2026-11-03T10:00:00Z").getTime();
  const resets: AccountResetCredits = {
    available_count: 2,
    next_expires_at: null,
    credits: [credit("known", "available", "2026-12-01T10:00:00Z")],
  };
  assert.equal(getResetCreditsDisplayCount(resets, now), 2);
  assert.equal(getResetCreditsDisplayCount({ ...resets, available_count: 0 }, now), 0);
  assert.equal(getResetCreditsDisplayCount(null, now), 0);
});

test("credit details hide stale, in-progress and unconfirmed rows while preserving the reported count", () => {
  const now = Date.parse("2026-06-01T00:00:00Z");
  const future = "2026-07-01T00:00:00Z";
  const expired = "2026-05-31T23:59:59Z";
  const row = credit("available", "available", future);
  const summary = { available_count: 1, next_expires_at: future, credits: [] };
  assert.equal(getResetCreditDetails(summary, now).nextExpiry, future);
  assert.equal(getResetCreditDetails({ ...summary, next_expires_at: expired }, now).nextExpiry, null);
  const stale = [
    credit("past", "available", expired),
    { ...row, id: "pending", redeem_started_at: expired },
    { ...row, id: "consumed", redeemed_at: expired },
  ];
  assert.deepEqual(getResetCreditDetails({ ...summary, credits: stale }, now),
    { count: 1, available: [], nextExpiry: null });
  assert.deepEqual(getResetCreditDetails({ ...summary, available_count: 0, credits: [row] }, now),
    { count: 0, available: [], nextExpiry: null });
});

test("drops a Claude reset that ends between two readings", () => {
  const claude = (id: string, expiresAt: string | null) => ({
    ...credit(id, "available", expiresAt),
    reset_type: "claude",
  });
  const resets: AccountResetCredits = {
    available_count: 2,
    next_expires_at: null,
    credits: [claude("a-1", "2026-12-26T00:00:00Z"), claude("b-1", "2027-01-10T00:00:00Z")],
  };
  const countAt = (at: string) => getResetCreditsDisplayCount(resets, Date.parse(at));
  assert.equal(countAt("2026-12-25T00:00:00Z"), 2);
  assert.equal(countAt("2026-12-27T00:00:00Z"), 1);
  assert.equal(countAt("2027-01-11T00:00:00Z"), 0);
});

test("queues reset checks across accounts, including after a failure", async () => {
  const started: string[] = [];
  let releaseFirst: (() => void) | undefined;
  const gate = new Promise<void>((resolve) => { releaseFirst = resolve; });
  const first = queueResetCreditsCheck(async () => {
    started.push("first");
    await gate;
    throw new Error("service unavailable");
  });
  const second = queueResetCreditsCheck(async () => {
    started.push("second");
    return "ok";
  });
  await Promise.resolve();
  assert.deepEqual(started, ["first"]);
  releaseFirst?.();
  await assert.rejects(first, /service unavailable/);
  assert.equal(await second, "ok");
  assert.deepEqual(started, ["first", "second"]);
});

test("failed upstream checks are never retried implicitly", async () => {
  let calls = 0;
  await assert.rejects(queueResetCreditsCheck(async () => {
    calls++;
    throw new Error("401 Unauthorized");
  }), /401/);
  assert.equal(calls, 1);
});

test("explicit clock preferences override the locale without changing the date", () => {
  const midnight = "2026-07-28T00:05:00Z";
  const options = { locale: "en-US", timeZone: "UTC", compact: true };
  assert.equal(formatResetCreditDateTime(midnight, { ...options, clock: "h23" }), "Jul 28, 00:05");
  assert.equal(formatResetCreditDateTime(midnight, { ...options, clock: "h12" }), "Jul 28, 12:05 AM");
  assert.match(formatResetCreditDateTime("2026-07-28T13:05:00Z", {
    ...options, locale: "en-GB", clock: "h12",
  }), /1:05 pm/i);
});

test("changing the UI language preserves the device's date and time conventions", () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "document");
  const expiry = "2026-07-28T13:05:00Z";
  const expected = new Intl.DateTimeFormat(undefined, {
    month: "short", day: "numeric", year: "numeric", hour: "numeric", minute: "2-digit", timeZone: "UTC",
  }).format(new Date(expiry));
  try {
    for (const lang of ["en", "zh-CN"]) {
      Object.defineProperty(globalThis, "document", {
        configurable: true, value: { documentElement: { lang } },
      });
      assert.equal(formatResetCreditDateTime(expiry, { timeZone: "UTC" }), expected);
    }
  } finally {
    if (original) Object.defineProperty(globalThis, "document", original);
    else Reflect.deleteProperty(globalThis, "document");
  }
});
