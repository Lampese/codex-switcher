import assert from "node:assert/strict";
import test from "node:test";
import { formatScheduleTime } from "../src/lib/clockFormat.ts";

test("changing a schedule’s display format keeps the saved wall time", () => {
  for (const hourCycle of ["h12", "h23"] as const) {
    const expected = new Intl.DateTimeFormat(undefined, {
      timeZone: "UTC", hourCycle, hour: hourCycle === "h23" ? "2-digit" : "numeric", minute: "2-digit",
    });
    assert.equal(formatScheduleTime("00:03", hourCycle), expected.format(Date.UTC(2024, 0, 1, 0, 3)));
    assert.equal(formatScheduleTime("14:38", hourCycle), expected.format(Date.UTC(2024, 0, 1, 14, 38)));
  }
  assert.equal(formatScheduleTime("invalid"), "invalid");
});
