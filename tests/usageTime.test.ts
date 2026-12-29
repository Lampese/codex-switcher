import assert from "node:assert/strict";
import test from "node:test";
import { resetCountdown } from "../src/lib/usageTime.ts";

test("reset captions omit zero-valued units without losing the next whole unit", () => {
  const now = 100_000;
  assert.equal(resetCountdown(now + 3600, now), "Resets in 1h");
  assert.equal(resetCountdown(now + 3660, now), "Resets in 1h 1m");
  assert.equal(resetCountdown(now + 14 * 86_400 + 59, now), "Resets in 14d");
  assert.equal(resetCountdown(now + 14 * 86_400 + 3600, now), "Resets in 14d 1h");
});
