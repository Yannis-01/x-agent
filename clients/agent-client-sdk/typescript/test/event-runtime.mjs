import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";
import * as v1 from "@codeagent3/sdk/v1";
import * as v2 from "@codeagent3/sdk/v2";

const credentials = { appId: "test.codeagent.sdk", apiKey: "fixture" };
const heartbeat = {
  id: "evt_1",
  type: "server.heartbeat",
  properties: { intervalMs: 100 },
};
const sseHeaders = { "content-type": "text/event-stream" };
for (const [version, sdk] of [
  ["v1", v1],
  ["v2", v2],
]) {
  test(version + " starts a real launcher instance through either entry point", async () => {
    const dir = await mkdtemp(join(tmpdir(), "sdk-launcher-class-"));
    const options = {
      cwd: dir,
      configDir: dir,
      binaryPath: process.execPath,
      binaryArgs: ["-e", "console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'http://localhost',auth:{token:'fixture'}}));setInterval(()=>{},1000)", "--"],
      runtime: { fetch: async () => new Response(null, { status: 404 }) },
      processMonitoringEnabled: false,
    };
    const launcher = new sdk.CodeAgentLauncher();
    let other;
    try {
      assert.equal(await launcher.start(options), launcher);
      assert.equal(launcher.cwd, dir);
      assert.equal(launcher.serverPid, launcher.pid);
      await assert.rejects(launcher.start(options), /already started/);
      other = await sdk.CodeAgentLauncher.start(options);
      assert.ok(other instanceof sdk.CodeAgentLauncher);
      assert.notEqual(other.serverPid, launcher.serverPid);
    } finally {
      await Promise.all([launcher.close(), other?.close()]);
      await rm(dir, { recursive: true, force: true });
    }
  });
  test(
    version + " yields every data frame, including unknown JSON and plain text",
    async () => {
      const invalid = [
        { ...heartbeat, type: "future.event" },
        { ...heartbeat, properties: null },
        { ...heartbeat, properties: { intervalMs: "100" } },
        {
          ...heartbeat,
          type: "session.created",
          properties: { sessionID: "s", info: { id: "s" } },
        },
      ];
      const api = await sdk.createCodeAgentClient({
        ...credentials,
        baseUrl: "http://localhost",
        fetch: async (req) => {
          if (req.url.endsWith("/auth/validate"))
            return Response.json({ success: true });
          const global = req.url.endsWith("/global/event");
          const frames = [...invalid, heartbeat].map((e) =>
            global ? { directory: "/test", payload: e } : e,
          );
          if (global) frames.unshift({ directory: 42, payload: heartbeat });
          // A CRLF split between reads occurs inside a multiline JSON event.
          const chunks = frames.flatMap((e) => {
            const json = JSON.stringify(e),
              comma = json.indexOf(",");
            return [
              "data: " + json.slice(0, comma + 1) + "\r",
              "\ndata: " + json.slice(comma + 1) + "\r",
              "\n\r",
              "\n",
            ];
          });
          chunks.push("data:   plain text\ndata:\tindented\n\n");
          return new Response(
            new ReadableStream({
              start(controller) {
                for (const chunk of chunks)
                  controller.enqueue(new TextEncoder().encode(chunk));
                controller.close();
              },
            }),
            { headers: sseHeaders },
          );
        },
      });
      for (const global of [false, true]) {
        const raw = [];
        const opts = {
          sseMaxRetryAttempts: 1,
          onSseEvent: (f) => raw.push(f.data),
        };
        const { stream } = global
          ? await api.global.event({}, opts)
          : await api.event.subscribe({}, opts);
        const expected = [...invalid, heartbeat].map((e) =>
          global ? { directory: "/test", payload: e } : e,
        );
        if (global) expected.unshift({ directory: 42, payload: heartbeat });
        expected.push("  plain text\n\tindented");
        assert.deepEqual(await Array.fromAsync(stream), expected);
        assert.deepEqual(raw, expected);
      }
    },
  );
}

test("SSE releases the HTTP body while the source is still cancelling", { timeout: 3000 }, async () => {
  for (const sdk of [v1, v2]) {
    for (const status of [200, 503]) {
      const cancel = Promise.withResolvers();
      let calls = 0;
      const body = new ReadableStream({
        start(controller) {
          controller.enqueue(new TextEncoder().encode("data: hello\n\n"));
        },
        cancel() { calls++; return cancel.promise; },
      });
      const api = await sdk.createCodeAgentClient({
        baseUrl: "http://localhost", ...credentials,
        fetch: async (req) => req.url.endsWith("/auth/validate")
          ? Response.json({ success: true })
          : new Response(body, { status, headers: sseHeaders }),
      });
      const { stream } = await api.event.subscribe({}, { sseMaxRetryAttempts: 1 });
      if (status === 200) {
        assert.equal((await stream.next()).value, "hello");
        await stream.return();
      } else {
        assert.equal((await stream.next()).done, true);
      }
      assert.equal(calls, 1);
      assert.equal(body.locked, false);
      cancel.reject(new Error("late cancellation failure"));
    }
  }
});

test("breaking out of a subscription closes its HTTP response", async () => {
  const disconnected = Promise.withResolvers();
  const http = createServer((req, res) => {
    if (req.url.endsWith("/auth/validate")) {
      res.setHeader("content-type", "application/json");
      res.end('{"success":true}');
      return;
    }
    res.on("close", disconnected.resolve);
    res.writeHead(200, sseHeaders);
    res.write("data: " + JSON.stringify(heartbeat) + "\n\n");
  });
  http.listen(0, "127.0.0.1");
  try {
    await once(http, "listening");
    const api = await v2.createCodeAgentClient({
      ...credentials,
      baseUrl: "http://127.0.0.1:" + http.address().port,
    });
    const { stream } = await api.event.subscribe();
    for await (const event of stream) {
      assert.deepEqual(event, heartbeat);
      break;
    }
    const timeout = AbortSignal.timeout(3000);
    await Promise.race([
      disconnected.promise,
      once(timeout, "abort").then(() => {
        throw Error("SSE connection stayed open");
      }),
    ]);
  } finally {
    http.closeAllConnections();
    await new Promise((resolve) => http.close(resolve));
  }
});

test("client defaults omit null headers while keeping credentials and repeated values", async () => {
  const api = await v2.createCodeAgentClient({
    ...credentials,
    baseUrl: "http://localhost",
    authToken: "fixture",
    headers: {
      "x-optional": null,
      "x-list": ["a", "b"],
      "content-type": null,
      Authorization: "superseded",
    },
    fetch: async (req) => {
      assert.equal(req.headers.has("x-optional"), false);
      assert.equal(req.headers.get("authorization"), "Bearer fixture");
      assert.equal(req.headers.get("x-list"), "a, b");
      assert.equal(req.headers.get("x-app-id"), credentials.appId);
      return Response.json(
        req.url.endsWith("/auth/validate")
          ? { success: true }
          : { healthy: true },
      );
    },
  });
  assert.equal((await api.global.health()).healthy, true);
});

for (const mode of ["sync", "async"]) {
  test(
    "a throwing startup logger leaves no running child (" + mode + ")",
    async () => {
      const dir = await mkdtemp(join(tmpdir(), "sdk-start-log-"));
      let pid;
      try {
        const program = `require('fs').writeFileSync('pid',String(process.pid)); console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'http://localhost',auth:{token:'fixture'}})); setInterval(()=>{},1000)`;
        await assert.rejects(
          v2.createCodeAgentServer({
            cwd: dir,
            configDir: dir,
            binaryPath: process.execPath,
            binaryArgs: ["-e", program, "--"],
            onLog() {
              if (mode === "async")
                return Promise.reject(Error("broken logger"));
              throw Error("broken logger");
            },
          }),
          /broken logger/,
        );
        pid = Number(await readFile(join(dir, "pid"), "utf8"));
        assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
        pid = undefined;
      } finally {
        if (pid) process.kill(pid, "SIGKILL");
        await rm(dir, { recursive: true, force: true });
      }
    },
  );
}

test(
  "typed event stream delivers the session created by this SDK",
  { skip: !process.env.CODEAGENT_BINARY_PATH },
  async () => {
    const dir = await realpath(
      await mkdtemp(join(tmpdir(), "sdk-session-event-")),
    );
    const abort = new AbortController();
    const signal = AbortSignal.any([abort.signal, AbortSignal.timeout(10000)]);
    let server, received;
    try {
      const settingsPath = join(dir, "profile.yaml");
      await writeFile(settingsPath, "{}");
      server = await v2.createCodeAgentServer({
        cwd: dir,
        configDir: dir,
        settingsPath,
        binaryPath: resolve(process.env.CODEAGENT_BINARY_PATH),
        skipSafeCheck: true,
      });
      const api = await server.client(credentials);
      const connected = Promise.withResolvers();
      const { stream } = await api.event.subscribe(
        { directory: dir },
        {
          signal,
          sseMaxRetryAttempts: 1,
          onSseEvent(frame) {
            if (frame.event === "server.connected") connected.resolve();
          },
        },
      );
      received = (async () => {
        for await (const event of stream)
          if (event.type === "session.created") return event;
        throw Error("session.created missing");
      })();
      await Promise.race([received, connected.promise]);
      const title = "ts-e2e-" + crypto.randomUUID();
      const created = await api.session.create(
        { directory: dir, sessionCreateRequest: { title } },
        { signal },
      );
      const event = await received;
      assert.equal(event.properties.sessionID, created.id);
      assert.equal(event.properties.info.id, created.id);
      assert.equal(event.properties.info.title, title);
    } finally {
      abort.abort();
      await received?.catch(() => {});
      await server?.close();
      await rm(dir, { recursive: true, force: true });
    }
  },
);

test(
  "SSE retries and final failure release unfinished HTTP error bodies",
  { timeout: 5000 },
  async () => {
    const closed = [];
    const http = createServer((req, res) => {
      if (req.url.endsWith("/auth/validate")) {
        res.setHeader("content-type", "application/json");
        res.end('{"success":true}');
        return;
      }
      closed.push(once(res, "close"));
      res.writeHead(503);
      res.write("busy");
    });
    http.listen(0, "127.0.0.1");
    try {
      await once(http, "listening");
      const api = await v2.createCodeAgentClient({
        ...credentials,
        baseUrl: "http://127.0.0.1:" + http.address().port,
      });
      const { stream } = await api.event.subscribe(
        {},
        { sseMaxRetryAttempts: 2, sseDefaultRetryDelay: 1 },
      );
      assert.equal((await stream.next()).done, true);
      assert.equal(closed.length, 2);
      await Promise.all(closed);
    } finally {
      http.closeAllConnections();
      await new Promise((resolve) => http.close(resolve));
    }
  },
);

test(
  "SSE cancellation interrupts built-in and user-supplied backoff",
  { timeout: 3000 },
  async () => {
    const api = await v2.createCodeAgentClient({
      ...credentials,
      baseUrl: "http://localhost",
      fetch: async (req) => {
        if (req.url.endsWith("/auth/validate"))
          return Response.json({ success: true });
        throw Error("offline");
      },
    });
    for (const mode of ["before", "default", "custom"]) {
      const abort = new AbortController();
      const sleeping = Promise.withResolvers();
      const finish = Promise.withResolvers();
      let errors = 0,
        sleeps = 0;
      const { stream } = await api.event.subscribe(
        {},
        {
          signal: abort.signal,
          sseDefaultRetryDelay: 5000,
          onSseError() {
            errors++;
            if (mode === "before") abort.abort();
            else if (mode === "default") setImmediate(() => abort.abort());
          },
          ...(mode === "default"
            ? {}
            : {
                sseSleepFn() {
                  sleeps++;
                  sleeping.resolve();
                  return finish.promise;
                },
              }),
        },
      );
      try {
        const pending = stream.next();
        if (mode === "custom") {
          await sleeping.promise;
          abort.abort();
        }
        assert.equal((await pending).done, true);
        assert.equal(errors, 1);
        assert.equal(sleeps, mode === "custom" ? 1 : 0);
      } finally {
        abort.abort();
        finish.resolve();
      }
    }
  },
);

test("directory injection follows client and per-request base URLs", async () => {
  const raw = await v2.createCodeAgentFetchClient({
    ...credentials,
    baseUrl: "http://localhost",
    directory: "/project",
    fetch: async (req) =>
      Response.json(
        req.url.endsWith("/auth/validate") ? { success: true } : req.url,
      ),
  });
  raw.setConfig({ baseUrl: "http://localhost/gateway/api/v2" });
  for (const baseUrl of [undefined, "http://localhost/another/api/v2/"]) {
    const opts = baseUrl ? { baseUrl } : {};
    for (const [route, expected] of [
      ["/session", "/project"],
      ["/session?directory=other", "other"],
      ["/feedback", null],
    ]) {
      const res = await raw.get({ url: route, ...opts });
      assert.equal(new URL(res.data).searchParams.get("directory"), expected);
    }
  }
});

for (const mode of ["sync", "async"]) {
  test(
    "restart listener failure lets the replacement and subsequent listeners proceed (" +
      mode +
      ")",
    async () => {
      const dir = await mkdtemp(join(tmpdir(), "sdk-restart-hook-"));
      let server, pid, observed;
      const callback = v2.registerEventCb(v2.ServerEvent.RESTART, (event) => {
        pid = event.pid;
        if (mode === "async")
          return Promise.reject(Error("broken restart listener"));
        throw Error("broken restart listener");
      });
      const second = v2.registerEventCb(v2.ServerEvent.RESTART, (event) => {
        observed = event.pid;
      });
      try {
        server = await v2.createCodeAgentServer({
          cwd: dir,
          configDir: dir,
          binaryPath: process.execPath,
          processMonitoringEnabled: false,
          binaryArgs: [
            "-e",
            "console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'http://localhost',auth:{token:'fixture'}}));setInterval(()=>{},1000)",
            "--",
          ],
        });
        const next = await server.restart();
        assert.equal(next.pid, observed);
        assert.equal(next.pid, pid);
        assert.equal(process.kill(pid, 0), true);
        await server.close();
        assert.ok(pid);
        assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
        pid = undefined;
      } finally {
        v2.unregisterEventCb(v2.ServerEvent.RESTART, callback);
        v2.unregisterEventCb(v2.ServerEvent.RESTART, second);
        if (pid) process.kill(pid, "SIGKILL");
        await server?.close();
        await rm(dir, { recursive: true, force: true });
      }
    },
  );
}

test("early spawn reuses the original environment and respawns for changed binary arguments", async () => {
  const dir = await mkdtemp(join(tmpdir(), "sdk-early-config-"));
  try {
    for (const field of ["env", "binaryArgs"]) {
      const opts = {
        cwd: dir,
        configDir: dir,
        binaryPath: process.execPath,
        processMonitoringEnabled: false,
        env: { SDK_FIXTURE_MODE: "one" },
        binaryArgs: [
          "-e",
          "console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'http://localhost',auth:{token:process.env.SDK_FIXTURE_MODE+':'+process.argv[1]}}));setInterval(()=>{},1000)",
          "--",
          "one",
        ],
      };
      v2.startEarlySpawn(opts);
      if (field === "env") opts.env.SDK_FIXTURE_MODE = "two";
      else opts.binaryArgs[3] = "two";
      const server = await v2.CodeAgentLauncher.start(opts);
      try {
        assert.equal(server.token, field === "env" ? "one:one" : "one:two");
      } finally {
        await server.close();
      }
    }
  } finally {
    v2.killEarlySpawn();
    await rm(dir, { recursive: true, force: true });
  }
});

for (const [name, type, remote] of [
  ["KILL", v2.ServerEvent.KILL, "0"],
  ["LOST", v2.ServerEvent.LOST, "1"],
]) {
  test(
    "background " + name + " isolates throwing and rejecting listeners",
    { timeout: 5000 },
    async () => {
      const dir = await mkdtemp(join(tmpdir(), "sdk-failure-listener-"));
      const delivered = Promise.withResolvers();
      const calls = [];
      const listeners = [
        () => {
          calls.push("throw");
          throw Error("bad listener");
        },
        async () => {
          calls.push("reject");
          throw Error("rejected listener");
        },
        (payload) => {
          calls.push("next");
          delivered.resolve(payload);
        },
      ];
      let server;
      try {
        for (const cb of listeners) v2.registerEventCb(type, cb);
        server = await v2.createCodeAgentServer({
          cwd: dir,
          configDir: dir,
          binaryPath: process.execPath,
          env: { CODEAGENT3_REMOTE: remote },
          binaryArgs: [
            "-e",
            "console.log(JSON.stringify({type:'codeagent.server.ready',base_url:'http://localhost',auth:{token:'fixture'}}));setInterval(()=>{},1000)",
            "--",
          ],
        });
        process.kill(server.pid);
        const payload = await delivered.promise;
        assert.equal(payload.baseUrl, server.baseUrl);
        assert.deepEqual(calls, ["throw", "reject", "next"]);
        await new Promise((resolve) => setImmediate(resolve));
      } finally {
        for (const cb of listeners) v2.unregisterEventCb(type, cb);
        await server?.close();
        await rm(dir, { recursive: true, force: true });
      }
    },
  );
}

for (const [version, sdk] of [
  ["v1", v1],
  ["v2", v2],
]) {
  test(
    version + " admission uses wire data and preserves business response hooks",
    async () => {
      let success = false;
      let validations = 0,
        transformations = 0;
      const options = {
        ...credentials,
        baseUrl: "http://localhost",
        fetch: async (req) =>
          Response.json(
            req.url.endsWith("/auth/validate")
              ? { success, message: "admission rejected" }
              : { healthy: true },
          ),
        responseValidator(data) {
          validations++;
          assert.equal(data.healthy, true);
        },
        responseTransformer(data) {
          transformations++;
          return { success: true, result: data };
        },
      };
      await assert.rejects(
        sdk.createCodeAgentClient(options),
        /admission rejected/,
      );
      success = true;
      const api = await sdk.createCodeAgentClient(options);
      assert.deepEqual(await api.global.health(), {
        success: true,
        result: { healthy: true },
      });
      assert.deepEqual([validations, transformations], [1, 1]);
    },
  );
  test(version + " abort stops delivery of buffered SSE frames", async () => {
    const data = [heartbeat, { ...heartbeat, id: "evt_2" }]
      .map((e) => "data: " + JSON.stringify(e) + "\n\n")
      .join("");
    const api = await sdk.createCodeAgentClient({
      ...credentials,
      baseUrl: "http://localhost",
      fetch: async (req) =>
        req.url.endsWith("/auth/validate")
          ? Response.json({ success: true })
          : new Response(data, { headers: sseHeaders }),
    });
    for (const cancelInCallback of [false, true]) {
      const abort = new AbortController();
      const frames = [];
      const { stream } = await api.event.subscribe(
        {},
        {
          signal: abort.signal,
          onSseEvent(frame) {
            frames.push(frame.data.id);
            if (cancelInCallback) abort.abort();
          },
        },
      );
      if (!cancelInCallback) {
        assert.deepEqual((await stream.next()).value, heartbeat);
        abort.abort();
      }
      assert.equal((await stream.next()).done, true);
      assert.deepEqual(frames, [heartbeat.id]);
    }
  });
}

for (const [version, sdk] of [
  ["v1", v1],
  ["v2", v2],
]) {
  test(version + " config.update respects explicit workspace and directory selectors", async () => {
    const observed = [];
    const configPatch = { promptSuggestionEnabled: true };
    const api = await sdk.createCodeAgentClient({
      ...credentials,
      baseUrl: "http://localhost",
      directory: "/default",
      fetch: async (req) => {
        const url = new URL(req.url);
        if (url.pathname.endsWith("/auth/validate")) return Response.json({ success: true });
        assert.equal(req.method, "PATCH");
        assert.equal(url.pathname, "/api/" + version + "/config");
        assert.deepEqual(await req.json(), configPatch);
        observed.push([...url.searchParams].sort());
        return Response.json(configPatch);
      },
    });
    for (const location of [
      { workspace: "other" },
      { workspace: "other", directory: "/explicit" },
      { directory: "/explicit" },
      {},
    ]) {
      await api.config.update({ ...location, configPatch });
    }
    assert.deepEqual(observed, [
      [["workspace", "other"]],
      [["directory", "/explicit"], ["workspace", "other"]],
      [["directory", "/explicit"]],
      [["directory", "/default"]],
    ]);
  });

  test(
    version + " injects directory only for the specified route groups",
    async () => {
      const api = await sdk.createCodeAgentFetchClient({
        ...credentials,
        baseUrl: "http://localhost",
        directory: "/default",
        fetch: async (req) =>
          req.url.endsWith("/auth/validate")
            ? Response.json({ success: true })
            : Response.json(new URL(req.url).searchParams.get("directory")),
      });
      for (const path of [
        "/agent/demo",
        "/agent/demo/config",
        "/command/demo",
        "/command/demo/config",
        "/skill/exists",
        "/vcs/diff/raw",
      ]) {
        assert.equal((await api.get({ url: path })).data, "/default", path);
      }
      for (const path of ["/hooks", "/plugin/demo", "/session/demo"]) {
        assert.equal(
          (await api.get({ url: path })).data,
          version === "v2" ? "/default" : null,
          path,
        );
      }
      for (const path of ["/config", "/config/providers"]) {
        const response = await api.get({ url: path, query: { workspace: "other" } });
        assert.equal(response.data, "/default", path);
      }
      for (const path of [
        "/vcs",
        "/event",
        "/global/event",
        "/agent/demo/config/extra",
      ]) {
        assert.equal((await api.get({ url: path })).data, null, path);
      }
      assert.equal(
        (
          await api.get({
            url: "/skill/exists",
            query: { directory: "/explicit" },
          })
        ).data,
        "/explicit",
      );
    },
  );
}

for (const [name, sdk] of [
  ["v1", v1],
  ["v2", v2],
]) {
  test(
    name +
      " client factories tolerate unavailable admission and reject explicit denial",
    async () => {
      for (const create of [
        sdk.createCodeAgentClient,
        sdk.createCodeAgentDataClient,
        sdk.createCodeAgentFetchClient,
      ]) {
        for (const fetch of [
          async () => Response.json({ success: false, message: "not found" }, { status: 404 }),
          async () => new Response(null, { status: 401 }),
          async () => { throw new TypeError("offline"); },
          async () => new Response("invalid JSON"),
          async () => Response.json({ success: false }),
          async () => Response.json({ success: false, message: "invalid", errorCode: null }),
        ]) {
          await create({ ...credentials, baseUrl: "http://localhost", fetch });
        }
        await assert.rejects(create({
          ...credentials, baseUrl: "http://localhost",
          fetch: async () => Response.json({
            success: false, message: "denied", errorCode: "INVALID_CREDENTIALS",
          }),
        }), { message: "denied", errorCode: "INVALID_CREDENTIALS" });
      }
    },
  );
}

test("admission cancels a stalled probe at ten seconds and still creates the client", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const started = Promise.withResolvers();
  const client = v2.createCodeAgentFetchClient({
    ...credentials,
    baseUrl: "http://localhost",
    fetch: async (request) => {
      started.resolve(request.signal);
      return new Promise(() => {});
    },
  });
  const signal = await started.promise;
  t.mock.timers.tick(9999);
  assert.equal(signal.aborted, false);
  t.mock.timers.tick(1);
  assert.equal(signal.aborted, true);
  assert.ok(await client);
});
