import test from "node:test";
import assert from "node:assert/strict";
import { importAuthFiles, importFileName } from "../src/lib/accountImport.ts";
import type { AccountInfo } from "../src/types";

test("the picker and failed-file list only show file names", () => {
  assert.equal(importFileName("/Users/example/accounts/session.json"), "session.json");
  assert.equal(importFileName("C:\\Users\\example\\login.json"), "login.json");
  assert.equal(importFileName(new File(["secret"], "account.json")), "account.json");
});

test("single file keeps the chosen name and requests an explicit decision", async () => {
  const pending = { confirmation_id: "challenge", account_id: "existing" };
  const result = await importAuthFiles(["login.json"], "Alias", async (cmd, args) => {
    assert.equal(cmd, "add_account_from_file");
    assert.deepEqual(args, { path: "login.json", name: "Alias", skipDuplicate: false });
    return pending;
  });
  assert.deepEqual(result, pending);
  await assert.rejects(importAuthFiles(["broken"], "", async () => { throw Error("bad file"); }), /bad file/);
});

test("multi-file import skips duplicates, continues after errors and omits secrets and paths", async () => {
  const calls: unknown[] = [];
  const result = await importAuthFiles([
    new File(["one"], "one.json"), "/private/somewhere/broken.json",
    "C:\\Users\\somebody\\other.json", new File(["two"], "two.json"),
  ], "unused", async (command, args) => {
    calls.push([command, args.name, args.skipDuplicate, args.contents]);
    if (calls.length === 2) throw Error("example-secret");
    if (calls.length === 3) return { skipped: true };
    return { id: "ok" } as AccountInfo;
  });
  assert.deepEqual(calls, [
    ["add_account_from_auth_json_text", "", true, "one"],
    ["add_account_from_file", "", true, undefined],
    ["add_account_from_file", "", true, undefined],
    ["add_account_from_auth_json_text", "", true, "two"],
  ]);
  assert.deepEqual(result, { added: 2, skipped: 1, failed: ["broken.json"] });
});
