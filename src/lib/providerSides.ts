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

/** What a switch to this account changes, e.g. "Desktop + terminal". */
export function describeSwitchTargets(account: ProviderAccountInfo): string | null {
  const targets = [
    account.desktop === "saved" && "Desktop",
    account.terminal === "saved" && "terminal",
  ].filter(Boolean);
  return targets.length > 0 ? targets.join(" + ") : null;
}

/** The account is in use somewhere, though maybe not everywhere it could be. */
export function isInUse(account: ProviderAccountInfo): boolean {
  return account.is_active || account.desktop === "active" || account.terminal === "active";
}
