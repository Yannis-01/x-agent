import assert from "node:assert/strict";
import Module from "node:module";
import { createServer } from "node:http";
import { spawn } from "node:child_process";
import { test } from "node:test";
import { mkdtemp, readFile, rm, writeFile, mkdir } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import * as v1 from "@codeagent3/sdk/v1";
import * as sdk from "@codeagent3/sdk/v2";
import { cryptoUtil, CryptoError } from "@codeagent3/sdk/v2";

const credentials = { appId: "test.sdk", apiKey: "fixture" };
const ready =
  "console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'http://localhost',auth:{token:'fixture'}}));";
const fixture = (cwd, program) => ({
  cwd,
  configDir: cwd,
  binaryPath: process.execPath,
  binaryArgs: ["-e", program, "--"],
  processMonitoringEnabled: false,
});
test("version mismatch warnings apply only to recognized runtime platforms", async (t) => {
  const load = Module._load;
  t.mock.method(Module, "_load", function (id, ...args) {
    if (id === "@codeagent3/runtime-all/package.json") return { version: "0.0.0" };
    if (id.startsWith("@codeagent3/runtime-")) throw Error("package absent");
    return load.call(this, id, ...args);
  });
  const warn = t.mock.method(console, "warn", () => {});
  const platform = Object.getOwnPropertyDescriptor(process, "platform");
  const arch = Object.getOwnPropertyDescriptor(process, "arch");
  try {
    Object.defineProperty(process, "platform", { value: "aix" });
    Object.defineProperty(process, "arch", { value: "x64" });
    await sdk.checkRuntimeVersion();
    assert.equal(warn.mock.callCount(), 0);
    Object.defineProperty(process, "platform", { value: "linux" });
    await sdk.checkRuntimeVersion();
    assert.equal(warn.mock.callCount(), 1);
    assert.match(warn.mock.calls[0].arguments[0], /Version mismatch/);
  } finally {
    Object.defineProperty(process, "platform", platform);
    Object.defineProperty(process, "arch", arch);
  }
});
test("SSE reconnects after EOF with cursor and stops on abort", async () => {
  const seen = [];
  const api = await sdk.createCodeAgentFetchClient({
    ...credentials,
    authToken: "fixture",
    baseUrl: "http://localhost",
    fetch: async (r) => {
      if (r.url.endsWith("/auth/validate"))
        return Response.json({ success: true });
      seen.push([
        r.headers.get("last-event-id"),
        r.headers.get("authorization"),
        r.headers.get("connection"),
      ]);
      return new Response("id: cursor\ndata: 1\n\n");
    },
  });
  const abort = new AbortController();
  const { stream } = await api.sse.get({
    url: "/event",
    signal: abort.signal,
    sseSleepFn: async () => {},
  });
  assert.equal((await stream.next()).value, 1);
  assert.equal((await stream.next()).value, 1);
  abort.abort();
  assert.ok((await stream.next()).done);
  assert.deepEqual(seen, [
    [null, "Bearer fixture", "keep-alive"],
    ["cursor", "Bearer fixture", "keep-alive"],
  ]);
});
test("directory is evaluated per request and ordinary requests carry SDK headers", async () => {
  let current = "one";
  const api = await sdk.createCodeAgentFetchClient({
    ...credentials,
    baseUrl: "http://localhost",
    directory: () => current,
    bodySerializer: () => "business-only",
    fetch: async (r) => {
      if (r.url.endsWith("/auth/validate")) {
        assert.deepEqual(await r.json(), credentials);
        return Response.json({ success: true });
      }
      assert.match(r.headers.get("user-agent"), /^codeagent-sdk\//);
      return Response.json([
        new URL(r.url).searchParams.get("directory"),
        r.headers.get("connection"),
      ]);
    },
  });
  assert.deepEqual((await api.get({ url: "/hooks" })).data, ["one", "close"]);
  current = "two";
  assert.deepEqual((await api.get({ url: "/session/id/diff" })).data, [
    null,
    "keep-alive",
  ]);
  assert.deepEqual((await api.get({ url: "/file/content" })).data, [
    "two",
    "close",
  ]);
  assert.deepEqual((await api.get({ url: "/feedback" })).data, [null, "close"]);
});
test("the ready timeout environment variable takes precedence over timeoutMs", async () => {
  const options = {
    ...fixture(process.cwd(), `setTimeout(() => { ${ready} }, 100);`),
    env: { CODEAGENT3_SERVER_READY_TIMEOUT_MS: "1" },
    timeoutMs: 120000,
  };
  await assert.rejects(sdk.createCodeAgentServer(options), sdk.TimeoutError);
});

test("readiness rejects empty addresses, respects the environment deadline and retains stderr", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-ready-"));
  try {
    const opts = fixture(
      dir,
      "console.error('ready diagnostic');console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'',auth:{token:'x'}}));setInterval(()=>{},1000)",
    );
    await assert.rejects(
      sdk.createCodeAgentServer({
        ...opts,
        env: { CODEAGENT3_SERVER_READY_TIMEOUT_MS: "1500" },
      }),
      (e) =>
        e instanceof sdk.TimeoutError && e.message.includes("ready diagnostic"),
    );
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
test("setup finds CA, isolates configuration and delivers marked startup notifications", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-env-"));
  let server;
  try {
    await mkdir(join(dir, "custom"));
    const ca = join(dir, "custom", "cert.pem");
    await writeFile(ca, "");
    const { processEnv } = await import("../dist/process-runtime.js");
    const env = processEnv(join(dir, "bin", "core"), dir, dir, {
      NODE_EXTRA_CA_CERTS: "",
      NODE_OPTIONS: "",
      CODEAGENT3_REMOTE: "1",
    });
    assert.equal(env.NODE_EXTRA_CA_CERTS, ca);
    assert.equal(env.CODEAGENT3_SERVER_CONFIG_ISOLATION, "1");
    assert.match(env.NODE_OPTIONS, /8192/);
    const notifications = [];
    server = await sdk.createCodeAgentServer({
      ...fixture(
        dir,
        "process.stderr.write('ignore\\n\\x1eKERNEL\\x1eloading\\n');setTimeout(()=>{" +
          ready +
          "},100);setInterval(()=>{},1000)",
      ),
      onKernelNotification: (line) => notifications.push(line),
    });
    assert.deepEqual(notifications, ["loading"]);
    await assert.rejects(server.fetchClient(), /appId and apiKey/);
  } finally {
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});
test("crypto can read concurrent writes, remove one credential and classify missing IDs", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-crypto-")),
    prev = process.env.CODEAGENT3_CONFIG_DIR;
  process.env.CODEAGENT3_CONFIG_DIR = dir;
  try {
    const ids = await Promise.all(
      ["one", "two", "three"].map(cryptoUtil.encrypt),
    );
    assert.deepEqual(await Promise.all(ids.map(cryptoUtil.decrypt)), [
      "one",
      "two",
      "three",
    ]);
    assert.ok(await cryptoUtil.exists(ids[0]));
    await cryptoUtil.clean(ids[0]);
    if (process.platform !== "win32") {
      assert.equal(await cryptoUtil.exists(ids[0]), false);
      await assert.rejects(
        cryptoUtil.decrypt(ids[0]),
        (e) => e instanceof CryptoError && e.type === "KEY_MISSING",
      );
    }
    assert.equal(await cryptoUtil.decrypt(ids[1]), "two");
  } finally {
    if (prev === undefined) delete process.env.CODEAGENT3_CONFIG_DIR;
    else process.env.CODEAGENT3_CONFIG_DIR = prev;
    await rm(dir, { recursive: true, force: true });
  }
});

test("health monitor reports HTTP errors and recovers on a successful probe", { timeout: 5000 }, async () => {
  const requests = [];
  const intervals = [];
  const statuses = [302, 401, 403, 404, 503, 200];
  const transitions = [];
  const subscribed = Promise.withResolvers();
  const probes = [];
  const http = createServer((req, res) => {
    requests.push(req.url);
    if (req.url === "/api/v2/global/health") {
      res.writeHead(statuses[probes.length] ?? 200, { location: "/unavailable" });
    } else {
      res.writeHead(503);
    }
    res.end();
  });
  const finished = Promise.withResolvers();
  const dir = await mkdtemp(join(tmpdir(), "sdk-health-redirect-"));
  let server;
  try {
    await new Promise((resolve) => http.listen(0, "127.0.0.1", resolve));
    const baseUrl = "http://127.0.0.1:" + http.address().port;
    const program = ready.replace("http://localhost", baseUrl) + "setInterval(()=>{},1000)";
    server = await sdk.createCodeAgentServer({
      ...fixture(dir, program),
      processMonitoringEnabled: true,
      runtime: { sleep: (ms) => { intervals.push(ms); return subscribed.promise; } },
      onLog: (_level, _message, probe) => {
        if (probe) probes.push(probe);
        if (probes.length === statuses.length) finished.resolve();
      },
    });
    server.onStateChange((probe) => transitions.push(probe.state));
    subscribed.resolve();
    await finished.promise;
    const observed = probes.slice(0, statuses.length);
    assert.deepEqual(observed.map((p) => p.consecutiveFailures), [0, 1, 2, 3, 4, 0]);
    assert.deepEqual(observed.map((p) => p.errorType), [undefined, "http", "http", "http", "http", undefined]);
    assert.deepEqual(transitions, ["ACCELERATE", "NORMAL"]);
    assert.deepEqual(intervals.slice(0, 7), [30000, 30000, 60000, 90000, 90000, 90000, 30000]);
    assert.ok(!requests.includes("/unavailable"));
  } finally {
    await server?.close();
    await new Promise((resolve) => http.close(resolve));
    await rm(dir, { recursive: true, force: true });
  }
});
test("health monitor classifies a timeout and checks the PID after the third failure", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-monitor-")),
    schedule = [];
  let server,
    checks = 0;
  const result = Promise.withResolvers();
  const begin = Promise.withResolvers();
  const states = [],
    probes = [];
  let now = 0;
  const cb = sdk.registerEventCb(sdk.ServerEvent.KILL, result.resolve);
  try {
    server = await sdk.createCodeAgentServer({
      ...fixture(dir, ready + "setInterval(()=>{},1000)"),
      processMonitoringEnabled: true,
      onLog: (_level, _msg, probe) => {
        if (probe) probes.push(probe);
      },
      runtime: {
        sleep: async (ms) => {
          schedule.push(ms);
          await begin.promise;
        },
        now: () => now,
        alive: () => {
          checks++;
          return false;
        },
        fetch: async (url, opts) => {
          if (String(url).endsWith("/shutdown"))
            return new Response(null, { status: 404 });
          assert.equal(opts.headers.authorization, "Bearer fixture");
          now += 17;
          throw new DOMException("timeout", "TimeoutError");
        },
      },
    });
    server.onStateChange((probe) => states.push(probe.state));
    const off = server.onStateChange(() => states.push("removed"));
    off();
    begin.resolve();
    const event = await result.promise;
    assert.deepEqual(states, ["ACCELERATE", "DEAD"]);
    assert.deepEqual(
      probes.map((p) => [p.consecutiveFailures, p.durationMs, p.errorType]),
      [
        [1, 17, "unknown"],
        [2, 17, "unknown"],
        [3, 17, "unknown"],
      ],
    );
    assert.deepEqual(schedule, [30000, 60000, 90000]);
    assert.equal(checks, 1);
    assert.match(event.detail, /reason=health; errorType=unknown; failures=3;/);
  } finally {
    sdk.unregisterEventCb(sdk.ServerEvent.KILL, cb);
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});
test("closing an instance before ready reaps its child", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-pending-launch-"));
  const launcher = new sdk.CodeAgentLauncher();
  const spawned = Promise.withResolvers();
  try {
    const starting = launcher.start({
      ...fixture(dir, "setInterval(()=>{},1000)"),
      runtime: {
        spawn(...args) {
          const child = spawn(...args);
          child.once("spawn", () => spawned.resolve(child.pid));
          return child;
        },
      },
    });
    const rejected = assert.rejects(starting, /before ready|closed/i);
    const pid = await spawned.promise;
    await launcher.close();
    await rejected;
    assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
  } finally {
    await launcher.close();
    await rm(dir, { recursive: true, force: true });
  }
});
test("restart called inside a RESTART listener observes the cooldown", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-restart-cooldown-"));
  let server, nested;
  const listener = sdk.registerEventCb(sdk.ServerEvent.RESTART, (event) => {
    nested = event.restart().catch((error) => error);
  });
  try {
    server = await sdk.createCodeAgentServer(
      fixture(dir, ready + "setInterval(()=>{},1000)"),
    );
    assert.ok(await server.restart());
    assert.equal(await nested, null);
  } finally {
    sdk.unregisterEventCb(sdk.ServerEvent.RESTART, listener);
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});
test("restart rejects simultaneous attempts and caps consecutive startup failures", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-restart-"));
  let server;
  try {
    const options = fixture(dir, ready + "setInterval(()=>{},1000)");
    server = await sdk.createCodeAgentServer(options);
    options.binaryPath = join(dir, "missing");
    const pending = server.restart();
    await assert.rejects(server.restart(), /already in progress/);
    await assert.rejects(pending);
    for (let i = 1; i < 5; i++) await assert.rejects(server.restart());
    assert.equal(await server.restart(), null);
  } finally {
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});

test("close completes when a descendant inherits the Core output pipes", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-close-"));
  let server, pid;
  try {
    const program =
      "const w=require('node:child_process').spawn(process.execPath,['-e','setTimeout(()=>{},30000)'],{stdio:['ignore','inherit','inherit']});console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'http://localhost',auth:{token:String(w.pid)}}));setInterval(()=>{},1000)";
    const warnings = [];
    const requests = [];
    server = await sdk.createCodeAgentServer({
      ...fixture(dir, program),
      onLog: (level, msg) => {
        if (level === "warn") warnings.push(msg);
      },
      runtime: {
        fetch: async (url, opt) => {
          requests.push([String(url), opt.method, opt.headers.authorization]);
          return new Response(null, { status: 404 });
        },
      },
    });
    pid = Number(server.token);
    assert.deepEqual(warnings, []);
    const timeout = AbortSignal.timeout(4000);
    await Promise.race([
      server.close(),
      new Promise((_, reject) =>
        timeout.addEventListener(
          "abort",
          () => reject(Error("close was blocked by the descendant")),
          { once: true },
        ),
      ),
    ]);
    assert.deepEqual(requests, [
      ["http://localhost/api/v1/server/shutdown", "POST", "Bearer " + pid],
    ]);
    assert.throws(() => process.kill(server.pid, 0), { code: "ESRCH" });
    if (process.platform === "win32") {
      for (let i = 0; i < 100; i++) {
        try {
          process.kill(pid, 0);
        } catch {
          break;
        }
        await new Promise((r) => setTimeout(r, 10));
      }
      assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
    }
  } finally {
    if (pid)
      try {
        process.kill(pid, "SIGKILL");
      } catch (e) {
        if (e.code !== "ESRCH") throw e;
      }
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});

test("documented legacy credential profile decrypts and damaged ciphertext stays untouched", async () => {
  const { createCipheriv, scryptSync } = await import("node:crypto");
  const { readFile } = await import("node:fs/promises");
  const root = await mkdtemp(join(tmpdir(), "sdk-legacy-")),
    previous = process.env.CODEAGENT3_CONFIG_DIR;
  process.env.CODEAGENT3_CONFIG_DIR = root;
  try {
    const id = "legacy-test-id",
      salt = Buffer.alloc(16, 1),
      a = Buffer.alloc(32, 2),
      b = Buffer.alloc(16, 3),
      iv = Buffer.alloc(16, 4);
    const combined = Buffer.from(a);
    for (let i = 0; i < b.length; i++) combined[i] ^= b[i];
    const key = scryptSync(combined, salt, 32, { N: 16384, r: 1, p: 8 });
    const cipher = createCipheriv("aes-256-gcm", key, iv);
    const bytes = Buffer.concat([
      cipher.update("fixture", "utf8"),
      cipher.final(),
    ]);
    const encoded = [iv, cipher.getAuthTag(), bytes]
      .map((buf) => buf.toString("hex"))
      .join(":");
    const paths = [
      "mapper/config.txt",
      "icons/base.svg",
      "mock-tools/get-message.js",
      "images/config-base.png",
    ];
    const serialize = (value) =>
      Buffer.from(JSON.stringify({ [id]: value })).toString("base64");
    for (const [i, file] of paths.entries()) {
      await mkdir(join(root, "secure", file.split("/")[0]), {
        recursive: true,
      });
      await writeFile(
        join(root, "secure", file),
        serialize(i === 3 ? encoded : [salt, a, b][i].toString("base64")),
      );
    }
    assert.equal(await cryptoUtil.decrypt(id), "fixture");
    const path = join(root, "secure", paths[3]);
    const damaged = serialize(
      [iv.toString("hex"), "00".repeat(16), bytes.toString("hex")].join(":"),
    );
    await writeFile(path, damaged);
    await assert.rejects(
      cryptoUtil.decrypt(id),
      (e) => e.type === "DECRYPT_FAILED",
    );
    assert.equal(await readFile(path, "utf8"), damaged);
  } finally {
    if (previous === undefined) delete process.env.CODEAGENT3_CONFIG_DIR;
    else process.env.CODEAGENT3_CONFIG_DIR = previous;
    await rm(root, { recursive: true, force: true });
  }
});

test(
  "close waits for a replacement that has spawned but never becomes ready",
  { timeout: 10000 },
  async () => {
    const dir = await mkdtemp(join(tmpdir(), "sdk-close-restart-"));
    let server;
    const { readFile } = await import("node:fs/promises");
    const { setTimeout: delay } = await import("node:timers/promises");
    const program = `
      const fs = require("node:fs");
      if (fs.existsSync("restart")) {
        fs.writeFileSync("replacement.tmp", String(process.pid));
        fs.renameSync("replacement.tmp", "replacement.pid");
      } else { ${ready} }
      setInterval(()=>{},1000);
    `;
    try {
      server = await sdk.createCodeAgentServer({
        ...fixture(dir, program),
        runtime: { fetch: async () => new Response(null, { status: 404 }) },
      });
      await writeFile(join(dir, "restart"), "");
      const restarting = server.restart();
      const deadline = Date.now() + 5000;
      let pid;
      while (!pid) {
        try {
          pid = Number(await readFile(join(dir, "replacement.pid"), "utf8"));
        } catch (error) {
          if (error.code !== "ENOENT" || Date.now() >= deadline) throw error;
          await delay(10);
        }
      }
      assert.notEqual(pid, server.pid);
      process.kill(pid, 0);
      await Promise.all([server.close(), server.close()]);
      assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
      assert.equal(await restarting, null);
    } finally {
      await server?.close();
      await rm(dir, { recursive: true, force: true });
    }
  },
);

test("saved restart events keep clients and lifecycle controls in their own generation", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-event-generation-"));
  const events = [];
  const listener = sdk.registerEventCb(sdk.ServerEvent.RESTART, (event) =>
    events.push(event),
  );
  let server,
    now = 0;
  try {
    const program = `
      const http = require('node:http');
      const app = http.createServer((req, res) => {
        res.setHeader('content-type', 'application/json');
        res.end(JSON.stringify({success:true, healthy:true, version:String(process.pid)}));
      });
      app.listen(0, '127.0.0.1', () => console.log(JSON.stringify({
        type:'codeagent.server.ready', base_url:'http://127.0.0.1:'+app.address().port,
        auth:{token:String(process.pid)}
      })));
    `;
    server = await sdk.CodeAgentLauncher.start(
      {
        ...fixture(dir, program),
        ...credentials,
        runtime: { now: () => now },
      },
      async (options) => options,
    );
    await server.restart();
    const [first] = events;
    const data = await first.dataClient();
    assert.equal((await data.global.health()).version, String(first.pid));
    const raw = await first.fetchClient();
    assert.equal(
      (await raw.get({ url: "/global/health" })).data.version,
      String(first.pid),
    );
    now += 60000;
    await server.restart();
    const second = events[1];
    assert.notEqual(first.pid, second.pid);
    assert.equal(first.serverPid, first.pid);
    assert.equal(first.cwd, dir);
    assert.equal((await first.client()).authToken, first.token);
    assert.equal((await first.client()).baseUrl, first.url);
    assert.equal((await second.client()).authToken, second.token);
    assert.equal(await first.restart(), null);
    await first.close();
    assert.equal(
      (await (await second.dataClient()).global.health()).version,
      String(second.pid),
    );
    await server.close();
    await assert.rejects(second.client(), /CodeAgent server is closed/);
  } finally {
    sdk.unregisterEventCb(sdk.ServerEvent.RESTART, listener);
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});

test(
  "a restart ready logger can await close without waiting on itself",
  { timeout: 10000 },
  async () => {
    const dir = await mkdtemp(join(tmpdir(), "sdk-restart-logger-close-"));
    let server, pid;
    try {
      server = await sdk.createCodeAgentServer({
        ...fixture(dir, ready + "setInterval(()=>{},1000)"),
        runtime: { fetch: async () => new Response(null, { status: 404 }) },
        async onLog(_, message) {
          if (server && message === "CodeAgent server ready") {
            pid = server.pid;
            await server.close();
          }
        },
      });
      assert.equal(await server.restart(), null);
      assert.ok(pid);
      assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
    } finally {
      await server?.close();
      await rm(dir, { recursive: true, force: true });
    }
  },
);

test("default stderr forwarding filters startup lines, flushes the tail and forwards ready output", async () => {
  const { spawnSync } = await import("node:child_process");
  const moduleUrl = new URL("../dist/process-runtime.js", import.meta.url).href;
  const program = `
    import { PassThrough } from "node:stream";
    import { readStderr } from ${JSON.stringify(moduleUrl)};
    const stream = new PassThrough();
    const forwarder = readStderr(stream);
    stream.write("hidden\\n\\x1eKER");
    stream.write("NEL\\x1efirst\\r\\n\\x1eKERNEL\\x1etail");
    forwarder.ready();
    stream.end("runtime stderr\\n");
  `;
  const child = spawnSync(
    process.execPath,
    ["--input-type=module", "-e", program],
    { encoding: "utf8" },
  );
  assert.equal(child.status, 0, child.stderr);
  assert.equal(child.stderr, "first\r\ntailruntime stderr\n");
});

for (const [version, api] of [["v1", v1], ["v2", sdk]]) {
  test(version + " rejects invalid configDir before spawning Core", async (t) => {
    const spawn = t.mock.fn(() => {
      throw new Error("unexpected spawn");
    });
    const invalid = { name: "TypeError", code: "ERR_INVALID_ARG_TYPE", message: /configDir/ };
    for (const input of [{}, { configDir: 123 }, { configDir: null }]) {
      const options = { cwd: process.cwd(), binaryPath: process.execPath, runtime: { spawn }, ...input };
      await assert.rejects(api.createCodeAgentServer(options), invalid);
      assert.throws(() => api.startEarlySpawn(options), invalid);
    }
    assert.equal(spawn.mock.callCount(), 0);
  });

  test(version + " accepts a numeric string as a relative configDir", async () => {
    const dir = await mkdtemp(join(tmpdir(), "sdk-config-"));
    let server;
    try {
      const options = {
        ...fixture(dir, ready + "setInterval(()=>{},1000)"),
        configDir: "123",
        runtime: { fetch: async () => new Response(null, { status: 404 }) },
      };
      server = await api.createCodeAgentServer(options);
      assert.equal(server.configDir, "123");
      options.configDir = 123;
      await assert.rejects(server.restart(), { name: "TypeError", code: "ERR_INVALID_ARG_TYPE" });
      process.kill(server.pid, 0);
    } finally {
      await server?.close();
      await rm(dir, { recursive: true, force: true });
    }
  });

  test(version + " rejects client creation once close starts", async () => {
    const dir = await mkdtemp(join(tmpdir(), "sdk-closed-"));
    let server;
    try {
      server = await api.createCodeAgentServer({
        ...fixture(dir, ready + "setInterval(()=>{},1000)"),
        ...credentials,
        runtime: { fetch: async () => new Response(null, { status: 404 }) },
      });
      const closing = server.close();
      await assert.rejects(server.client(), /CodeAgent server is closed/);
      await closing;
      await server.close();
      await server.close();
      for (const method of ["client", "dataClient", "fetchClient"]) {
        await assert.rejects(server[method](credentials), /CodeAgent server is closed/);
      }
    } finally {
      await server?.close();
      await rm(dir, { recursive: true, force: true });
    }
  });
}

test("close lets a Core that accepted shutdown finish draining", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-drain-"));
  const program = `
    const http = require("node:http").createServer((req, res) => {
      if (req.method !== "POST" || req.url !== "/api/v1/server/shutdown") {
        res.writeHead(404).end(); return;
      }
      res.writeHead(202).end();
      setTimeout(() => {
        require("node:fs").writeFileSync("drained", "done");
        process.exit(0);
      }, 150);
    });
    http.listen(0, "127.0.0.1", () => console.log(JSON.stringify({
      type: "codeagent.server.ready", auth: {token: "fixture"},
      base_url: "http://127.0.0.1:" + http.address().port
    })));
  `;
  let server;
  try {
    server = await sdk.createCodeAgentServer(fixture(dir, program));
    await server.close();
    assert.equal(await readFile(join(dir, "drained"), "utf8"), "done");
    assert.throws(() => process.kill(server.pid, 0), { code: "ESRCH" });
  } finally {
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});

test("an accepted shutdown that never exits is eventually terminated", { timeout: 12000 }, async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-stalled-drain-"));
  let server;
  try {
    server = await sdk.createCodeAgentServer({
      ...fixture(dir, ready + "setInterval(()=>{},1000)"),
      runtime: { fetch: async () => new Response(null, { status: 202 }) },
    });
    await server.close();
    assert.throws(() => process.kill(server.pid, 0), { code: "ESRCH" });
  } finally {
    await server?.close();
    await rm(dir, { recursive: true, force: true });
  }
});

test("a client app ID stays local to that client", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-app-id-"));
  const program = ready.replace("token:'fixture'", "token:process.env.SDK_APP_ID || 'unset'") +
    "setInterval(()=>{},1000)";
  try {
    let observedId;
    await sdk.createCodeAgentFetchClient({
      baseUrl: "http://localhost", ...credentials,
      fetch: async (req) => {
        observedId = req.headers.get("x-app-id");
        return Response.json({ success: true });
      },
    });
    assert.equal(observedId, credentials.appId);
    for (const [appId, envId, expected] of [
      [undefined, "", "unset"], ["instance", "", "instance"], ["instance", "env", "env"],
    ]) {
      const server = await sdk.createCodeAgentServer({
        ...fixture(dir, program), appId, env: { SDK_APP_ID: envId },
        runtime: { fetch: async () => new Response(null, { status: 404 }) },
      });
      try { assert.equal(server.token, expected); }
      finally { await server.close(); }
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test(
  "close sends the normal termination signal and waits for Core cleanup",
  { timeout: 12000 },
  async () => {
    const dir = await mkdtemp(join(tmpdir(), "sdk-shutdown-"));
    let server,
      attempts = 0;
    try {
      const cleanup =
        "process.on('SIGTERM',()=>setTimeout(()=>{require('node:fs').writeFileSync('closed','done');process.exit(0)},5200));";
      server = await sdk.createCodeAgentServer({
        ...fixture(dir, cleanup + ready + "setInterval(()=>{},1000)"),
        runtime: {
          fetch: async () => {
            attempts++;
            return new Response(null, { status: 404 });
          },
        },
      });
      const pid = server.pid;
      await server.close();
      assert.equal(attempts, 1);
      assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
      if (process.platform !== "win32") {
        const { readFile } = await import("node:fs/promises");
        assert.equal(await readFile(join(dir, "closed"), "utf8"), "done");
      }
    } finally {
      await server?.close();
      await rm(dir, { recursive: true, force: true });
    }
  },
);

test(
  "Windows credential fallback preserves stored keys on clean and returns input on dual failure",
  { skip: process.platform !== "win32" },
  async () => {
    const { copyFile, readFile } = await import("node:fs/promises");
    const { pathToFileURL } = await import("node:url");
    const dir = await mkdtemp(join(tmpdir(), "sdk-dpapi-fallback-"));
    const previous = process.env.CODEAGENT3_CONFIG_DIR;
    try {
      // Exercise an installation missing the DPAPI module, retaining the real filesystem lock.
      await copyFile(
        new URL("../dist/crypto.js", import.meta.url),
        join(dir, "crypto.mjs"),
      );
      await writeFile(join(dir, "package.json"), '{"type":"module"}');
      const lockModule = new URL("../dist/store-lock.js", import.meta.url).href;
      await writeFile(
        join(dir, "store-lock.js"),
        "export {lockStore} from " + JSON.stringify(lockModule),
      );
      const fallback = await import(
        pathToFileURL(join(dir, "crypto.mjs")).href
      );
      process.env.CODEAGENT3_CONFIG_DIR = dir;
      const text = "sdk-test-fixture";
      const blob = await cryptoUtil.encrypt(text);
      assert.equal(await cryptoUtil.exists(blob), true);
      await assert.rejects(
        fallback.decrypt(blob),
        (error) =>
          error instanceof fallback.CryptoError &&
          error.type === "DECRYPT_FAILED",
      );
      assert.equal(await fallback.exists(blob), false);
      const id = await fallback.encrypt(text);
      assert.notEqual(id, text);
      assert.equal(await fallback.decrypt(id), text);
      const record = join(dir, "secure/images/config-base.png");
      const before = await readFile(record);
      await fallback.clean(id);
      assert.deepEqual(await readFile(record), before);
      process.env.CODEAGENT3_CONFIG_DIR = join(dir, "package.json");
      assert.equal(await fallback.encrypt(text), text);
      await fallback.clean(id);
    } finally {
      if (previous === undefined) delete process.env.CODEAGENT3_CONFIG_DIR;
      else process.env.CODEAGENT3_CONFIG_DIR = previous;
      await rm(dir, { recursive: true, force: true });
    }
  },
);

test("an SSE id containing NUL leaves the previous reconnect cursor intact", async () => {
  const cursors = [];
  const api = await sdk.createCodeAgentFetchClient({
    ...credentials,
    baseUrl: "http://localhost",
    fetch: async (request) => {
      if (request.url.endsWith("/auth/validate")) return Response.json({ success: true });
      cursors.push(request.headers.get("last-event-id"));
      return new Response(cursors.length === 1
        ? "id: good\ndata: one\n\nid: bad\0id\ndata: two\n\n"
        : "data: three\n\n");
    },
  });
  const { stream } = await api.sse.get({
    url: "/event",
    sseMaxRetryAttempts: 2,
    sseSleepFn: async () => {},
  });
  assert.deepEqual(await Array.fromAsync(stream), ["one", "two", "three"]);
  assert.deepEqual(cursors, [null, "good"]);
});

test("oversized startup notifications are discarded through the newline", async () => {
  const { PassThrough } = await import("node:stream");
  const { readStderr } = await import("../dist/process-runtime.js");
  const stream = new PassThrough();
  const seen = [];
  const reader = readStderr(stream, (msg) => seen.push(msg), false);
  const marker = "\x1eKERNEL\x1e";
  stream.write(marker);
  for (let i = 0; i < 100; i++) stream.write("x".repeat(1024));
  assert.equal(reader.tail().length, 4000);
  stream.write(marker + "invalid\n" + marker + "ok\n");
  reader.ready();
  stream.end();
  assert.deepEqual(seen, ["ok"]);
});

test("timed-out adoption waits for exit even when termination delivers a queued ready line", {
  skip: process.platform === "win32", timeout: 3000,
}, async () => {
  const { EventEmitter } = await import("node:events");
  const { PassThrough } = await import("node:stream");
  const child = Object.assign(new EventEmitter(), {
    stdout: new PassThrough(), stderr: new PassThrough(), pid: 123,
    exitCode: null, signalCode: null,
    kill() {
      this.stdout.write(JSON.stringify({type:"codeagent.server.ready",
        base_url:"http://localhost",auth:{token:"test"}}) + "\n");
      setTimeout(() => { this.signalCode = "SIGKILL"; this.emit("exit"); }, 20);
      return true;
    },
  });
  let launches = 0;
  const options = {
    ...fixture(process.cwd(), ""), timeoutMs: 1000,
    runtime: { spawn() { launches++; return child; } },
  };
  sdk.startEarlySpawn(options);
  try {
    await assert.rejects(sdk.createCodeAgentServer({...options, timeoutMs: 10}), sdk.TimeoutError);
    assert.equal(child.signalCode, "SIGKILL");
    assert.equal(launches, 1);
  } finally {
    sdk.killEarlySpawn();
  }
});

test("createCodeAgent preserves the missing Core spawn error", async () => {
  const binaryPath = join(process.cwd(), "missing-launcher-004-core");
  await assert.rejects(sdk.createCodeAgent({
    ...fixture(process.cwd(), ""), ...credentials, binaryPath,
  }), { code: "ENOENT", message: /spawn.*ENOENT/i });
});

test("restart reports the Core exit status and argument diagnostic", async () => {
  const options = {
    ...fixture(process.cwd(), ready + "setInterval(()=>{},1000)"),
    runtime: { fetch: async () => new Response(null, { status: 404 }) },
  };
  const server = await sdk.createCodeAgentServer(options);
  try {
    options.binaryArgs = ["-e", "console.error('unexpected argument --bad');process.exitCode=2", "--"];
    await assert.rejects(server.restart(), {
      exitCode: 2, message: /before ready \(exit code 2\)\nunexpected argument --bad/,
    });
  } finally {
    await server.close();
  }
});

test("early exit drains late stderr without waiting indefinitely for inherited pipes", {
  skip: process.platform === "win32", timeout: 3000,
}, async () => {
  const { EventEmitter } = await import("node:events");
  const { PassThrough } = await import("node:stream");
  const child = Object.assign(new EventEmitter(), {
    stdout: new PassThrough(), stderr: new PassThrough(), pid: 123,
    kill() { return false; },
  });
  await assert.rejects(sdk.createCodeAgentServer({
    ...fixture(process.cwd(), ""),
    runtime: { spawn() {
      setImmediate(() => {
        child.emit("exit", 2, null);
        setImmediate(() => child.stderr.write("late diagnostic"));
      });
      return child;
    } },
  }), /exit code 2\)\nlate diagnostic/);
  assert.ok(child.stderr.destroyed && child.stdout.destroyed);
});
