import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync, readdirSync } from "node:fs";
import { checkCatalogs, readCatalogs } from "../scripts/i18n.mjs";
import { formatMessage } from "../src/i18n/format.ts";
import { createLanguages, type Catalog } from "../src/i18n/locale.ts";

const files: Record<string, Catalog> = readCatalogs();
const chinese = files["zh-CN.json"];
const { languages, languageNameTag, preference, resolve } = createLanguages({ "./zh-CN.json": chinese });

test("one catalog adds an option, a saved preference and regional matching", () => {
  const registry = createLanguages({
    "./ja.json": { Settings: "設定", Language: "" },
    "./fr.json": { $name: "Français", Settings: "Paramètres" },
    "./fr-CA.json": { Settings: "Réglages" },
  });
  assert.deepEqual(registry.languages.map(([code]) => code), ["en", "fr", "fr-CA", "ja"]);
  assert.equal(registry.languages.find(([code]) => code === "ja")?.[1], "日本語");
  assert.equal(registry.languages.find(([code]) => code === "fr")?.[1], "Français");
  assert.equal(registry.preference("ja"), "ja");
  assert.equal(registry.preference("ja-JP"), "en");
  assert.equal(registry.resolve("system", "ja_JP"), "ja");
  assert.equal(registry.resolve("system", "FR-ca"), "fr-CA");
  assert.equal(registry.resolve("system", "fr-BE"), "fr");
  assert.equal(registry.resolve("ja", "fr-CA"), "ja");
  assert.equal(formatMessage("Settings", [], registry.catalog("ja")), "設定");
  assert.equal(formatMessage("Language", [], registry.catalog("ja")), "Language");
  assert.equal(formatMessage("Quit", [], registry.catalog("ja")), "Quit");
});

test("system matching preserves the region without changing the requested script", () => {
  const registry = createLanguages({
    "fr.json": {}, "fr-CA.json": {}, "pt-BR.json": {}, "zh-CN.json": {}, "zh-Hant.json": {},
  });
  for (const [tag, code] of [
    ["fr-Latn-CA", "fr-CA"], ["fr-CA-u-nu-latn", "fr-CA"], ["fr-BE", "fr"],
    ["pt-Latn-BR", "pt-BR"], ["pt-PT", "en"], ["zh-Hant-CN", "zh-Hant"], ["zh-TW", "zh-Hant"],
  ]) assert.equal(registry.resolve("system", tag), code, tag);
});

test("real files take precedence over aliases", () => {
  const registry = createLanguages({
    "./zh-CN.json": chinese, "./zh-SG.json": {}, "./zh-Hant.json": {},
  });
  assert.equal(registry.resolve("system", "zh-SG"), "zh-SG");
  assert.equal(registry.resolve("system", "zh-Hant-HK"), "zh-Hant");
  assert.equal(registry.resolve("system", "zh-TW"), "zh-Hant");
});

test("reserved names and noncanonical language tags cannot become preferences", () => {
  for (const code of ["en", "system", "fr_CA", "pt-br", "not a locale"]) {
    assert.throws(() => checkCatalogs({ [`${code}.json`]: {} }));
  }
});

test("system resolves Simplified Chinese only; explicit choices win", () => {
  for (const lang of ["zh", "zh_CN", "zh-SG", "zh-Hans-HK", "zh-CA"]) assert.equal(resolve("system", lang), "zh-CN");
  for (const lang of ["zh-TW", "zh-Hant", "zh-HK", "zh-Hant-CN", "en", "", "bad language"]) assert.equal(resolve("system", lang), "en");
  assert.equal(resolve("en", "zh-CN"), "en");
  assert.equal(resolve("zh-CN", "en-US"), "zh-CN");
  for (const value of [null, undefined, "xx", "__proto__", false]) assert.equal(preference(value), "en");
});

test("the reference translation covers the UI, native menu and login page", () => {
  for (const [dir, extension, call] of [
    ["src", /\.tsx?$/, /\bt\(\s*("(?:[^"\\]|\\.)*")(?=[,)])/g],
    ["src-tauri/src", /\.rs$/, /(?:\b(?:plain_)?label|language\.text)\(\s*("(?:[^"\\]|\\.)*")/g],
  ] as const) {
    for (const file of readdirSync(dir, { recursive: true }).filter(f => extension.test(f))) {
      const source = readFileSync(dir + "/" + file, "utf8");
      for (const m of source.matchAll(call)) {
        const key = JSON.parse(m[1]);
        assert.ok(Object.hasOwn(chinese, key) && chinese[key].length, file + ": " + key);
      }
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

test("all shipped catalogs validate and match their own codes", () => {
  checkCatalogs(files);
  const registry = createLanguages(files);
  for (const [file, catalog] of Object.entries(files)) {
    const code = file.slice(0, -".json".length);
    assert.equal(registry.preference(code), code);
    assert.equal(registry.resolve("system", code), code);
    assert.equal(registry.catalog(code), catalog);
  }
});

test("Vite discovers the same catalogs as the file checker", async () => {
  const { createServer } = await import("vite");
  const vite = await createServer({
    configFile: false,
    server: { middlewareMode: true, watch: null, hmr: false },
    optimizeDeps: { noDiscovery: true },
  });
  try {
    const app = await vite.ssrLoadModule("/src/i18n/index.ts");
    assert.deepEqual(app.languages, createLanguages(files).languages);
  } finally {
    await vite.close();
  }
});

test("catalog checks catch broken translations and ambiguous aliases before packaging", () => {
  const check = (catalog: unknown) => checkCatalogs({ "fr.json": catalog });
  for (const invalid of [[], null, { Settings: 123 }, { $name: false }, { $displayTag: "fr_CA" }]) {
    assert.throws(() => check(invalid), /fr.json/);
  }
  assert.throws(() => check({ "Name: {0}": "Nom" }), /placeholders/);
  assert.throws(() => check({ "{0} / {1}": "{0} - {0}" }), /placeholders/);
  assert.throws(() => checkCatalogs({
    "fr-FR.json": { $aliases: "fr" }, "fr-CA.json": { $aliases: "fr" },
  }), /alias fr/);
  check({ "Name: {0}": "", "{0} / {1}": "{1} - {0}" });
});

test("messages can reorder arguments without interpreting user data", () => {
  const catalog = { "{0} / {1}": "{1} / {0}" };
  assert.equal(formatMessage("{0} / {1}", ["{1} $&", 0], catalog), "0 / {1} $&");
});

test("missing and empty translations fall back to the original message", () => {
  assert.equal(formatMessage("Hello {0}", ["Demo"], {}), "Hello Demo");
  assert.equal(formatMessage("Switch", [], { Switch: "" }), "Switch");
  assert.equal(formatMessage("constructor", [], {}), "constructor");
  assert.equal(formatMessage("Account {0}", [1]), "Account 1");
});
