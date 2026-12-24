import type { ProviderAccountInfo, SignInState } from "../types";

const STATE_TEXT: Record<SignInState, string> = {
  active: "active",
  saved: "saved",
  missing: "sign-in needed",
  unknown: "could not be checked",
};

/** Where the account is known, e.g. "Desktop: active · Terminal: saved". */
export function describeSides(account: ProviderAccountInfo): string | null {
  const sides = [
    account.desktop && `Desktop: ${STATE_TEXT[account.desktop]}`,
    account.terminal && `Terminal: ${STATE_TEXT[account.terminal]}`,
  ].filter(Boolean);
  return sides.length > 0 ? sides.join(" · ") : null;
}

/** The switch leaves the desktop app alone, so that can stay open. */
export function isTerminalSwitch(account: ProviderAccountInfo): boolean {
  return account.terminal === "saved" && account.desktop !== "saved";
}

/** The switch button. It only names the terminal, when the desktop app is not switched. */
export function describeSwitch(account: ProviderAccountInfo): string {
  return account.desktop && isTerminalSwitch(account) ? "Switch terminal" : "Switch";
}

/** The account has to sign in once more, because there is nothing to switch to. */
export function needsSignIn(account: ProviderAccountInfo): boolean {
  if (account.is_active) return false;
  if (!account.desktop && !account.terminal) return true;
  return account.desktop === "missing" && account.terminal !== "saved";
}

/**
 * The account shown as the active one. The desktop app and the terminal can be
 * on different accounts, then it is the desktop app's.
 */
export function findActive<T extends ProviderAccountInfo>(accounts: T[]): T | undefined {
  return (
    accounts.find((account) => account.desktop === "active") ??
    accounts.find((account) => account.is_active || account.terminal === "active")
  );
}
