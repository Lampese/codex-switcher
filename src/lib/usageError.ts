/** An access-token or usage error does not by itself prove a revoked saved login. */
export function needsRelogin(error: string | null | undefined): boolean {
  if (!error) return false;
  return /refresh_token_(?:reused|expired|invalidated|superseded)|\binvalid_grant\b|missing refresh token/i.test(error);
}

const terminalAuthSignals = new Set([
  "Token refresh failed: refresh_token_reused",
  "Token refresh failed: refresh_token_expired",
  "Token refresh failed: refresh_token_invalidated",
  "Token refresh failed: invalid_grant",
  "Saved refresh_token_superseded. Sign in again in Switcher",
  "Missing refresh token for account",
]);

export function usageAuthFailure(error: string | null | undefined): "terminal" | "recoverable" | "uncertain" | null {
  if (!error) return null;
  if (terminalAuthSignals.has(error)) return "terminal";
  if (error === "Refresh outcome is uncertain. Switcher paused retries for this saved login") return "uncertain";
  if (
    error === "Access token expired. Select this account or renew its Codex sign-in before polling again" ||
    error === "API error: 401 Unauthorized"
  ) return "recoverable";
  return null;
}

/** Use only messages emitted by the upstream token refresh and usage backends. */
export function formatUsageError(error: string): { title: string; message: string } {
  if (needsRelogin(error)) {
    return {
      title: "Switcher sign-in needs renewal",
      message: "Switcher cannot renew this saved login. Remove this account and add it again in Switcher; other apps may still be signed in.",
    };
  }
  if (/refresh outcome is uncertain/i.test(error)) {
    return {
      title: "Switcher could not confirm renewal",
      message: "Switcher paused retries for this saved login. If Codex cannot renew it, remove this account and sign in again in Switcher.",
    };
  }
  if (/\b429\b|too many requests/i.test(error)) {
    return {
      title: "Rate limited, try again later",
      message: "The usage service is limiting requests. Your saved login is not necessarily invalid.",
    };
  }
  if (/failed to parse usage response/i.test(error)) {
    return {
      title: "Usage format changed",
      message: "The account may still be signed in, but Switcher could not read the usage response.",
    };
  }
  if (/error sending request|operation timed out|connection refused|dns error|token refresh returned an invalid or expired id_token|refresh response did not include id_token|failed to parse token refresh response|\b401\b/i.test(error)) {
    return {
      title: "Usage check unsuccessful",
      message: "This request failed without proving that the saved login is invalid. Retry before re-authenticating.",
    };
  }
  return { title: "Usage unavailable", message: error };
}
