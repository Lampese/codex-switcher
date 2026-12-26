import assert from "node:assert/strict";
import test from "node:test";
import {
  firstLaunch, needsWelcome, pendingMask, rememberPendingMask, rememberWelcome, WELCOME_KEY,
} from "../src/lib/onboarding.ts";
import { THEME_STORAGE_KEY } from "../src/lib/theme.ts";

test("welcome is for new profiles only, including upgrades from before onboarding", () => {
  const values = new Map<string, string>();
  const storage = { getItem: (key: string) => values.get(key) ?? null };
  assert.equal(needsWelcome(storage, THEME_STORAGE_KEY), true);
  values.set(THEME_STORAGE_KEY, "dark");
  assert.equal(needsWelcome(storage, THEME_STORAGE_KEY), false);
  values.clear();
  values.set(WELCOME_KEY, "true");
  assert.equal(needsWelcome(storage, THEME_STORAGE_KEY), false);
});

test("showing welcome once and deferring privacy do not alter other settings", t => {
  const values = new Map<string, string>([["unrelated", "keep"]]);
  const localStorage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  };
  Object.defineProperty(globalThis, "window", { value: { localStorage }, configurable: true });
  t.after(() => { Reflect.deleteProperty(globalThis, "window"); });
  assert.equal(firstLaunch(THEME_STORAGE_KEY), true);
  rememberWelcome();
  assert.equal(firstLaunch(THEME_STORAGE_KEY), false);
  for (const provider of ["codex", "claude", "antigravity"] as const) {
    rememberPendingMask(provider);
    assert.equal(pendingMask(), provider);
    rememberPendingMask(null);
    assert.equal(pendingMask(), null);
  }
  assert.equal(values.get("unrelated"), "keep");
});

test("unavailable storage does not force the user to repeat setup", () => {
  assert.equal(firstLaunch(THEME_STORAGE_KEY), false);
  assert.equal(pendingMask(), null);
  assert.doesNotThrow(rememberWelcome);
});
