import assert from "node:assert/strict";
import test from "node:test";
import { toggleAllMasks } from "../src/lib/providerMasks.ts";

test("masking all accounts of one provider leaves the other provider's alone", () => {
  const masked = toggleAllMasks(new Set(["antigravity-1", "claude-1"]), ["claude-1", "claude-2"]);
  assert.deepEqual([...masked].sort(), ["antigravity-1", "claude-1", "claude-2"]);
  assert.deepEqual([...toggleAllMasks(masked, ["claude-1", "claude-2"])], ["antigravity-1"]);
});
