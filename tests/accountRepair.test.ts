import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");

test("active main and browser cards offer an explicit login repair action", () => {
  const app = read("../src/App.tsx");
  const card = read("../src/components/AccountCard.tsx");
  assert.match(app, /onSwitch=\{\(\) => handleSwitch\(activeAccount\.id\)\}/);
  assert.match(card, /onClick=\{onSwitch\}[\s\S]*Repair login/);
  assert.doesNotMatch(card, /<button\s+disabled\s+[\s\S]*?✓ Active/);
});

test("tray selection delegates active login repair to the switching command", () => {
  const tray = read("../src/TrayMenu.tsx");
  const handler = tray.slice(tray.indexOf("const handleSwitch ="), tray.indexOf("  return (", tray.indexOf("const handleSwitch =")));
  assert.match(handler, /await invokeBackend\("switch_account", \{ accountId: account\.id \}\)/);
  assert.doesNotMatch(handler, /if \(account\.is_active\)/);
});
