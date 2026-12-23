import assert from "node:assert/strict";
import test from "node:test";
import { createUsageReader, keepValidUsage, nextUsageCheck } from "../src/lib/usageSchedule.ts";
import type { UsageInfo } from "../src/types/index.ts";

const MINUTE = 60_000;
const now = 1_800_000_000_000;

test("a quota is read every five minutes and right after its window resets", () => {
  const next = (resetsAt: number | null = null) =>
    (nextUsageCheck({ at: now, failures: 0, resetsAt }) - now) / 1000;
  assert.equal(next(), 300);
  assert.equal(next(now / 1000 + 3600), 300);
  assert.equal(next(now / 1000 + 120), 120);
  assert.equal(next(now / 1000 - 60), 300);
});

test("failed checks are repeated less and less often, up to half an hour", () => {
  const wait = (failures: number, resetsAt?: number) =>
    (nextUsageCheck({ at: now, failures, resetsAt }) - now) / MINUTE;
  assert.deepEqual([1, 2, 3, 4, 50].map((failures) => wait(failures)), [5, 10, 20, 30, 30]);
  // A known reset still gets its check
  assert.equal(wait(3, (now + MINUTE) / 1000), 1);
});

test("a failed automatic check hides only a reading that is no longer valid", () => {
  const reading = (resetsAt: number | null) =>
    ({ error: null, primary_resets_at: resetsAt }) as UsageInfo;
  const failed = { error: "Rate limited (429)" } as UsageInfo;
  const running = reading(now / 1000 + 60);
  assert.equal(keepValidUsage(running, failed, now), running);
  assert.equal(keepValidUsage(reading(now / 1000 - 60), failed, now), failed);
  assert.equal(keepValidUsage(reading(null), failed, now), failed);
  assert.equal(keepValidUsage(undefined, failed, now), failed);
  const fresh = reading(now / 1000 + 90);
  assert.equal(keepValidUsage(running, fresh, now), fresh);
});

test("one account is read by one request at a time", async () => {
  const answers: { resolve: (usage: UsageInfo) => void; reject: (err: Error) => void }[] = [];
  const reader = createUsageReader(
    () => new Promise((resolve, reject) => answers.push({ resolve, reject }))
  );
  const settle = () => new Promise((done) => setTimeout(done));
  const usage = (percent: number) =>
    ({ error: null, primary_used_percent: percent, primary_resets_at: null }) as UsageInfo;

  assert.equal(reader.isDue("a"), true);
  const first = reader.read("a", false);
  const shared = reader.read("a", false);
  const fresh = [reader.read("a", true), reader.read("a", true)];
  await settle();
  assert.equal(answers.length, 1);
  assert.equal(reader.isDue("a"), false);

  // A read that has to be newer waits for the old one, also when that one fails
  answers[0].reject(new Error("offline"));
  await assert.rejects(first);
  await assert.rejects(shared);
  await settle();
  assert.equal(answers.length, 2);
  answers[1].resolve(usage(7));
  assert.deepEqual((await Promise.all(fresh)).map((u) => u.primary_used_percent), [7, 7]);
  assert.equal(reader.isDue("a"), false);
  assert.equal(reader.last("a")?.primary_used_percent, 7);
  assert.equal(reader.last("b"), undefined);
});
