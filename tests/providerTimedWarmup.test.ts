import assert from "node:assert/strict";
import test from "node:test";
import { claimTimedWarmup, nextWarmupTime } from "../src/lib/autoWarmup.ts";

test("a timed warm-up fires once per time and day", () => {
  const data = new Map<string, string>();
  const storage = {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
  const claim = (provider: "claude", now: Date) =>
    claimTimedWarmup(["09:00", "14:00"], provider, now, storage);

  assert.equal(claim("claude", new Date(2026, 0, 5, 8, 59)), false);
  assert.equal(claim("claude", new Date(2026, 0, 5, 9, 0, 1)), true);
  assert.equal(claim("claude", new Date(2026, 0, 5, 9, 0, 31)), false);
  assert.equal(claim("claude", new Date(2026, 0, 5, 14, 0)), true);
  // The clock was set back, so 09:00 comes a second time
  assert.equal(claim("claude", new Date(2026, 0, 5, 9, 0)), false);
  assert.equal(claim("claude", new Date(2026, 0, 6, 9, 0)), true);
});

test("the timer label shows the next time", () => {
  const now = new Date(2026, 0, 5, 9, 0);
  assert.equal(nextWarmupTime(["09:00", "14:00"], now), "14:00");
  assert.equal(nextWarmupTime(["09:00"], now), "09:00");
  assert.equal(nextWarmupTime([], now), undefined);
});

test("the Web timer follows the host clock, including midnight", () => {
  const times = ["00:00", "09:00", "22:30"];
  assert.equal(nextWarmupTime(times, "21:59"), "22:30");
  assert.equal(nextWarmupTime(times, "23:59"), "00:00");
  assert.equal(nextWarmupTime(times, "00:00"), "09:00");
});
