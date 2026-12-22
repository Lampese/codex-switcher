import assert from "node:assert/strict";
import test from "node:test";
import { claimTimedWarmup, getTimedWarmupLabel } from "../src/lib/autoWarmup.ts";

test("a timed warm-up fires once per minute, day and provider", () => {
  const data = new Map<string, string>();
  const storage = {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
  const claim = (provider: "claude" | "antigravity", now: Date) =>
    claimTimedWarmup(["09:00", "14:00"], provider, now, storage);

  assert.equal(claim("claude", new Date(2026, 0, 5, 8, 59)), false);
  assert.equal(claim("claude", new Date(2026, 0, 5, 9, 0, 1)), true);
  assert.equal(claim("claude", new Date(2026, 0, 5, 9, 0, 31)), false);
  assert.equal(claim("antigravity", new Date(2026, 0, 5, 9, 0, 31)), true);
  assert.equal(claim("claude", new Date(2026, 0, 5, 14, 0)), true);
  assert.equal(claim("claude", new Date(2026, 0, 6, 9, 0)), true);
});

test("the timer label shows the next time", () => {
  const now = new Date(2026, 0, 5, 9, 0);
  assert.equal(getTimedWarmupLabel(true, ["09:00", "14:00"], false, now), "Timed: 14:00");
  assert.equal(getTimedWarmupLabel(true, ["09:00"], false, now), "Timed: 09:00");
  assert.equal(getTimedWarmupLabel(false, ["09:00"], false, now), "Timed: off");
});
