import { userAgent, usesDirectory, persistentRequest } from "./http-policy.js";
import type { ParseAs, Style } from "./http-types.js";
import {
  createClient,
  type Client,
  type Config,
} from "./v2/gen/client/index.js";

export type { Config as CodeAgentFetchClientConfig } from "./v2/gen/client/index.js";
export type CodeAgentFetchClient<
  S extends Style = "fields",
  T extends boolean = false,
  P extends ParseAs = "auto",
> = Omit<Client<S, T, P>, "setConfig"> & {
  setConfig: (
    config: Config & { responseStyle?: S; throwOnError?: T; parseAs?: P },
  ) => Config;
};
export type CodeAgentApiOptions<P extends ParseAs = ParseAs> = Omit<
  CodeAgentClientOptions<P>,
  "appId" | "apiKey"
> & {
  appId?: string;
  apiKey?: string;
};
export type CodeAgentFetchClientOptions = Config & {
  baseUrl?: string;
  appId: string;
  apiKey: string;
  authToken?: string;
  directory?: string | (() => string);
};
export type CodeAgentClientOptions<P extends ParseAs = ParseAs> =
  CodeAgentFetchClientOptions & { parseAs?: P; baseUrl: string };
export type CodeAgentDataClientOptions<P extends ParseAs = ParseAs> = Omit<
  CodeAgentClientOptions<P>,
  "throwOnError" | "responseStyle"
>;
type CredentialMacros = { SDK_APP_ID?: string; SDK_API_KEY?: string };
declare const MACRO: CredentialMacros;
function injected(read: () => string | undefined) {
  // Bundlers replace individual MACRO members. In plain Node the identifier may be absent.
  try {
    return read();
  } catch (error) {
    if (!(error instanceof ReferenceError)) throw error;
  }
}
export const getSdkAppId = () =>
  injected(() => MACRO.SDK_APP_ID) ||
  (globalThis as { MACRO?: CredentialMacros }).MACRO?.SDK_APP_ID ||
  process.env.SDK_APP_ID ||
  "com.huawei.devmind.codebot.apibot";
export const getSdkApiKey = () =>
  injected(() => MACRO.SDK_API_KEY) ||
  (globalThis as { MACRO?: CredentialMacros }).MACRO?.SDK_API_KEY ||
  process.env.SDK_API_KEY ||
  "fake-api-key";

export function transport(
  version: string,
  options: CodeAgentFetchClientOptions,
) {
  const { appId, apiKey, authToken, directory, baseUrl, ...config } = options;
  const base = new URL(baseUrl || "http://127.0.0.1:4096");
  if (
    !["http:", "https:"].includes(base.protocol) ||
    base.search ||
    base.hash ||
    base.username ||
    base.password
  )
    throw new TypeError("Invalid server base URL");
  base.pathname = base.pathname.replace(/\/+$/, "");
  if (!base.pathname.endsWith("/api/" + version))
    base.pathname = base.pathname.replace(/\/$/, "") + "/api/" + version;
  const client = createClient({
    ...config,
    baseUrl: base.href,
  });
  const headers = new Headers({ "user-agent": userAgent });
  if (appId) headers.set("x-app-id", appId);
  if (authToken) headers.set("authorization", "Bearer " + authToken);
  client.setConfig({ headers });
  {
    client.interceptors.request.use((request, options) => {
      const url = new URL(request.url);
      const requestBase = new URL(
        typeof options.baseUrl === "string" ? options.baseUrl : "/",
        url,
      );
      const prefix = requestBase.pathname.replace(/\/+$/, "");
      if (
        url.origin !== requestBase.origin ||
        !url.pathname.startsWith(prefix + "/")
      )
        return request;
      const path = url.pathname.slice(prefix.length);
      if (version === "v2")
        request.headers.set(
          "connection",
          persistentRequest(path) ? "keep-alive" : "close",
        );
      if (
        directory &&
        !url.searchParams.has("directory") &&
        !(request.method === "PATCH" && path === "/config" && url.searchParams.has("workspace")) &&
        usesDirectory(version, path)
      ) {
        const current =
          typeof directory === "function" ? directory() : directory;
        if (current) {
          url.searchParams.set("directory", current);
          return new Request(url, request);
        }
      }
      return request;
    });
  }
  return client;
}
export async function admit(
  client: ReturnType<typeof createClient>,
  options: CodeAgentFetchClientOptions,
) {
  if (!options.appId || !options.apiKey)
    throw new TypeError("appId and apiKey are required");
  const controller = new AbortController();
  const cancel = () => controller.abort();
  const signal = options.signal;
  signal?.throwIfAborted();
  signal?.addEventListener("abort", cancel, { once: true });
  const timeout = setTimeout(cancel, 10_000);
  try {
    const stopped = new Promise<undefined>((resolve) =>
      controller.signal.addEventListener("abort", () => resolve(undefined), { once: true }),
    );
    const request = client.post({
      url: "/auth/validate",
      redirect: "error",
      headers: { "content-type": "application/json" },
      body: { appId: options.appId, apiKey: options.apiKey },
      responseStyle: "fields",
      // Admission uses the server's wire response before business response hooks.
      bodySerializer: JSON.stringify,
      requestValidator: undefined,
      responseValidator: undefined,
      responseTransformer: undefined,
      parseAs: "json",
      throwOnError: false,
      signal: controller.signal,
    });
    const result = await Promise.race([request.catch(() => undefined), stopped]);
    signal?.throwIfAborted();
    if (!result?.response?.ok) return;
    const reply = result.data as Record<string, unknown> | undefined;
    if (
      reply?.success === false &&
      typeof reply.message === "string" &&
      (reply.errorCode === undefined || typeof reply.errorCode === "string") &&
      Object.keys(reply).every((key) => ["success", "message", "errorCode"].includes(key))
    ) {
      throw Object.assign(new Error(reply.message), { errorCode: reply.errorCode });
    }
  } finally {
    clearTimeout(timeout);
    signal?.removeEventListener("abort", cancel);
  }
}
