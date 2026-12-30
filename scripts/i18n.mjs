import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const dir = new URL("../src/i18n/", import.meta.url);
const metadata = new Set(["$name", "$displayTag", "$aliases"]);
const slots = text => (text.match(/\{\d+\}/g) ?? []).sort().join();

function checkTag(tag, file) {
  let canonical;
  try {
    canonical = new Intl.Locale(tag).baseName;
  } catch {
    // Report the offending file along with the tag.
  }
  if (tag === "system" || !canonical) {
    throw new Error(`${file}: invalid or reserved language tag "${tag}"`);
  }
  if (canonical !== tag) throw new Error(`${file}: use "${canonical}" instead of "${tag}"`);
}

export function checkCatalogs(files) {
  const aliases = new Map();
  for (const [file, catalog] of Object.entries(files)) {
    const code = file.slice(0, -".json".length);
    checkTag(code, file);
    if (code === "en") throw new Error("English is built in. The filename en.json is reserved.");
    if (!catalog || typeof catalog !== "object" || Array.isArray(catalog)) {
      throw new Error(`${file}: expected an object of English messages and their translations`);
    }
    for (const [key, value] of Object.entries(catalog)) {
      if (typeof value !== "string") throw new Error(`${file}: expected a string for "${key}"`);
      if (key.startsWith("$") && !metadata.has(key)) throw new Error(`${file}: unknown field ${key}`);
      if (value && slots(key) !== slots(value)) throw new Error(`${file}: check placeholders for "${key}"`);
    }
    if (catalog.$displayTag) checkTag(catalog.$displayTag, file);
    for (const tag of catalog.$aliases?.match(/\S+/g) ?? []) {
      checkTag(tag, file);
      if (aliases.has(tag)) throw new Error(`${file}: alias ${tag} already used by ${aliases.get(tag)}`);
      aliases.set(tag, file);
    }
  }
}

export function readCatalogs() {
  return Object.fromEntries(readdirSync(dir).filter(file => file.endsWith(".json")).map(file => {
    const path = new URL(file, dir);
    try {
      return [file, JSON.parse(readFileSync(path, "utf8"))];
    } catch (error) {
      throw new Error(`${file}: ${error.message}`);
    }
  }));
}

function main() {
  const files = readCatalogs();
  checkCatalogs(files);
  if (process.argv[2] === "--new") {
    const code = process.argv[3];
    if (!code || process.argv.length !== 4) throw new Error("Usage: pnpm i18n:new <language-tag>");
    const file = code + ".json";
    checkCatalogs({ [file]: {} });
    if (Object.hasOwn(files, file)) throw new Error(`src/i18n/${file} already exists`);
    const keys = Object.keys(files["zh-CN.json"]).filter(key => !metadata.has(key));
    const template = Object.fromEntries(keys.map(key => [key, ""]));
    writeFileSync(new URL(file, dir), JSON.stringify(template, null, 2) + "\n", { flag: "wx" });
    console.log(`Created src/i18n/${file} with ${keys.length} messages.`);
  }
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  try {
    main();
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
