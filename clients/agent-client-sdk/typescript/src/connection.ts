import { execFile } from "node:child_process";
import { mkdir, mkdtemp } from "node:fs/promises";
import { isIP } from "node:net";
import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";
import { promisify } from "node:util";
import { getSdkAppId, getSdkApiKey } from "./client.js";
import { resolveBundledCodeAgentRuntime } from "./launcher.js";
import { createCodeAgent, createCodeAgentClient } from "./v2/index.js";

type Local = { binaryPath?: string; configDir?: string };
export type ConnectionOptions = {
  directory?: string;
  appId?: string;
  apiKey?: string;
} & (
  | (Local & { mode?: "shared" | "standalone" })
  | { mode: "attach"; baseUrl: string; authToken: string }
);

function dataRoot(dir = process.env.CODEAGENT3_CONFIG_DIR) {
  if (dir === undefined) {
    const base =
      process.platform === "win32" ? process.env.LOCALAPPDATA :
      process.platform === "darwin" ? join(homedir(), "Library/Application Support") :
      process.env.XDG_DATA_HOME || join(homedir(), ".local/share");
    if (!base) throw Error("Missing local data directory");
    dir = join(base, "codeagent", "resident");
  }
  if (!isAbsolute(dir)) throw Error("configDir must be absolute");
  return dir;
}

async function discover(binary: string, root: string, refresh: boolean) {
  try {
    const { stdout } = await promisify(execFile)(
      binary,
      [refresh ? "resident-refresh" : "resident-connect", "--data-dir", root],
      { timeout: refresh ? 10_000 : 40_000, maxBuffer: 4096, windowsHide: true },
    );
    const grant = JSON.parse(stdout);
    const { address, token, instance_id, expiry } = grant;
    const parts = typeof address === "string" && /^(127\.[\d.]+|\[::1\]):(\d+)$/.exec(address);
    const validId = (s: unknown): s is string =>
      typeof s === "string" && /^[a-fA-F0-9]{64}$/.test(s);
    if (
      grant.protocol === 1 && parts && (parts[1] === "[::1]" || isIP(parts[1]) === 4) &&
      Number(parts[2]) > 0 && Number(parts[2]) <= 65535 &&
      validId(token) && validId(instance_id) &&
      Number.isSafeInteger(expiry) && expiry * 1000 > Date.now()
    )
      return { origin: new URL("http://" + address).origin, token, instance_id, expiry: Number(expiry) };
  } catch {
    // execFile errors may contain the credential-bearing stdout.
  }
  throw Error("Shared host discovery failed");
}

/** The shared and attached modes do not own a server. */
export async function connect(options: ConnectionOptions = {}) {
  const credentials = {
    appId: options.appId ?? getSdkAppId(),
    apiKey: options.apiKey ?? getSdkApiKey(),
    directory: options.directory,
  };
  if (!credentials.appId || !credentials.apiKey) throw Error("Missing SDK credentials");
  const controller = new AbortController();
  const close = async () => controller.abort();
  if (options.mode === "attach") {
    if (!options.baseUrl || !options.authToken || "binaryPath" in options || "configDir" in options)
      throw Error("attach requires only an explicit endpoint and credentials");
    const client = await createCodeAgentClient({
      ...credentials, baseUrl: options.baseUrl, authToken: options.authToken,
      redirect: "error", signal: controller.signal,
    });
    try {
      const health = await client.global.health({
        signal: AbortSignal.timeout(10_000), redirect: "error", throwOnError: true,
      });
      if (!health.healthy) throw Error("Unhealthy endpoint");
    } catch {
      controller.abort();
      throw Error("Attached endpoint is unavailable");
    }
    return { client, close };
  }
  if ("baseUrl" in options || "authToken" in options ||
      (options.mode !== undefined && !["shared", "standalone"].includes(options.mode)))
    throw Error("Use attach for an explicit endpoint");
  const root = dataRoot(options.configDir);
  const binary = options.binaryPath ?? resolveBundledCodeAgentRuntime();
  if (!isAbsolute(binary)) throw Error("binaryPath must be absolute");
  if (options.mode === "standalone") {
    const runs = join(root, "runs");
    await mkdir(root, { recursive: true, mode: 0o700 });
    await mkdir(runs, { recursive: true, mode: 0o700 });
    const app = await createCodeAgent({
      ...credentials,
      binaryPath: binary,
      configDir: await mkdtemp(join(runs, "sdk-")),
      cwd: options.directory ?? process.cwd(),
    });
    return { client: app.client, close: () => app.server.close() };
  }
  let grant = await discover(binary, root, false);
  let renewal: Promise<typeof grant> | undefined;
  const localFetch: typeof fetch = async (input, init) => {
    const request = new Request(input, init);
    if (new URL(request.url).origin !== grant.origin)
      throw Error("Shared host origin changed");
    if (grant.expiry * 1000 <= Date.now() + 5000) {
      renewal ??= discover(binary, root, true).finally(() => { renewal = undefined; });
      const next = await renewal;
      if (next.origin !== grant.origin || next.instance_id !== grant.instance_id)
        throw Error("Shared host restarted; reconnect explicitly");
      grant = next;
    }
    request.headers.set("authorization", "Bearer " + grant.token);
    return fetch(request, { redirect: "error" });
  };
  const hello = await localFetch(grant.origin + "/api/v1/host/handshake", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ protocol_range: "v1.0" }),
    signal: AbortSignal.timeout(10_000),
  });
  if (hello.status === 404 || hello.status === 405) {
    await hello.body?.cancel();
    const ready = await localFetch(grant.origin + "/api/v2/global/health", {
      signal: AbortSignal.timeout(10_000),
    });
    await ready.body?.cancel();
    if (!ready.ok) throw Error("Legacy shared host is not ready");
  } else if (hello.status !== 200 || (await hello.json()).negotiated_protocol !== "v1.0") {
    throw Error("Incompatible shared host");
  }
  const client = await createCodeAgentClient({
    ...credentials, baseUrl: grant.origin, fetch: localFetch, signal: controller.signal,
  });
  return { client, close };
}
