import assert from "node:assert/strict";
import test from "node:test";
import { isTimeZone, timeZoneChoices, timeZoneOptions } from "../src/lib/displayTimeZone.ts";
import { formatResetCreditDateTime } from "../src/lib/resetCredits.ts";

test("the system choice leaves the time zone to the runtime", () => {
  assert.deepEqual(timeZoneOptions("system"), {});
  assert.deepEqual(timeZoneOptions("Asia/Seoul"), { timeZone: "Asia/Seoul" });
});

test("only zones the runtime knows are accepted", () => {
  assert.equal(isTimeZone("UTC"), true);
  assert.equal(isTimeZone("Asia/Seoul"), true);
  assert.equal(isTimeZone("Not/AZone"), false);
});

test("the choices start with UTC and repeat no zone", () => {
  const choices = timeZoneChoices();
  assert.equal(choices[0], "UTC");
  assert.equal(new Set(choices).size, choices.length);
  for (const zone of choices) assert.equal(isTimeZone(zone), true, zone);
});

test("an explicit zone still wins when formatting a reset credit", () => {
  const expiry = "2026-03-01T00:30:00Z";
  const seoul = formatResetCreditDateTime(expiry, { locale: "en-US", timeZone: "Asia/Seoul" });
  const utc = formatResetCreditDateTime(expiry, { locale: "en-US", timeZone: "UTC" });
  assert.match(seoul, /9:30/);
  assert.match(utc, /12:30/);
});
