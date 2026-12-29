import assert from "node:assert/strict";
import test from "node:test";
import { formatProviderUsageError, formatUsageError, needsRelogin } from "../src/lib/usageError.ts";

test("transient access failures do not suggest an invalid saved login", () => {
  for (const error of [
    "API error: 401 Unauthorized",
    "error sending request for url (https://auth.openai.com/oauth/token): operation timed out",
    "connection refused",
    "dns error",
    "Token refresh returned an invalid or expired id_token",
    "Refresh response did not include id_token",
    "Failed to parse token refresh response",
  ]) {
    assert.equal(needsRelogin(error), false, error);
    assert.equal(formatUsageError(error).title, "Usage check unsuccessful");
  }
});

test("429 usage limits are not authentication failures", () => {
  const error = "API error: 429 Too Many Requests";
  assert.equal(needsRelogin(error), false);
  assert.equal(formatUsageError(error).title, "Rate limited, try again later");
});

test("upstream terminal refresh failures direct users to sign in again", () => {
  for (const error of [
    'Token refresh failed: 401 Unauthorized - {"error":{"code":"refresh_token_reused"}}',
    'Token refresh failed: 401 Unauthorized - {"error":{"code":"refresh_token_expired"}}',
    'Token refresh failed: 401 Unauthorized - {"error":{"code":"refresh_token_invalidated"}}',
    'Token refresh failed: 400 Bad Request - {"error":"invalid_grant"}',
    "Missing refresh token for account",
    "Sign-in expired: Token refresh failed: 401 Unauthorized",
  ]) {
    assert.equal(needsRelogin(error), true, error);
    const shown = formatUsageError(error);
    assert.equal(shown.title, "Switcher sign-in needs renewal");
    assert.match(shown.message, /Sign in again to update your saved login/);
  }
});

test("unrecognized refresh rejections do not falsely claim revocation", () => {
  const error = "Token refresh failed: 401 Unauthorized - ";
  assert.equal(needsRelogin(error), false);
  assert.equal(formatUsageError(error).title, "Usage check unsuccessful");
});

test("bad usage format and unrelated errors keep distinct messages", () => {
  assert.equal(formatUsageError("Failed to parse usage response").title, "Usage format changed");
  const forbidden = formatUsageError("API error: 403 Forbidden");
  assert.equal(forbidden.title, "Usage unavailable");
  assert.equal(forbidden.message, "API error: 403 Forbidden");
});

test("an account whose usage Claude keeps back does not look unusable", () => {
  const shown = formatProviderUsageError(
    "OAuth authentication is currently not allowed for this organization. (oauth_not_allowed_for_organization)"
  );
  assert.equal(shown.title, "Usage unavailable");
  assert.match(shown.message, /does not affect switching/);
  const renewal =
    "The Claude sign-in could not be renewed (403 Forbidden): Not allowed. (oauth_not_allowed_for_organization). Sign in with this account again";
  assert.equal(formatProviderUsageError(renewal).message, renewal);
  assert.equal(formatProviderUsageError("Rate limited (429)").message, "Rate limited (429)");
});
