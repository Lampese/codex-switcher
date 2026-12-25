import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync, readdirSync } from "node:fs";
import { languages, languageNameTag, preference, resolve } from "../src/i18n/locale.ts";

test("system resolves Simplified Chinese only; explicit choices win", () => {
  for (const lang of ["zh", "zh_CN", "zh-SG", "zh-Hans-HK"]) assert.equal(resolve("system", lang), "zh-CN");
  for (const lang of ["zh-TW", "zh-Hant", "zh-HK", "en", "", "bad language"]) assert.equal(resolve("system", lang), "en");
  assert.equal(resolve("en", "zh-CN"), "en");
  assert.equal(resolve("zh-CN", "en-US"), "zh-CN");
  for (const value of [null, undefined, "xx", "__proto__", false]) assert.equal(preference(value), "en");
});

test("all literal translation keys have a Chinese entry", () => {
  const catalog = JSON.parse(readFileSync("src/i18n/zh-CN.json", "utf8"));
  for (const file of readdirSync("src", { recursive: true }).filter(f => /\.tsx?$/.test(f))) {
    const source = readFileSync("src/" + file, "utf8");
    for (const m of source.matchAll(/\bt\(("(?:[^"\\]|\\.)*")(?=[,)])/g)) {
      const key = JSON.parse(m[1]);
      assert.ok(Object.hasOwn(catalog, key) && catalog[key].length, file + ": " + key);
    }
  }
});

test("language options identify languages and scripts without regions", () => {
  for (const [code, name] of languages) {
    const tag = new Intl.Locale(languageNameTag(code));
    assert.equal(tag.region, undefined);
    assert.doesNotMatch(name, /[()（）]/);
  }
  assert.equal(languageNameTag("zh-CN"), "zh-Hans");
});

test("translated messages keep all placeholders", () => {
  const catalog: Record<string, string> = JSON.parse(readFileSync("src/i18n/zh-CN.json", "utf8"));
  const slots = (text: string) => (text.match(/\{\d+\}/g) ?? []).sort();
  for (const [key, value] of Object.entries(catalog)) {
    assert.deepEqual(slots(value), slots(key), key);
  }
});
