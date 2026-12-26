import assert from "node:assert/strict";
import test from "node:test";
import { budget, checks, modes, outcome, plan, type Report, type RoutingResult } from "../src/lib/modelVerification.ts";

const astra = "gpt-6.3-astra";
const luna = "gpt-5.6-luna";
const rank = (probability: number | null, model = astra): Report => ({ ranking: [{ model, probability }] });
function status(reports: RoutingResult["reports"]) {
  return outcome({ requested: astra, time: 0, mode: "Standard", reports });
}

test("request budgets match each plan and audio is exclusive to Astra", () => {
  assert.deepEqual(modes.map(mode => budget(plan(astra, mode))), [1, 4, 19]);
  for (const model of ["gpt-6.2-sol", luna, "gpt-6-luna"]) {
    assert.deepEqual(modes.map(mode => budget(plan(model, mode))), [1, 3, 18]);
    assert.ok(modes.every(mode => !plan(model, mode).includes("audio")));
  }
  assert.equal(checks.tokenizer[1], 12);
});
test("scores below 99 percent are retained without implying a verified identity", () => {
  for (const [score, label] of [[0.99, "Strong match"], [0.9882, "Likely match"], [0.7, "Weak match"], [0.69, "Uncertain"]] as const) {
    assert.equal(status({ fingerprint: rank(score) }).text, label);
  }
  assert.equal(status({ fingerprint: rank(.98, luna) }).text, "Possible rerouting");
  assert.equal(status({ fingerprint: rank(.7, luna) }).text, "Weak match");
});
test("conflicting samples and audio do not produce a strong match", () => {
  assert.equal(status({ fingerprint: rank(.99), repeat: rank(.95, luna) }).text, "Mixed results");
  assert.equal(status({ fingerprint: rank(.99), audio: { audio: "missing" } }).text, "Mixed results");
  assert.equal(status({ fingerprint: rank(.99), repeat: rank(.65) }).text, "Mixed results");
});
test("partial checks and quick probes expose their limitations", () => {
  assert.equal(status({ sample: rank(null) }).text, "Uncalibrated");
  assert.equal(status({ audio: { audio: "passed" } }).text, "Audio recognized");
  assert.equal(status({ fingerprint: { error: "short" } }).text, "Check failed");
  assert.equal(status({ fingerprint: rank(.98), audio: { error: "unsupported" } }).partial, true);
});
