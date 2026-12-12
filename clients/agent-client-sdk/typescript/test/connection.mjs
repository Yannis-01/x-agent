import assert from "node:assert/strict";
import test from "node:test";
import { createServer } from "node:http";
import { once } from "node:events";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { mkdtemp, readdir } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { connect } from "../dist/index.js";

test("attach never launches or stops a server and never changes the endpoint", async (t) => {
  const calls = [];
  const server = createServer((req, res) => {
    calls.push([req.url, req.headers.authorization]);
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ success: true, healthy: true }));
  });
  server.listen(0, "127.0.0.1");
  t.after(() => server.close());
  await once(server, "listening");
  const baseUrl = "http://127.0.0.1:" + server.address().port;
  const opts = { mode: "attach", baseUrl, authToken: "fixture" };
  const connection = await connect(opts);
  assert.equal((await connection.client.global.health()).healthy, true);
  await connection.close();
  assert.deepEqual(calls, [
    ["/api/v2/auth/validate", "Bearer fixture"],
    ["/api/v2/global/health", "Bearer fixture"],
    ["/api/v2/global/health", "Bearer fixture"],
  ]);
  await assert.rejects(connect({ ...opts, mode: "shared" }), /attach/);
  await assert.rejects(connect({ ...opts, authToken: "" }), /attach/);
  await assert.rejects(connect({ mode: "unknown" }), /attach/);
});

test("attach fails before returning a client for an unavailable endpoint", async () => {
  const server = createServer();
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const baseUrl = "http://127.0.0.1:" + server.address().port;
  await new Promise((resolve) => server.close(resolve));
  await assert.rejects(connect({ mode: "attach", baseUrl, authToken: "fixture" }), /unavailable/);
});

const binaryPath = process.env.CODEAGENT_SDK_TEST_BINARY;
test("shared clients detach independently and standalone retains its run", {
  skip: !binaryPath,
}, async (t) => {
  const configDir = await mkdtemp(join(tmpdir(), "sdk-connection-"));
  const opts = { configDir, binaryPath };
  t.after(async () => {
    await promisify(execFile)(binaryPath, ["resident-stop", "--data-dir", configDir]);
  });
  const a = await connect(opts);
  const b = await connect(opts);
  await a.close();
  assert.equal((await b.client.global.health()).healthy, true);
  const isolated = await connect({ ...opts, mode: "standalone", directory: configDir });
  try {
    assert.equal((await isolated.client.global.health()).healthy, true);
  } finally {
    await isolated.close();
  }
  assert.equal((await readdir(join(configDir, "runs"))).filter(n => n.startsWith("sdk-")).length, 1);
  assert.equal((await b.client.global.health()).healthy, true);
  await b.close();
});
