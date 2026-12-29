import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import { invokeBackend, uploadWebBackup } from "../src/lib/platform.ts";
import { canLockWebSession, lockWebSession, openWebSession } from "../src/lib/webSession.ts";

afterEach(lockWebSession);

test("locked pages cannot invoke commands and failed tokens are never reused", async (t) => {
  const fetch = t.mock.method(globalThis, "fetch", async (url: string, init: RequestInit) => {
    assert.equal(url, "/api/session");
    assert.equal(init.method, "GET");
    assert.equal(init.body, undefined);
    assert.equal(new Headers(init.headers).get("Authorization"), "Bearer wrong");
    return new Response(null, { status: 401 });
  });
  await assert.rejects(invokeBackend("list_accounts"), /locked/);
  assert.equal(await openWebSession("wrong", () => {}), false);
  await assert.rejects(invokeBackend("list_accounts"), /locked/);
  assert.equal(fetch.mock.callCount(), 1);
});

test("bearer is sent only in the header and a 401 locks the tab without replay", async (t) => {
  let locked = 0;
  let expired = false;
  const fetch = t.mock.method(globalThis, "fetch", async (url: string, init: RequestInit) => {
    assert.equal(init.redirect, "error");
    assert.equal(init.mode, "same-origin");
    assert.equal(init.credentials, "omit");
    assert.equal(init.cache, "no-store");
    const headers = new Headers(init.headers);
    assert.equal(headers.get("Authorization"), "Bearer fixture");
    if (url === "/api/session") return Response.json({ ok: true });
    assert.equal(url, "/api/invoke/list_accounts");
    assert.equal(init.method, "POST");
    assert.equal(headers.get("Content-Type"), "application/json");
    assert.equal(init.body, "{}");
    return expired ? Response.json({ error: "Expired" }, { status: 401 }) : Response.json([]);
  });

  assert(await openWebSession("fixture", () => locked++));
  assert.equal(canLockWebSession(), true);
  assert.deepEqual(await invokeBackend("list_accounts"), []);
  expired = true;
  await assert.rejects(invokeBackend("list_accounts"), /Expired/);
  assert.equal(locked, 1);
  assert.equal(canLockWebSession(), false);
  await assert.rejects(invokeBackend("list_accounts"), /locked/);
  assert.equal(fetch.mock.callCount(), 3);
});

test("locking aborts outstanding requests and late errors cannot invalidate a new session", async (t) => {
  const old = Promise.withResolvers<Response>();
  let signal: AbortSignal | undefined;
  t.mock.method(globalThis, "fetch", async (url: string, init: RequestInit) => {
    if (url === "/api/session") return Response.json({ ok: true });
    signal = init.signal!;
    return old.promise;
  });
  assert(await openWebSession("first", () => {}));
  const pending = invokeBackend("list_accounts");
  lockWebSession();
  assert.equal(signal?.aborted, true);
  assert(await openWebSession("second", () => {}));
  old.resolve(new Response(null, { status: 401 }));
  await assert.rejects(pending, /401/);
  assert.equal(canLockWebSession(), true);
});

test("local access needs no header and an 8 MiB backup fits in bounded JSON requests", async (t) => {
  const size = 8 * 1024 * 1024;
  let offset = 0;
  t.mock.method(globalThis, "fetch", async (url: string, init: RequestInit) => {
    assert.equal(new Headers(init.headers).has("Authorization"), false);
    if (url === "/api/session") return Response.json({ ok: true });
    assert.equal(url, "/api/invoke/import_accounts_full_encrypted_bytes");
    const body = String(init.body);
    assert(Buffer.byteLength(body) <= 2 * 1024 * 1024);
    const { contentsBase64, chunk, passphrase } = JSON.parse(body);
    assert.equal(chunk.offset, offset);
    assert.equal(chunk.total, size);
    assert.equal(chunk.uploadId, offset ? "id" : undefined);
    offset += Buffer.from(contentsBase64, "base64").length;
    assert.equal(passphrase, offset === size ? "only on last" : undefined);
    return Response.json(offset === size ? { imported_count: 1 } : { uploadId: "id" });
  });
  assert(await openWebSession("", () => {}));
  assert.equal(canLockWebSession(), false);
  const file = new Blob([new Uint8Array(size)]);
  await assert.rejects(uploadWebBackup(new Blob([file, "x"])), /8 MiB/);
  assert.equal(offset, 0);
  assert.equal((await uploadWebBackup(file, "only on last")).imported_count, 1);
  assert.equal(offset, size);
});
