import assert from "node:assert/strict";
import test from "node:test";
import { hasTrayAppChoice, toggleTrayApp, type TrayTitle } from "../src/lib/trayTitle.ts";

test("the last remaining app can always be shown again", () => {
  const all: TrayTitle = { limits: "auto", follows_tab: false, hides_tab_name: false, hidden_apps: [] };
  assert.equal(hasTrayAppChoice(all, ["codex", "claude"]), true);
  assert.equal(hasTrayAppChoice(all, ["codex"]), false);

  // Only Claude was chosen, then its last account was removed
  const onlyClaude = { ...all, hidden_apps: toggleTrayApp([], "codex") };
  assert.equal(hasTrayAppChoice(onlyClaude, ["codex"]), true);
  assert.deepEqual(toggleTrayApp(onlyClaude.hidden_apps, "codex"), []);
  assert.equal(hasTrayAppChoice({ ...all, follows_tab: true }, ["codex"]), true);
});
