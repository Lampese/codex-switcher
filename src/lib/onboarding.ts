import type { ProviderTab } from "../types";

export const WELCOME_KEY = "codex-switcher-welcome-seen";
const PENDING_MASK_KEY = "codex-switcher-mask-first-account";

export interface FirstLaunchChoice {
  provider: ProviderTab;
  add: boolean;
  hideDetails: boolean;
}

// Earlier releases always wrote the theme when the main window mounted.
export function needsWelcome(storage: Pick<Storage, "getItem">, themeKey: string): boolean {
  return storage.getItem(WELCOME_KEY) === null && storage.getItem(themeKey) === null;
}

export function firstLaunch(themeKey: string): boolean {
  try {
    return needsWelcome(window.localStorage, themeKey);
  } catch {
    // Don't trap users in setup if the webview can't persist preferences.
    return false;
  }
}

export function rememberWelcome() {
  try {
    window.localStorage.setItem(WELCOME_KEY, "true");
  } catch {
    // The main window can still start without persistent storage.
  }
}

// Setup may finish before an account is added, even across a restart.
export function pendingMask(): ProviderTab | null {
  try {
    const value = window.localStorage.getItem(PENDING_MASK_KEY);
    return value === "codex" || value === "claude" || value === "antigravity" ? value : null;
  } catch {
    return null;
  }
}

export function rememberPendingMask(provider: ProviderTab | null) {
  try {
    if (provider) window.localStorage.setItem(PENDING_MASK_KEY, provider);
    else window.localStorage.removeItem(PENDING_MASK_KEY);
  } catch {
    // Keep the choice in memory for this session.
  }
}
