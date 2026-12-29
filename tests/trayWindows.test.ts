import assert from "node:assert/strict";
import test from "node:test";
import { resetCountdown } from "../src/lib/usageTime.ts";
import { shownWindows } from "../src/lib/trayWindows.ts";
import type { UsageInfo } from "../src/types";

test("a monthly limit keeps its period in either position or as an explicit window", () => {
  const expected = [{ label: "Monthly", used: 12, resetAt: 123, isLongWindow: true }];
  for (const slot of ["primary", "secondary"]) {
    const usage = {
      [slot + "_used_percent"]: 12, [slot + "_window_minutes"]: 43200, [slot + "_resets_at"]: 123,
    } as unknown as UsageInfo;
    assert.deepEqual(shownWindows(usage), expected);
  }
  assert.deepEqual(shownWindows({
    windows: [{ id: "monthly", label: "Monthly", window_minutes: null, used_percent: 12, resets_at: 123 }],
  } as UsageInfo), expected);
});

test("a repeated monthly window supplies missing reset data without a second bar", () => {
  const usage = {
    primary_used_percent: 0, primary_window_minutes: 28 * 1440, primary_resets_at: null,
    windows: [{ id: "MONTHLY", label: "30d", used_percent: 0, resets_at: 123, window_minutes: null }],
  } as UsageInfo;
  assert.deepEqual(shownWindows(usage), [
    { label: "Monthly", used: 0, resetAt: 123, isLongWindow: true },
  ]);
  assert.deepEqual(shownWindows({ ...usage, primary_used_percent: NaN, windows: [] }), []);
  assert.deepEqual(shownWindows({ ...usage, error: "unavailable" }), []);
});

test("standard Claude windows are not repeated alongside model limits", () => {
  const result = shownWindows({
    primary_used_percent: 1, secondary_used_percent: 2,
    windows: [
      { id: "five_hour", label: "5h limit", used_percent: 1, window_minutes: 300 },
      { id: "seven_day", label: "7d limit", used_percent: 2, window_minutes: 10080 },
      { id: "seven_day_opus", label: "7d Opus", used_percent: 3, window_minutes: 10080 },
    ],
  } as UsageInfo);
  assert.deepEqual(result.map(row => row.label), ["Session", "Weekly", "7d Opus"]);
});

test("tray and account cards distinguish a due reset from a countdown", () => {
  const now = 100_000;
  assert.equal(resetCountdown(null, now), null);
  assert.equal(resetCountdown(now - 1, now), "Resets now");
  assert.equal(resetCountdown(now, now), "Resets now");
  assert.equal(resetCountdown(now + 59, now), "Resets in 59s");
  assert.equal(resetCountdown(now + 60, now), "Resets in 1m");
  assert.equal(resetCountdown(now + 3900, now), "Resets in 1h 5m");
  assert.equal(resetCountdown(now + 90000, now), "Resets in 1d 1h");
});
