import { finished } from "node:stream/promises";
import {
  type LaunchProcess,
  systemRuntime,
  processEnv,
  readStderr,
  diagnostic,
} from "./process-runtime.js";
import { sdkVersion, userAgent } from "./http-policy.js";
import type { CodeAgentFetchClient } from "./client.js";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { isDeepStrictEqual } from "node:util";
import {
  buildKillPayload,
  notifyListeners,
  type HealthProbe,
  log,
  ServerEvent,
  type LogCallback,
} from "./support.js";
import { type CodeAgentClientOptions } from "./client.js";
export interface CodeAgentServerOptions {
  cwd: string;
  configDir: string;
  binaryPath?: string;
  binaryArgs?: string[];
  env?: NodeJS.ProcessEnv;
  host?: string;
  port?: number;
  timeoutMs?: number;
  processMonitoringEnabled?: boolean;
  skipSafeCheck?: boolean;
  settingsPath?: string;
  onLog?: LogCallback;
  forwardStderr?: boolean;
  onKernelNotification?: (line: string) => void;
  runtime?: Partial<typeof systemRuntime>;
  directory?: string;
  appId?: string;
  apiKey?: string;
}
export type CodeAgentLauncherOptions = CodeAgentServerOptions;
export const bundledCodeAgentRuntimeName = (platform = process.platform) =>
  platform === "win32" ? "codeagentcli.exe" : "codeagentcli";
const require = createRequire(import.meta.url);
export function resolveBundledCodeAgentRuntime() {
  if (process.env.CODEAGENT_BINARY_PATH) {
    if (!existsSync(process.env.CODEAGENT_BINARY_PATH))
      throw Error("CODEAGENT_BINARY_PATH does not point to an existing binary");
    return process.env.CODEAGENT_BINARY_PATH;
  }
  const name = bundledCodeAgentRuntimeName();
  for (const pkg of [
    "@codeagent3/runtime-" + process.platform + "-" + process.arch,
    "@codeagent3/runtime-all",
  ]) {
    try {
      const root = dirname(require.resolve(pkg + "/package.json"));
      for (const f of [
        pkg.endsWith("runtime-all")
          ? join(root, process.platform + "-" + process.arch, name)
          : join(root, name),
        join(root, "bin", name),
        join(root, "bin", process.platform + "-" + process.arch, name),
      ])
        if (existsSync(f)) return f;
    } catch {}
  }
  const root = dirname(require.resolve("../package.json"));
  for (const path of [join(root, "dist", "bin", name), join(root, "bin", name)]) {
    if (existsSync(path)) return path;
  }
  throw new Error(
    "Set CODEAGENT_BINARY_PATH, install the platform runtime or @codeagent3/runtime-all, or provide the binary in the SDK bin directory",
  );
}
export async function checkRuntimeVersion() {
  const platformKey = process.platform + "-" + process.arch;
  if (!["win32-x64", "linux-x64", "linux-arm64"].includes(platformKey)) return;
  for (const pkg of [
    "@codeagent3/runtime-" + platformKey,
    "@codeagent3/runtime-all",
  ]) {
    let version: string;
    try {
      version = require(pkg + "/package.json").version;
    } catch {
      continue;
    }
    if (version && version !== sdkVersion)
      console.warn(
        `[codeagent3/sdk] Version mismatch: SDK v${sdkVersion} vs runtime v${version} (${pkg}). Consider aligning versions to avoid compatibility issues.`,
      );
    return;
  }
}
class ServerRuntimeError extends Error {
  constructor(
    message: string,
    readonly code?: string,
    readonly detail?: string,
  ) {
    super(message);
    this.name = new.target.name;
  }
}
export class TimeoutError extends ServerRuntimeError {}
export type Factory<T> = (options: ClientFactoryOptions) => Promise<T>;
type ClientFactoryOptions = { directory?: string } & Pick<
  CodeAgentClientOptions,
  "baseUrl" | "directory" | "appId" | "apiKey"
> & { authToken: string };
type Overrides = { appId?: string; apiKey?: string };
function readyTimeout(options: CodeAgentServerOptions) {
  const env =
    options.env?.CODEAGENT3_SERVER_READY_TIMEOUT_MS ??
    process.env.CODEAGENT3_SERVER_READY_TIMEOUT_MS;
  return (
    [Number(env), options.timeoutMs].find(
      (n): n is number =>
        typeof n === "number" &&
        Number.isSafeInteger(n) &&
        n > 0 &&
        n <= 2147483647,
    ) ?? 120000
  );
}
function validateConfigDir(configDir: unknown) {
  if (typeof configDir !== "string") {
    throw Object.assign(new TypeError("configDir must be a string"), {
      code: "ERR_INVALID_ARG_TYPE",
    });
  }
}

async function launch(options: CodeAgentServerOptions, signal?: AbortSignal) {
  const args = [
    ...(options.binaryArgs ?? []),
    "serve",
    "--host",
    options.host ?? "127.0.0.1",
    "--port",
    String(options.port ?? 0),
    "--config-dir",
    options.configDir,
  ];
  if (options.settingsPath) args.push("--settings", options.settingsPath);
  if (options.skipSafeCheck) args.push("--skip-safe-check");
  const binary = options.binaryPath ?? resolveBundledCodeAgentRuntime();
  const runtime = { ...systemRuntime, ...options.runtime };
  const warnJob = () =>
    diagnostic(
      options.onLog ?? log,
      "warn",
      "Windows job protection unavailable",
    );
  const jobs =
    process.platform === "win32"
      ? await import("./windows-job.js").catch(() => {
          warnJob();
          return undefined;
        })
      : undefined;
  const env = processEnv(binary, options.cwd, options.configDir, options.env);
  if (options.appId && !env.SDK_APP_ID) env.SDK_APP_ID = options.appId;
  signal?.throwIfAborted();
  const timeout = readyTimeout(options);
  const deadline = Date.now() + timeout;
  let managed: Awaited<ReturnType<NonNullable<typeof jobs>["spawnInJob"]>> | undefined;
  if (jobs) {
    try {
      managed = await jobs.spawnInJob(
        runtime.spawn, binary, args, options.cwd, env, Math.min(5000, timeout), signal,
      );
    } catch {
      signal?.throwIfAborted();
      if (Date.now() >= deadline) throw new TimeoutError("Core readiness timed out");
      warnJob();
    }
  }
  const child: LaunchProcess = managed?.child ?? runtime.spawn(binary, args, {
    cwd: options.cwd, env, windowsHide: true, stdio: ["ignore", "pipe", "pipe"],
  });
  let corePid = managed ? undefined : child.pid;
  const abort = () => {
    child.kill("SIGKILL");
  };
  process.once("exit", abort);
  signal?.addEventListener("abort", abort, { once: true });
  if (signal?.aborted) abort();
  const stderr = readStderr(
    child.stderr,
    options.onKernelNotification,
    options.forwardStderr,
  );
  let receivedReady = false;
  let ended = false;
  const exited = new Promise<void>((resolve) => {
    const finish = async () => {
      if (ended) return;
      ended = true;
      process.off("exit", abort);
      signal?.removeEventListener("abort", abort);
      if (!receivedReady && child.pid) {
        // Exit can precede the last diagnostic or host frame. Descendants may keep pipes open.
        const drain = new AbortController();
        const timer = setTimeout(() => drain.abort(), 200);
        await Promise.allSettled([child.stdout, child.stderr].map((stream) =>
          finished(stream, { writable: false, cleanup: true, signal: drain.signal }),
        ));
        clearTimeout(timer);
      }
      child.stdout.destroy();
      child.stderr.destroy();
      await managed?.release();
      resolve();
    };
    child.once("exit", finish);
    child.once("error", () => {
      if (!child.pid) finish();
    });
  });
  const lines = createInterface({ input: child.stdout });
  try {
    const ready = await new Promise<{
      url: string;
      token: string;
      inspectorUrl?: string;
      proxyUrl?: string;
    }>((resolve, reject) => {
      const timer = setTimeout(
        () =>
          reject(
            new TimeoutError(
              "Core readiness timed out" +
                (stderr.tail() ? "\n" + stderr.tail() : ""),
            ),
          ),
        Math.max(1, deadline - Date.now()),
      );
      const finish = () => clearTimeout(timer);
      child.once("error", (e) => {
        finish();
        reject(e);
      });
      child.once("exit", (code, signal) => {
        finish();
        if (receivedReady) return;
        void exited.then(() => {
          const status = signal ? `signal ${signal}` : `exit code ${code}`;
          const tail = stderr.tail();
          reject(Object.assign(
            new Error(`Core exited before ready (${status})` + (tail ? "\n" + tail : "")),
            { exitCode: code, signal },
          ));
        });
      });
      lines.on("line", (line) => {
        let msg;
        try {
          msg = JSON.parse(line);
        } catch {
          return;
        }
        if (managed && corePid === undefined) {
          if (typeof msg?.jobSpawnError === "string") {
            finish();
            const code = msg.jobSpawnError;
            reject(Object.assign(new Error(`spawn ${binary} ${code}`), { code, path: binary }));
            return;
          }
          if (Number.isSafeInteger(msg?.jobCorePid) && msg.jobCorePid > 0) corePid = msg.jobCorePid;
          return;
        }
        if (
          !ended && msg?.type === "codeagent.server.ready" &&
          typeof msg.base_url === "string" &&
          msg.base_url.trim().length > 0 &&
          typeof msg.auth?.token === "string" &&
          msg.auth.token.length > 0
        ) {
          receivedReady = true;
          finish();
          resolve({
            url: msg.base_url,
            token: msg.auth.token,
            inspectorUrl:
              typeof msg.inspector_url === "string"
                ? msg.inspector_url
                : undefined,
            proxyUrl:
              typeof msg.proxy_url === "string" ? msg.proxy_url : undefined,
          });
        }
      });
    });
    stderr.ready();
    return { child, pid: corePid!, exited, runtime, ...ready };
  } catch (e) {
    child.kill("SIGKILL");
    await exited;
    throw e;
  } finally {
    lines.close();
    child.stdout.resume();
  }
}
type Running = Awaited<ReturnType<typeof launch>>;
let early:
  | {
      options: CodeAgentServerOptions;
      run: Promise<Running>;
      abort: AbortController;
    }
  | undefined;
function compatible(a: CodeAgentServerOptions, b: CodeAgentServerOptions) {
  const keys = [
    "cwd",
    "configDir",
    "binaryPath",
    "binaryArgs",
    "settingsPath",
    "skipSafeCheck",
    "appId",
  ] as const;
  return launchEnvAppId(a) === launchEnvAppId(b) &&
    keys.every((key) => isDeepStrictEqual(a[key], b[key]));
}
function launchEnvAppId(options: CodeAgentServerOptions) {
  return options.env && "SDK_APP_ID" in options.env
    ? options.env.SDK_APP_ID
    : process.env.SDK_APP_ID;
}
const shutdownGraceMs = 5000;

async function stop(r: Running) {
  if (r.child.exitCode !== null || r.child.signalCode !== null) return r.exited;
  try {
    const response = await r.runtime.fetch(
      new URL(r.url.replace(/\/+$/, "") + "/api/v1/server/shutdown"),
      {
        method: "POST",
        headers: {
          authorization: "Bearer " + r.token,
          "user-agent": userAgent,
        },
        redirect: "error",
        signal: AbortSignal.timeout(2000),
      },
    );
    void response.body?.cancel().catch(() => {});
    if (response.ok) {
      const grace = new AbortController();
      try {
        await Promise.race([r.exited, systemRuntime.sleep(shutdownGraceMs, grace.signal)]);
      } finally {
        grace.abort();
      }
    }
  } catch {
    /* Older Core versions exit via process termination. */
  }
  if (r.child.exitCode === null && r.child.signalCode === null) r.child.kill();
  await r.exited;
}
export function killEarlySpawn() {
  const old = early;
  early = undefined;
  old?.abort.abort();
}
export function startEarlySpawn(options: CodeAgentServerOptions) {
  validateConfigDir(options.configDir);
  if (early) return;
  const abort = new AbortController();
  const snapshot = { ...options };
  snapshot.env = { ...options.env, SDK_APP_ID: launchEnvAppId(options) };
  if (options.binaryArgs) snapshot.binaryArgs = [...options.binaryArgs];
  const run = launch(snapshot, abort.signal);
  early = { options: snapshot, run, abort };
  void run.then(
    () => diagnostic(options.onLog ?? log, "info", "Early Core launch ready"),
    () => {
      if (early?.run === run) early = undefined;
      diagnostic(options.onLog ?? log, "warn", "Early Core launch failed");
    },
  );
}
async function monitor(
  r: Running,
  signal: AbortSignal,
  onFailure: (type: "network" | "http" | "unknown") => void,
  logger: LogCallback,
  stateChanged: (probe: HealthProbe) => void,
) {
  let lastHealthy = r.runtime.now(),
    failures = 0;
  while (!signal.aborted) {
    const interval = failures === 0 ? 30000 : failures === 1 ? 60000 : 90000;
    try {
      await r.runtime.sleep(interval, signal);
    } catch {
      return;
    }
    const controller = new AbortController();
    const abort = () => controller.abort(signal.reason);
    signal.addEventListener("abort", abort, { once: true });
    if (signal.aborted) {
      signal.removeEventListener("abort", abort);
      return;
    }
    const deadline = setTimeout(
      () =>
        controller.abort(
          new DOMException("Health probe timed out", "TimeoutError"),
        ),
      140000,
    );
    const started = r.runtime.now();
    let healthy = false;
    let cause: "network" | "http" | "unknown" = "network";
    try {
      const response = await r.runtime.fetch(r.url + "/api/v2/global/health", {
        redirect: "manual",
        headers: {
          authorization: "Bearer " + r.token,
          "user-agent": userAgent,
        },
        signal: controller.signal,
      });
      await response.body?.cancel();
      healthy = response.status >= 200 && response.status < 400;
      cause = "http";
    } catch (error) {
      if (signal.aborted) return;
      if (
        (error as Error)?.name === "TimeoutError" ||
        controller.signal.reason?.name === "TimeoutError"
      )
        cause = "unknown";
    } finally {
      clearTimeout(deadline);
      signal.removeEventListener("abort", abort);
    }
    if (signal.aborted) return;
    const previousFailures = failures;
    const now = r.runtime.now();
    failures = healthy ? 0 : failures + 1;
    if (healthy) lastHealthy = now;
    const dead =
      failures >= 3 &&
      (!r.runtime.alive(r.pid) || now - lastHealthy >= 600000);
    const probe: HealthProbe = Object.freeze({
      state: dead ? "DEAD" : healthy ? "NORMAL" : "ACCELERATE",
      consecutiveFailures: failures,
      durationMs: Math.max(0, now - started),
      ...(healthy ? {} : { errorType: cause }),
    });
    diagnostic(
      logger,
      dead ? "error" : healthy ? "info" : "warn",
      "Core health probe completed",
      probe,
    );
    if (dead || (previousFailures === 0) !== (failures === 0))
      stateChanged(probe);
    if (dead) {
      onFailure(cause);
      return;
    }
  }
}
export interface ServerConnection<T, D> {
  readonly url: string;
  readonly baseUrl: string;
  readonly token: string;
  readonly configDir: string;
  readonly pid: number;
  readonly inspectorUrl?: string;
  readonly proxyUrl?: string;
  client(options?: Overrides): Promise<T>;
  dataClient(options?: Overrides): Promise<D>;
  fetchClient(options?: Overrides): Promise<CodeAgentFetchClient>;
  onStateChange(listener: (probe: HealthProbe) => void): () => void;
  close(): Promise<void>;
  restart(): Promise<ServerConnection<T, D> | null>;
}
export interface ServerHandle<T, D, FactoryResult extends T = T>
  extends ServerConnection<T, D>, Pick<RuntimeLauncher<T, D>, "cwd" | "serverPid"> {
  setClientFactory: (factory: Factory<FactoryResult>) => void;
  restart(): Promise<ServerHandle<T, D, FactoryResult> | null>;
}
async function prepare(
  options: CodeAgentServerOptions,
  signal: AbortSignal,
): Promise<Running> {
  const cached = early;
  early = undefined;
  let running: Running | undefined;
  if (cached) {
    if (compatible(options, cached.options)) {
      const cancel = () => cached.abort.abort();
      signal.addEventListener("abort", cancel, { once: true });
      let expired = false;
      const timer = setTimeout(() => {
        expired = true;
        cached.abort.abort();
      }, readyTimeout(options));
      try {
        const prepared = await cached.run;
        if (cached.abort.signal.aborted) {
          await prepared.exited;
        } else if (
          prepared.child.exitCode === null &&
          prepared.child.signalCode === null
        )
          running = prepared;
      } catch (error) {
        signal.throwIfAborted();
        if (expired)
          throw new TimeoutError(
            "Core readiness timed out",
            undefined,
            String(error),
          );
      } finally {
        signal.removeEventListener("abort", cancel);
        clearTimeout(timer);
      }
      signal.throwIfAborted();
      if (expired) throw new TimeoutError("Core readiness timed out");
    } else {
      cached.abort.abort();
      await cached.run.then(
        (r) => r.exited,
        () => {},
      );
    }
  }
  return running ?? launch(options, signal);
}

export abstract class RuntimeLauncher<C, D> {
  private active?: Running;
  private launchOptions?: CodeAgentServerOptions;
  protected constructor(
    private factory: Factory<C>,
    private readonly data: Factory<D>,
    private readonly raw: Factory<CodeAgentFetchClient>,
  ) {}

  private get running(): Running {
    if (!this.active) throw new Error("Core has not started");
    return this.active;
  }
  private get options(): CodeAgentServerOptions {
    if (!this.launchOptions) throw new Error("Core has not started");
    return this.launchOptions;
  }

  async start(options: CodeAgentServerOptions): Promise<this> {
    if (this.closed || this.launchOptions)
      throw new Error("Launcher already started or closed");
    validateConfigDir(options.configDir);
    this.launchOptions = options;
    const abort = new AbortController();
    const run = prepare(options, abort.signal);
    this.pendingLaunch = { abort, run };
    try {
      const running = await run.finally(() => {
        this.pendingLaunch = undefined;
      });
      if (this.closed) {
        running.child.kill("SIGKILL");
        await running.exited;
        throw new Error("Launcher closed during startup");
      }
      this.active = running;
      this.startMonitoring();
      await (options.onLog ?? log)("info", "CodeAgent server ready");
      if (this.closed) throw new Error("Launcher closed during startup");
      return this;
    } catch (error) {
      await this.close();
      throw error;
    }
  }
  private stateListeners = new Set<(probe: HealthProbe) => void>();
  onStateChange(listener: (probe: HealthProbe) => void) {
    this.stateListeners.add(listener);
    return () => {
      this.stateListeners.delete(listener);
    };
  }
  private startMonitoring() {
    const { options, running } = this;
    const { signal } = this.monitoring;
    if (options.processMonitoringEnabled !== false) {
      const failed = (reason: import("./support.js").KillReason) => {
        if (signal.aborted) return;
        this.monitoring.abort();
        const remote =
          options.env?.CODEAGENT3_REMOTE ?? process.env.CODEAGENT3_REMOTE;
        if (remote === "1" || remote === "true")
          notifyListeners(ServerEvent.LOST, { baseUrl: this.baseUrl });
        else
          notifyListeners(ServerEvent.KILL, buildKillPayload(reason, this));
      };
      running.child.once("exit", (code, signal) =>
        failed({ type: "process_exit", code, signal: signal ?? null }),
      );
      running.child.once("error", (error) =>
        failed({
          type: "process_error",
          message: error.message,
          code: (error as NodeJS.ErrnoException).code,
        }),
      );
      void monitor(
        running,
        signal,
        (errorType) => failed({ type: "health", errorType }),
        options.onLog ?? log,
        (probe) => {
          for (const listener of [...this.stateListeners]) {
            try {
              void Promise.resolve(listener(probe)).catch(() => {});
            } catch {}
          }
        },
      );
    }
  }
  private monitoring = new AbortController();
  private lastRestart = -Infinity;
  private restarting = false;
  private failures = 0;
  private stopping?: Promise<void>;
  private pendingLaunch?: { abort: AbortController; run: Promise<Running> };
  private closed = false;
  get pid() {
    return this.running.pid;
  }
  get serverPid() {
    return this.pid;
  }
  get url() {
    return this.running.url;
  }
  get inspectorUrl() {
    return this.running.inspectorUrl;
  }
  get proxyUrl() {
    return this.running.proxyUrl;
  }
  get baseUrl() {
    return this.url;
  }
  get token() {
    return this.running.token;
  }
  get cwd() {
    return this.options.cwd;
  }
  get configDir() {
    return this.options.configDir;
  }

  setClientFactory(factory: Factory<C>) {
    this.factory = factory;
  }
  private credentials(
    overrides: Overrides = {},
    connection: Pick<Running, "url" | "token"> = this.running,
  ): ClientFactoryOptions {
    if (this.closed) throw new Error("CodeAgent server is closed");
    const appId = overrides.appId ?? this.options.appId,
      apiKey = overrides.apiKey ?? this.options.apiKey;
    if (!appId || !apiKey)
      throw new Error(
        "appId and apiKey are required. Provide them either when creating the server or when calling server.client({ appId, apiKey })",
      );
    return {
      baseUrl: connection.url,
      authToken: connection.token,
      directory: this.options.directory,
      appId,
      apiKey,
    };
  }
  async client(options?: Overrides) {
    return this.factory(this.credentials(options));
  }
  async fetchClient(options?: Overrides) {
    return this.raw(this.credentials(options));
  }
  async dataClient(options?: Overrides) {
    return this.data(this.credentials(options));
  }
  private restartEvent(): import("./support.js").RestartEvent {
    const {
      url,
      baseUrl,
      token,
      pid,
      configDir,
      cwd,
      inspectorUrl,
      proxyUrl,
    } = this;
    const snapshot = { url, baseUrl, token, pid, configDir };
    const generation = this.monitoring;
    const current = () => this.monitoring === generation;
    const credentials = (options?: Overrides) =>
      this.credentials(options, snapshot);
    let factory = this.factory;

    const owner = this;
    const handle: ServerHandle<C, D> = {
      ...snapshot,
      cwd,
      serverPid: pid,
      inspectorUrl,
      proxyUrl,
      async client(options) {
        return (current() ? owner.factory : factory)(credentials(options));
      },
      async dataClient(options) {
        return owner.data(credentials(options));
      },
      async fetchClient(options) {
        return owner.raw(credentials(options));
      },
      setClientFactory(next) {
        factory = next;
        if (current()) owner.setClientFactory(next);
      },
      async close() {
        if (current()) await owner.close();
      },
      async restart() {
        return current() ? owner.restart() : null;
      },
      onStateChange(listener) {
        if (generation.signal.aborted) return () => {};
        const remove = owner.onStateChange((probe) => listener(probe));
        generation.signal.addEventListener("abort", remove, { once: true });
        return () => {
          generation.signal.removeEventListener("abort", remove);
          remove();
        };
      },
    };
    // Preserve the five enumerable wire fields for consumers that serialize events.
    for (const key of Object.keys(handle)) {
      if (!Object.hasOwn(snapshot, key))
        Object.defineProperty(handle, key, { enumerable: false });
    }
    return handle;
  }
  async close() {
    this.closed = true;
    this.stateListeners.clear();
    this.monitoring.abort();
    const pending = this.pendingLaunch;
    pending?.abort.abort();
    if (this.active) await (this.stopping ??= stop(this.active));
    if (pending)
      await pending.run.then(
        (r) => r.exited,
        () => {},
      );
  }
  async restart(): Promise<this | null> {
    if (this.closed || !this.active) return null;
    validateConfigDir(this.options.configDir);
    if (this.running.runtime.now() - this.lastRestart < 60000) {
      diagnostic(
        this.options.onLog ?? log,
        "warn",
        "Core restart is in cooldown",
      );
      return null;
    }
    if (this.restarting) throw new Error("Restart already in progress");
    if (this.failures >= 5) {
      diagnostic(
        this.options.onLog ?? log,
        "error",
        "Core restart retry limit reached",
      );
      return null;
    }
    this.restarting = true;
    try {
      this.monitoring.abort();
      await (this.stopping ??= stop(this.running));
      if (this.closed) return null;
      const abort = new AbortController();
      const run = Promise.resolve().then(() =>
        launch(this.options, abort.signal),
      );
      this.pendingLaunch = { abort, run };
      let replacement: Running;
      try {
        replacement = await run;
      } catch (error) {
        if (this.closed) return null;
        throw error;
      } finally {
        this.pendingLaunch = undefined;
      }
      if (this.closed) {
        await replacement.exited;
        return null;
      }
      this.active = replacement;
      this.stopping = undefined;
      this.monitoring = new AbortController();
      this.startMonitoring();
      try {
        await (this.options.onLog ?? log)("info", "CodeAgent server ready");
      } catch (error) {
        this.monitoring.abort();
        await (this.stopping ??= stop(replacement));
        throw error;
      }
      if (this.closed) return null;
      this.lastRestart = replacement.runtime.now();
      this.failures = 0;
      notifyListeners(ServerEvent.RESTART, this.restartEvent());
      return this.closed ? null : this;
    } catch (error) {
      this.failures++;
      throw error;
    } finally {
      this.restarting = false;
    }
  }
}
