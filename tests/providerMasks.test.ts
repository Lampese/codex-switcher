import assert from "node:assert/strict";
import test from "node:test";
import { toggleAllMasks } from "../src/lib/providerMasks.ts";
import { describeSides, describeSwitchTargets, isInUse } from "../src/lib/providerSides.ts";
import type { ProviderAccountInfo } from "../src/types/index.ts";

test("masking all accounts of one provider leaves the other provider's alone", () => {
  const masked = toggleAllMasks(new Set(["another-1", "claude-1"]), ["claude-1", "claude-2"]);
  assert.deepEqual([...masked].sort(), ["another-1", "claude-1", "claude-2"]);
  assert.deepEqual([...toggleAllMasks(masked, ["claude-1", "claude-2"])], ["another-1"]);
});

test("a switch names only the sides it changes", () => {
  const account = (sides: Partial<ProviderAccountInfo>) =>
    ({ is_active: false, ...sides }) as ProviderAccountInfo;
  const desktopActive = account({ desktop: "active", terminal: "saved" });
  assert.equal(describeSwitchTargets(desktopActive), "terminal");
  assert.equal(describeSides(desktopActive), "Desktop: active · Terminal: saved");
  assert.equal(isInUse(desktopActive), true);
  assert.equal(describeSwitchTargets(account({ desktop: "saved", terminal: "saved" })), "Desktop + terminal");
  assert.equal(describeSwitchTargets(account({ desktop: "missing" })), null);
  assert.equal(describeSides(account({})), null);
});
