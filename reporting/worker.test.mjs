import { test } from "node:test";
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
import worker from "./worker.mjs";

const db = new DatabaseSync(":memory:");
db.exec(readFileSync(new URL("schema.sql", import.meta.url), "utf8"));
const env = { DB: {
  prepare(sql) {
    const stmt = db.prepare(sql);
    return { bind(...args) { return { run: () => ({ meta: stmt.run(...args) }) }; }, run: () => stmt.run() };
  },
  batch: stmts => stmts.map(s => s.run())
} };
const origin = "https://example.org";
test("root redirects browsers to the feedback form", async () => {
  for (const method of ["GET", "HEAD"]) {
    const redirect = await worker.fetch(new Request(origin, { method }), env);
    assert.equal(redirect.status, 302);
    assert.equal(redirect.headers.get("location"), origin + "/feedback");
    const form = await worker.fetch(new Request(redirect.headers.get("location"), { method }), env);
    assert.equal(form.status, 200);
    assert.equal((await form.text()).includes("Send private feedback"), method === "GET");
  }
});
function post(path, body, type = "application/json") {
  return worker.fetch(new Request(origin + path, { method: "POST", body, headers: {
    origin, "content-type": type, "content-length": String(Buffer.byteLength(body))
  } }), env);
}
test("aggregates monthly reports once, rejects extra or invalid fields", async () => {
  const month = db.prepare("SELECT strftime('%Y-%m','now','start of month','-1 month') as m").get().m;
  const r = { month, nonce: "00000000-0000-4000-8000-000000000000", version: "2.9.3", os: "macos",
    arch: "aarch64", ytm_starts: 6, spotify_starts: 3, ytm_failures: 1, spotify_failures: 0, unexpected_exits: 1 };
  for (const extra of [{ song: "private" }, { ytm_starts: -2 }, { arch: "unknown" }, { nonce: "personal" }])
    assert.equal((await post("/monthly", JSON.stringify({ ...r, ...extra }))).status, 400);
  for (let i = 0; i < 2; i++) assert.equal((await post("/monthly", JSON.stringify(r))).status, 204);
  const row = db.prepare("SELECT * FROM monthly").get();
  assert.equal(row.active_installs, 1);
  assert.equal(row.failure_percent, 10);
  assert.equal((await worker.fetch(new Request(origin + "/monthly"), env)).status, 404);
});
test("private form stores only the message and expires old feedback", async () => {
  const type = "application/x-www-form-urlencoded";
  assert.equal((await post("/feedback", "message=+", type)).status, 400);
  assert.equal((await post("/feedback", "message=hello&extra=discard", type)).status, 200);
  db.exec("INSERT INTO feedback VALUES('2000-01-01','expired')");
  await worker.scheduled({}, env);
  assert.equal(db.prepare("SELECT group_concat(message) as m FROM feedback").get().m, "hello");
});
