import assert from "node:assert/strict";
import test from "node:test";
import { describeSides, describeSwitch, findActive, isTerminalSwitch, needsSignIn } from "../src/lib/providerSides.ts";
import type { ProviderAccountInfo, SignInState } from "../src/types";

function account(
  id: string,
  desktop?: SignInState,
  terminal?: SignInState,
  is_active = false
): ProviderAccountInfo {
  return {
    id,
    provider: "claude",
    name: id,
    email: null,
    plan_type: null,
    is_active,
    created_at: "",
    last_used_at: null,
    desktop,
    terminal,
  };
}

test("the desktop app's account is the active one, also when the terminal is on another", () => {
  const terminal = account("terminal", "saved", "active");
  const desktop = account("desktop", "active", undefined, true);
  assert.equal(findActive([terminal, desktop]), desktop);
  assert.equal(findActive([account("other", "saved"), terminal]), terminal);
  assert.equal(findActive([account("other", "saved")]), undefined);
});

test("the switch button names the terminal only when the desktop app stays", () => {
  assert.equal(describeSwitch(account("a", "saved", "saved")), "Switch");
  assert.equal(describeSwitch(account("a", "active", "saved")), "Switch terminal");
  assert.equal(describeSwitch(account("a", undefined, "saved")), "Switch");
  // Without a desktop app there is nothing to close either
  assert.equal(isTerminalSwitch(account("a", undefined, "saved")), true);
  assert.equal(isTerminalSwitch(account("a", "saved", "saved")), false);
  assert.equal(isTerminalSwitch(account("a")), false);
  assert.equal(describeSides(account("a", "active", "saved")), "Desktop: active · Terminal: saved");
  assert.equal(describeSides(account("a")), null);
});

test("a sign-in is needed only when there is nothing to switch", () => {
  assert.equal(needsSignIn(account("a", "missing")), true);
  assert.equal(needsSignIn(account("a", "missing", "saved")), false);
  assert.equal(needsSignIn(account("a", "missing", "active", true)), false);
  // No sign-in is left on either side
  assert.equal(needsSignIn(account("a")), true);
  assert.equal(needsSignIn(account("a", undefined, "saved")), false);
  assert.equal(needsSignIn(account("a", "unknown")), false);
});
