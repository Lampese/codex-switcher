const STORAGE_KEY = "codex-switcher-provider-masked-accounts";

/** Kept in localStorage, which the main window and the tray share. */
export function readProviderMaskedIds(): Set<string> {
  try {
    const ids: unknown = JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "[]");
    return new Set(Array.isArray(ids) ? ids.filter((id) => typeof id === "string") : []);
  } catch {
    return new Set();
  }
}

export function writeProviderMaskedIds(ids: Set<string>): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(Array.from(ids)));
  } catch {
    // The choice still holds until the app is closed.
  }
}

/** Mask all of `accountIds`, or show them when all are masked. Others stay as they are. */
export function toggleAllMasks(masked: Set<string>, accountIds: string[]): Set<string> {
  const next = new Set(masked);
  const isAllMasked = accountIds.every((id) => masked.has(id));
  for (const id of accountIds) {
    if (isAllMasked) next.delete(id);
    else next.add(id);
  }
  return next;
}
