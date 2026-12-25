import assert from "node:assert/strict";
import test from "node:test";
import { formatMessage, shortCountdown, shortUnit } from "../src/i18n/format.ts";
import { languages } from "../src/i18n/locale.ts";

test("time units and countdowns follow the selected language", () => {
  assert.equal(shortUnit(5, "hour", "zh-CN"), "5小时");
  assert.match(shortCountdown(3660, "zh-CN"), /1小时\s*1分钟/);
  assert.match(shortCountdown(86400, "zh-CN"), /1\s*天/);
  for (const [locale] of languages) {
    for (const seconds of [0, 59, 60, 3599, 3600, 86399, 86400]) {
      assert.ok(shortCountdown(seconds, locale).length > 0);
    }
  }
});

test("messages can reorder arguments without interpreting user data", () => {
  assert.equal(formatMessage("{1} / {0}", ["{1} $&", 0]), "0 / {1} $&");
});
