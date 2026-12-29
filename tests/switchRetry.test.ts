import test from "node:test";
import assert from "node:assert/strict";
import { retryRenewedSwitch, switchNeedsLogin } from "../src/lib/switchRetry.ts";

const pending = { accountId: "renewed", sourceId: "original" };

test("only explicit expired switch failures request sign-in", () => {
  assert.ok(switchNeedsLogin(new Error("Sign-in expired: Token refresh failed: 401 Unauthorized")));
  for (const message of ["API error: 401", "Token refresh failed: 429", "timeout", "Cannot switch accounts while Codex is running"]) {
    assert.equal(switchNeedsLogin(message), false);
  }
});

test("re-login must match the target and Codex must still be closed", async () => {
  const neverSwitch = async () => assert.fail("unexpected retry");
  assert.equal(await retryRenewedSwitch(pending, "other", async () => ({ can_switch: true }), neverSwitch), false);
  for (const info of [null, { can_switch: false }]) {
    assert.equal(await retryRenewedSwitch(pending, pending.accountId, async () => info, neverSwitch), false);
  }
});

test("conditional retry runs once, even when it fails with another expiration", async () => {
  const calls: unknown[] = [];
  await assert.rejects(retryRenewedSwitch(pending, pending.accountId, async () => ({ can_switch: true }), async (...args) => {
    calls.push(args);
    throw Error("Sign-in expired: already revoked");
  }), /expired/);
  assert.deepEqual(calls, [["renewed", "original"]]);
});
