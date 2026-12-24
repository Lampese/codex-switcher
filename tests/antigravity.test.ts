import assert from "node:assert/strict";
import test from "node:test";
import { describeAntigravityWarmup, isQuotaDue } from "../src/lib/antigravity.ts";

test("a warm-up names every group and only claims what happened", () => {
  const quota = { email: null, read_at: 0, windows: [] };
  const opened = { group: "Gemini", outcome: "started", detail: null } as const;
  const skipped = { group: "Claude & GPT", outcome: "skipped", detail: "no weekly quota is left" } as const;

  assert.match(describeAntigravityWarmup({ quota, groups: [] }).message, /Nothing was sent/);
  assert.deepEqual(describeAntigravityWarmup({ quota, groups: [opened] }), {
    message: "Antigravity: Gemini: 5h window started",
    isProblem: false,
  });
  assert.deepEqual(describeAntigravityWarmup({ quota, groups: [opened, skipped] }), {
    message: "Antigravity: Gemini: 5h window started. Claude & GPT: nothing sent (no weekly quota is left)",
    isProblem: true,
  });
});

test("an open tab reads the quota every five minutes, and less often after failures", () => {
  const minute = 60_000;
  assert.equal(isQuotaDue(null, 0), true);
  assert.equal(isQuotaDue({ at: 0, failures: 0 }, 5 * minute - 1), false);
  assert.equal(isQuotaDue({ at: 0, failures: 0 }, 5 * minute), true);
  assert.equal(isQuotaDue({ at: 0, failures: 1 }, 5 * minute), false);
  assert.equal(isQuotaDue({ at: 0, failures: 9 }, 30 * minute), true);
});
