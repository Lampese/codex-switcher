export type Catalog = Readonly<Record<string, string>>;
// Codes are discovered at build time. Only registered codes and "system" are preferences.
export type Preference = string;

function nativeName(code: string, catalog: Catalog) {
  if (catalog.$name) return catalog.$name;
  try {
    return new Intl.DisplayNames([code], { type: "language" }).of(catalog.$displayTag || code) || code;
  } catch {
    return code;
  }
}

export function createLanguages(files: Record<string, Catalog>) {
  const catalogs = new Map<string, Catalog>([["en", { $name: "English" }]]);
  const aliases = new Map<string, string>();
  for (const [path, catalog] of Object.entries(files)) {
    const code = path.slice(path.lastIndexOf("/") + 1, -".json".length);
    if (code === "system" || catalogs.has(code)) continue;
    catalogs.set(code, catalog);
    for (const alias of catalog.$aliases?.match(/\S+/g) ?? []) aliases.set(alias, code);
  }

  function preference(raw: unknown): Preference {
    return typeof raw === "string" && (raw === "system" || catalogs.has(raw)) ? raw : "en";
  }

  function resolve(value: Preference, locale: string) {
    if (value !== "system") return preference(value);
    try {
      const tag = new Intl.Locale(locale.replace(/_/g, "-"));
      const match = (key: string) => catalogs.has(key) ? key : aliases.get(key);
      const exact = match(tag.baseName);
      if (exact) return exact;
      // Match the callback's lookup order. Dropping a redundant script is safe
      // for pt-Latn-BR → pt-BR, but not for zh-Hant-CN → zh-CN.
      const expanded = tag.maximize();
      const full = match(expanded.baseName);
      if (full) return full;
      if (expanded.region) {
        const region = `${tag.language}-${expanded.region}`;
        const regional = match(region);
        if (regional && new Intl.Locale(region).maximize().script === expanded.script) return regional;
      }
      const script = expanded.script && match(`${tag.language}-${expanded.script}`);
      if (script) return script;
      // Only a real language file covers all regions. Bare aliases are exact.
      return catalogs.has(tag.language) ? tag.language : "en";
    } catch {
      return "en";
    }
  }

  const languages = Array.from(catalogs, ([code, catalog]) => [code, nativeName(code, catalog)] as const);
  languages.sort(([a], [b]) => Number(b === "en") - Number(a === "en") || a.localeCompare(b, "en"));
  const languageNameTag = (code: string) => catalogs.get(code)?.$displayTag || code;
  return { languages, languageNameTag, preference, resolve, catalog: (code: string) => catalogs.get(code) };
}
