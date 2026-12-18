import assert from "node:assert/strict";
import { test } from "node:test";
import { mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { tmpdir } from "node:os";
import * as v1 from "@codeagent3/sdk";
import * as v2 from "@codeagent3/sdk/v2";

for (const [version, sdk] of [
  ["v1", v1],
  ["v2", v2],
]) {
  test(version + " sends credentials and decodes responses", async () => {
    const options = {
      appId: "app",
      apiKey: "key",
      authToken: "test-token",
      baseUrl: "http://localhost",
      directory: "/project",
      fetch: async (req) => {
        const url = new URL(req.url);
        assert.equal(req.headers.get("authorization"), "Bearer test-token");
        assert.equal(req.headers.get("x-app-id"), "app");
        if (url.pathname.endsWith("/auth/validate")) {
          assert.deepEqual(await req.json(), { appId: "app", apiKey: "key" });
          return Response.json({ success: true });
        }
        if (url.pathname.endsWith("/session")) {
          assert.equal(
            url.searchParams.get("directory"),
            version === "v2" ? "/project" : null,
          );
          return Response.json([]);
        }
        assert.equal(url.pathname, "/api/" + version + "/global/health");
        return Response.json({ healthy: true, version: "fixture" });
      },
    };
    const client = await sdk.createCodeAgentClient(options);
    assert.equal((await client.global.health()).healthy, true);
    const raw = await sdk.createCodeAgentFetchClient(options);
    assert.deepEqual((await raw.get({ url: "/session" })).data, []);
  });
}
test(
  "Core starts, serves both versions, and exits",
  { skip: !process.env.CODEAGENT_BINARY_PATH },
  async () => {
    const dir = await realpath(await mkdtemp(join(tmpdir(), "codeagent-ts-")));
    try {
      const settingsPath = join(dir, "profile.yaml");
      await writeFile(settingsPath, "{}");
      const server = await v2.createCodeAgentServer({
        cwd: dir,
        configDir: dir,
        settingsPath,
        skipSafeCheck: true,
        binaryPath: resolve(process.env.CODEAGENT_BINARY_PATH),
      });
      try {
        for (const sdk of [v1, v2]) {
          const credentials = { appId: "test.codeagent.sdk", apiKey: "fixture-key" };
          const api = await sdk.createCodeAgentClient({
            baseUrl: server.url,
            authToken: server.token,
            ...credentials,
          });
          const validation = await api.auth.validate(
            { validateRequest: credentials },
            { responseStyle: "fields", throwOnError: false },
          );
          assert.equal(validation.response.status, 404);
          assert.equal(validation.error.error.error_code, "server.route_not_found");
          assert.equal((await api.global.health()).healthy, true);
          if (sdk === v2) {
            const abort = new AbortController();
            let frame;
            const { stream } = await api.event.subscribe(
              {},
              {
                signal: AbortSignal.any([
                  abort.signal,
                  AbortSignal.timeout(5000),
                ]),
                sseMaxRetryAttempts: 1,
                onSseEvent: (event) => {
                  frame = event;
                  abort.abort();
                },
              },
            );
            try {
              const first = await stream.next();
              assert.equal(frame.event, "server.connected");
              assert.equal(frame.data.type, frame.event);
              assert.equal(typeof frame.data.id, "string");
              assert.equal(typeof frame.data.properties.epoch, "string");
              assert.equal(first.done, true);
            } finally {
              abort.abort();
              await stream.return();
            }
          }
        }
      } finally {
        await server.close();
      }
      assert.throws(() => process.kill(server.pid, 0), { code: "ESRCH" });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  },
);
test("event subscription sends the directory and yields SDK events", async () => {
  const event = {
    id: "fixture",
    type: "server.heartbeat",
    properties: { intervalMs: 1000 },
  };
  const client = await v2.createCodeAgentClient({
    baseUrl: "http://localhost",
    directory: "/workspace",
    appId: "app",
    apiKey: "key",
    fetch: async (req) => {
      if (new URL(req.url).pathname.endsWith("/auth/validate"))
        return Response.json({ success: true });
      assert.equal(
        new URL(req.url).searchParams.get("directory"),
        "/workspace",
      );
      return new Response("data: " + JSON.stringify(event) + "\n\n", {
        headers: { "content-type": "text/event-stream" },
      });
    },
  });
  const { stream } = await client.event.subscribe({ directory: "/workspace" });
  const first = await stream.next();
  assert.deepEqual(first.value, event);
  await stream.return();
});
test("data client returns undefined on HTTP errors while strict client rejects", async () => {
  const options = {
    baseUrl: "http://localhost",
    appId: "app",
    apiKey: "key",
    fetch: async (req) =>
      new URL(req.url).pathname.endsWith("/auth/validate")
        ? Response.json({ success: true })
        : Response.json({ error: "missing" }, { status: 404 }),
  };
  assert.equal(
    await (await v2.createCodeAgentDataClient(options)).global.health(),
    undefined,
  );
  await assert.rejects(
    (await v2.createCodeAgentClient(options)).global.health(),
    { error: "missing" },
  );
});

test(
  "prestarted Core can be adopted and restarted with cooldown",
  { skip: !process.env.CODEAGENT_BINARY_PATH },
  async () => {
    const dir = await realpath(await mkdtemp(join(tmpdir(), "codeagent-ts-")));
    try {
      const settingsPath = join(dir, "profile.yaml");
      await writeFile(settingsPath, "{}");
      const options = {
        appId: "test.sdk",
        apiKey: "fixture",
        cwd: dir,
        configDir: dir,
        settingsPath,
        skipSafeCheck: true,
        binaryPath: resolve(process.env.CODEAGENT_BINARY_PATH),
      };
      v2.startEarlySpawn(options);
      const first = await v2.CodeAgentLauncher.start(options);
      let next;
      let restarted;
      const listener = v2.registerEventCb(v2.ServerEvent.RESTART, (event) => {
        restarted = event;
      });
      try {
        const oldPid = first.pid;
        next = await first.restart();
        assert.ok(next);
        assert.notEqual(oldPid, next.pid);
        assert.equal(first.pid, next.pid);
        assert.equal(
          (await (await first.client()).global.health()).healthy,
          true,
        );
        assert.deepEqual(restarted, {
          baseUrl: next.baseUrl,
          url: next.url,
          pid: next.pid,
          configDir: dir,
          token: next.token,
        });
        assert.equal(await next.restart(), null);
        assert.equal(
          (await (await next.client()).global.health()).healthy,
          true,
        );
      } finally {
        v2.unregisterEventCb(v2.ServerEvent.RESTART, listener);
        await next?.close();
        await first.close();
      }
    } finally {
      v2.killEarlySpawn();
      await rm(dir, { recursive: true, force: true });
    }
  },
);

test("credential macros override environment defaults", () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "MACRO");
  try {
    globalThis.MACRO = {
      SDK_APP_ID: "injected.app",
      SDK_API_KEY: "injected-key",
    };
    assert.equal(v2.getSdkAppId(), "injected.app");
    assert.equal(v2.getSdkApiKey(), "injected-key");
  } finally {
    if (previous) Object.defineProperty(globalThis, "MACRO", previous);
    else delete globalThis.MACRO;
  }
});
test("resource constructors and raw clients preserve their response styles", async () => {
  const options = {
    baseUrl: "http://localhost",
    appId: "app",
    apiKey: "key",
    fetch: async (req) =>
      new URL(req.url).pathname.endsWith("/auth/validate")
        ? Response.json({ success: true })
        : Response.json({ healthy: true }),
  };
  const raw = await v2.createCodeAgentFetchClient(options);
  const typed = new v2.CodeAgentApiV2({ client: raw });
  assert.deepEqual(await typed.global.health(), { healthy: true });
  const fields = await raw.get({ url: "/global/health" });
  assert.equal(fields.response.status, 200);
  assert.deepEqual(fields.data, { healthy: true });
});

test(
  "launcher reports local exit and remote loss, and passes credentials to custom factories",
  {
    skip: !process.env.CODEAGENT_BINARY_PATH,
    timeout: 20000,
  },
  async () => {
    const dir = await realpath(await mkdtemp(join(tmpdir(), "codeagent-ts-")));
    try {
      const settingsPath = join(dir, "profile.yaml");
      await writeFile(settingsPath, "{}");
      for (const remote of [false, true]) {
        const server = await v2.CodeAgentLauncher.start(
          {
            cwd: dir,
            configDir: dir,
            settingsPath,
            skipSafeCheck: true,
            env: { CODEAGENT3_REMOTE: remote ? "1" : "0" },
            binaryPath: resolve(process.env.CODEAGENT_BINARY_PATH),
          },
          remote
            ? async (opts) => ({
                authorized: !!opts.authToken,
                appId: opts.appId,
              })
            : undefined,
        );
        server.setClientFactory(async (opts) => ({
          authorized: opts.authToken === server.token,
          appId: opts.appId,
        }));
        const event = remote ? v2.ServerEvent.LOST : v2.ServerEvent.KILL;
        let listener;
        try {
          assert.deepEqual(
            await server.client({ appId: "caller", apiKey: "fixture" }),
            { authorized: true, appId: "caller" },
          );
          const notified = new Promise((resolve) => {
            listener = v2.registerEventCb(event, resolve);
          });
          process.kill(server.pid);
          const payload = await notified;
          if (remote) assert.deepEqual(payload, { baseUrl: server.baseUrl });
          else {
            assert.equal(payload.pid, server.pid);
            assert.equal(payload.errorCode, "server.kill");
          }
        } finally {
          if (listener) v2.unregisterEventCb(event, listener);
          await server.close();
        }
      }
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  },
);

for (const [sdk, Api] of [
  [v1, v1.CodeAgentApi],
  [v2, v2.CodeAgentApiV2],
]) {
  test(
    Api.name + " honours resource defaults and per-call HTTP style",
    async () => {
      let success = false;
      const options = {
        baseUrl: "http://localhost",
        appId: "app",
        apiKey: "key",
        fetch: async (req) =>
          new URL(req.url).pathname.endsWith("/auth/validate")
            ? Response.json({ success: true })
            : success
              ? Response.json({ healthy: true })
              : Response.json({ error: "missing" }, { status: 404 }),
      };
      const raw = await sdk.createCodeAgentFetchClient(options);
      const resource = new Api({ client: raw });
      await assert.rejects(resource.global.health(), { error: "missing" });
      const data = await sdk.createCodeAgentDataClient(options);
      assert.equal(await data.global.health(), undefined);
      assert.equal(
        (await data.global.health({ responseStyle: "fields" })).response.status,
        404,
      );
      await assert.rejects(data.global.health({ throwOnError: true }), {
        error: "missing",
      });
      success = true;
      assert.equal(
        (await resource.global.health({ responseStyle: "fields" })).data
          .healthy,
        true,
      );
      assert.equal(
        (await raw.get({ url: "/global/health", responseStyle: "data" }))
          .healthy,
        true,
      );
    },
  );
  test(
    Api.name + " yields transport frames and business events in order",
    async () => {
      const event = {
        id: "1",
        type: "server.heartbeat",
        properties: { intervalMs: 30000 },
      };
      const options = {
        baseUrl: "http://localhost",
        appId: "app",
        apiKey: "key",
        fetch: async (req) => {
          const path = new URL(req.url).pathname;
          if (path.endsWith("/auth/validate"))
            return Response.json({ success: true });
          const body = path.endsWith("/global/event")
            ? { directory: "/project", payload: event }
            : event;
          return new Response(
            'event: server.connected\ndata: {"epoch":"test"}\n\nevent: server.heartbeat\ndata: ' +
              JSON.stringify(body) +
              "\n\n",
            { headers: { "content-type": "text/event-stream" } },
          );
        },
      };
      const typed = await sdk.createCodeAgentClient(options);
      for (const global of [false, true]) {
        const frames = [];
        const opts = { onSseEvent: (f) => frames.push(f) };
        const { stream } = global
          ? await typed.global.event({}, opts)
          : await typed.event.subscribe({}, opts);
        assert.deepEqual((await stream.next()).value, { epoch: "test" });
        assert.deepEqual(
          (await stream.next()).value,
          global ? { directory: "/project", payload: event } : event,
        );
        assert.deepEqual(frames[0].data, { epoch: "test" });
        await stream.return();
      }
      const raw = await sdk.createCodeAgentFetchClient(options);
      const { stream } = await raw.sse.get({ url: "/event" });
      assert.deepEqual((await stream.next()).value, { epoch: "test" });
      await stream.return();
    },
  );
}

for (const [sdk, Api] of [
  [v1, v1.CodeAgentApi],
  [v2, v2.CodeAgentApiV2],
]) {
  test(
    Api.name +
      " reflects default style, custom parsers, network failures and explicit error policy",
    async () => {
      let fail = false;
      const failure = new TypeError("fixture network failure");
      const options = {
        baseUrl: "http://localhost",
        appId: "app",
        apiKey: "key",
        fetch: async (req) => {
          if (new URL(req.url).pathname.endsWith("/auth/validate"))
            return Response.json({ success: true });
          if (fail) throw failure;
          return Response.json({ healthy: true });
        },
      };
      const raw = await sdk.createCodeAgentFetchClient({
        ...options,
        responseStyle: "data",
      });
      assert.deepEqual(await raw.get({ url: "/global/health" }), {
        healthy: true,
      });
      const client = await sdk.createCodeAgentClient({
        ...options,
        parseAs: "text",
      });
      assert.equal(await client.global.health(), '{"healthy":true}');
      assert.deepEqual(await client.global.health({ parseAs: "json" }), {
        healthy: true,
      });
      const bytes = (
        await client.global.health({
          parseAs: "arrayBuffer",
          responseStyle: "fields",
        })
      ).data;
      assert.equal(new TextDecoder().decode(bytes), '{"healthy":true}');
      fail = true;
      let observed;
      raw.interceptors.error.use((err, response) => {
        observed = { err, response };
        return err;
      });
      const fields = await raw.get({
        url: "/global/health",
        responseStyle: "fields",
      });
      assert.deepEqual(observed, { err: failure, response: undefined });
      assert.equal(fields.response, undefined);
      assert.equal(fields.error, failure);
      await assert.rejects(
        raw.get({
          url: "/global/health",
          responseStyle: "data",
          throwOnError: true,
        }),
        (e) => e === failure,
      );
      assert.equal(
        await new Api({
          client: raw,
          defaultThrowOnError: false,
        }).global.health(),
        undefined,
      );
    },
  );
}

for (const sdk of [v1, v2]) {
  test(`${sdk === v1 ? "v1" : "v2"} retains configured policies across absent and undefined options`, async () => {
    let status = 200;
    const options = {
      baseUrl: "http://localhost",
      appId: "app",
      apiKey: "key",
      fetch: async (req) =>
        new URL(req.url).pathname.endsWith("/auth/validate")
          ? Response.json({ success: true })
          : Response.json({ healthy: true }, { status }),
    };
    const raw = await sdk.createCodeAgentFetchClient({
      ...options,
      parseAs: "text",
      responseStyle: "data",
      throwOnError: true,
    });
    const cleared = {
      parseAs: undefined,
      responseStyle: undefined,
      throwOnError: undefined,
    };
    raw.setConfig(cleared);
    assert.equal(
      await raw.get({ url: "/global/health", ...cleared }),
      '{"healthy":true}',
    );
    const soft = await sdk.createCodeAgentDataClient(options);
    assert.deepEqual(await soft.global.health({ client: raw, ...cleared }), {
      healthy: true,
    });
    assert.equal(
      await soft.global.health({ parseAs: "text" }),
      '{"healthy":true}',
    );
    status = 404;
    assert.equal(
      await soft.global.health({ client: raw, ...cleared }),
      undefined,
    );
    await assert.rejects(raw.get({ url: "/global/health", ...cleared }));
  });
}

test("documented runtime exports resolve through each package entry", async () => {
  const shared = [
    "createCodeAgentClient",
    "createCodeAgentDataClient",
    "createCodeAgentFetchClient",
    "CodeAgentLauncher",
    "createCodeAgentServer",
    "createCodeAgent",
    "startEarlySpawn",
    "killEarlySpawn",
    "TimeoutError",
    "resolveBundledCodeAgentRuntime",
    "bundledCodeAgentRuntimeName",
    "checkRuntimeVersion",
    "registerEventCb",
    "unregisterEventCb",
    "buildKillPayload",
    "setBugLogUploadProvider",
    "hasBugLogUploadProvider",
    "uploadBugLog",
  ];
  const entries = [
    "", "/v1", "/v1/client", "/v1/server", "/v2", "/v2/client", "/v2/server",
  ].map((path) => {
    const specifier = "@codeagent3/sdk" + path;
    const js = fileURLToPath(import.meta.resolve(specifier));
    return { specifier, path, declaration: js.replace(/\.js$/, ".d.ts") };
  });
  const { default: ts } = await import("typescript");
  const program = ts.createProgram(entries.map((entry) => entry.declaration), {
    module: ts.ModuleKind.NodeNext,
  });
  const checker = program.getTypeChecker();
  for (const { specifier, path, declaration } of entries) {
    const sdk = await import(specifier);
    const module = checker.getSymbolAtLocation(program.getSourceFile(declaration));
    const declared = new Set(checker.getExportsOfModule(module).map((symbol) => symbol.name));
    for (const internal of [
      "notifyListeners", "log", "systemRuntime", "processEnv", "readStderr",
      "diagnostic", "lockStore", "waitForSseRetry", "HttpResult", "ParseAs",
      "Style", "RuntimeLauncher", "Factory", "ServerHandle",
    ]) {
      assert.ok(!(internal in sdk), specifier + " exports " + internal);
      assert.ok(!declared.has(internal), specifier + " declares " + internal);
    }
    for (const name of ["encrypt", "decrypt", "clean", "exists"]) {
      assert.equal(typeof sdk[name], "function");
      assert.equal(sdk.cryptoUtil[name], sdk[name]);
      assert.ok(declared.has(name));
    }
    assert.equal(typeof sdk.setLogger, "function");
    assert.equal(sdk.setLogger, v1.setLogger);
    assert.ok(declared.has("setLogger"));
    assert.equal(sdk.CryptoError, v1.CryptoError);
    assert.ok(declared.has("CryptoError") && declared.has("cryptoUtil"));
    const extra = path.startsWith("/v2")
      ? ["CodeAgentApiV2", "getSdkAppId", "getSdkApiKey"]
      : ["CodeAgentApi", "createCodeAgentApi", "createCodeAgentFetchConfig"];
    if (path === "")
      extra.push(
        "createCodeAgentClientV2",
        "createCodeAgentDataClientV2",
        "createCodeAgentFetchClientV2",
        "CodeAgentApiV2",
        "isAssistantMessage",
        "isUserMessage",
      );
    for (const fn of [...shared, ...extra])
      assert.equal(typeof sdk[fn], "function", path + " " + fn);
    assert.equal(sdk.ServerEvent.LOST, 2);
    assert.equal(sdk.KnownBugType.CRASH, "崩溃");
    const err = new sdk.TimeoutError("timeout", "code", "detail");
    assert.ok(err instanceof Error);
    assert.deepEqual(
      [err.name, err.message, err.code, err.detail],
      ["TimeoutError", "timeout", "code", "detail"],
    );
  }
  for (const path of ["package.json", "openapi.json"]) {
    const { default: json } = await import("@codeagent3/sdk/" + path, {
      with: { type: "json" },
    });
    assert.ok(
      path === "package.json"
        ? json.name === "@codeagent3/sdk"
        : json.paths["/global/health"],
    );
  }
});

for (const [version, sdk] of [
  ["v1", v1],
  ["v2", v2],
]) {
  test(
    version + " body operations preserve request header formats and overrides",
    async () => {
      let sent;
      const client = await sdk.createCodeAgentClient({
        baseUrl: "http://localhost",
        appId: "app",
        apiKey: "fixture",
        headers: { "x-trace": "client", "x-default": "base" },
        fetch: async (request) => {
          sent = request.headers;
          if (!request.url.endsWith("/auth/validate"))
            assert.deepEqual(await request.json(), {});
          return Response.json({ success: true });
        },
      });
      for (const headers of [
        new Headers({
          "X-Trace": "operation",
          "content-type": "application/vnd.example+json",
        }),
        [
          ["X-Trace", "operation"],
          ["Content-Type", "application/vnd.example+json"],
        ],
        {
          "X-Trace": "operation",
          "content-type": "application/vnd.example+json",
          "x-delete": null,
        },
      ]) {
        await client.session.create({ sessionCreateRequest: {} }, { headers });
        assert.equal(sent.get("x-trace"), "operation");
        assert.equal(sent.get("x-default"), "base");
        assert.equal(sent.get("content-type"), "application/vnd.example+json");
        assert.equal(sent.has("0"), false);
        assert.equal(sent.has("x-delete"), false);
      }
    },
  );
  test(
    version +
      " HTTP and network error interceptors transform in registration order",
    async () => {
      const offline = Error("offline");
      let network = false;
      const raw = await sdk.createCodeAgentFetchClient({
        baseUrl: "http://localhost",
        appId: "app",
        apiKey: "fixture",
        fetch: async (req) => {
          if (req.url.endsWith("/auth/validate"))
            return Response.json({ success: true });
          if (network) throw offline;
          return Response.json({ code: "original" }, { status: 422 });
        },
      });
      const normalized = { code: "normalized" };
      let visited = 0;
      raw.interceptors.error.use(async (error, response) => {
        if (network) {
          assert.equal(error, offline);
          assert.equal(response, undefined);
        } else {
          assert.deepEqual(error, { code: "original" });
          assert.equal(response.status, 422);
        }
        return normalized;
      });
      raw.interceptors.error.use((error) => {
        assert.equal(error, normalized);
        visited++;
        return 0;
      });
      for (network of [false, true]) {
        assert.equal((await raw.get({ url: "/session" })).error, 0);
        await assert.rejects(
          raw.get({ url: "/session", throwOnError: true }),
          (v) => v === 0,
        );
      }
      assert.equal(visited, 4);
    },
  );
}
