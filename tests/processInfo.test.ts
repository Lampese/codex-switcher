import assert from "node:assert/strict";
import test from "node:test";
import { keepProcessInfo } from "../src/lib/processInfo.ts";

const snapshot = { count: 2, background_count: 1, can_switch: false, pids: [4, 9] };

test("an unchanged poll keeps the snapshot even with a new PID array", () => {
  assert.equal(keepProcessInfo(null, snapshot), snapshot);
  assert.equal(keepProcessInfo(snapshot, { ...snapshot, pids: [4, 9] }), snapshot);
});

test("changes in any process field reach the UI", () => {
  for (const change of [
    { count: 3 }, { background_count: 0 }, { can_switch: true },
    { pids: [4, 10] }, { pids: [9, 4] }, { pids: [4] },
  ]) {
    const next = { ...snapshot, ...change };
    assert.equal(keepProcessInfo(snapshot, next), next);
  }
});
