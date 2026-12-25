import assert from "node:assert/strict";
import test from "node:test";
import { createPreferenceWriter } from "../src/i18n/preferenceWriter.ts";
import type { Preference } from "../src/i18n/locale.ts";

function deferred() {
  let resolve!: () => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<void>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

test("switches immediately and saves rapid selections in order", async () => {
  const applied: Preference[] = [];
  const saved: Preference[] = [];
  const first = deferred();
  const second = deferred();
  const writer = createPreferenceWriter(value => applied.push(value), value => {
    saved.push(value);
    return value === "es" ? first.promise : second.promise;
  });
  writer.receive("zh-CN");
  const a = writer.set("es");
  const b = writer.set("fr");
  assert.deepEqual(applied, ["zh-CN", "es", "fr"]);
  await Promise.resolve();
  assert.deepEqual(saved, ["es"]);
  writer.receive("es");
  assert.equal(applied.at(-1), "fr");
  first.resolve();
  await a;
  await Promise.resolve();
  assert.deepEqual(saved, ["es", "fr"]);
  second.resolve();
  await b;
  writer.receive("de");
  assert.equal(applied.at(-1), "de");
});

test("failed latest save restores the last successful preference", async () => {
  const applied: Preference[] = [];
  const writer = createPreferenceWriter(value => applied.push(value), async value => {
    if (value === "fr") throw new Error("write failed");
  });
  writer.receive("zh-CN");
  const first = writer.set("es");
  const last = writer.set("fr");
  await first;
  await assert.rejects(last, /write failed/);
  assert.deepEqual(applied, ["zh-CN", "es", "fr", "es"]);
});

test("an older failed save does not undo a newer selection", async () => {
  const applied: Preference[] = [];
  const writer = createPreferenceWriter(value => applied.push(value), async value => {
    if (value === "es") throw new Error("write failed");
  });
  const first = writer.set("es");
  const last = writer.set("ja");
  await assert.rejects(first, /write failed/);
  await last;
  assert.deepEqual(applied, ["es", "ja"]);
});
