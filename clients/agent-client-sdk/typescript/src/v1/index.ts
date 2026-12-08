import { CodeAgentApi } from "./gen/sdk.gen.js";
import type { Effective, Supplied, ParseAs, Style } from "../http-types.js";
import type { CodeAgentFetchClient } from "../client.js";
import {
  admit,
  transport,
  type CodeAgentClientOptions as ClientOptions,
  type CodeAgentFetchClientOptions as FetchOptions,
  type CodeAgentDataClientOptions as DataOptions,
  type CodeAgentApiOptions as ApiOptions,
} from "../client.js";
import {
  RuntimeLauncher,
  type Factory,
  type ServerHandle,
  type CodeAgentServerOptions,
} from "../launcher.js";
import { uploadBugLog } from "../support.js";
export { CodeAgentApi };
export { clean, CryptoError, cryptoUtil, decrypt, encrypt, exists } from "../crypto.js";
export { Event as Event_ } from "./gen/sdk.gen.js";
export type CodeAgentApiWithBugLog = CodeAgentApi & {
  bugLog: { uploadBugLog: typeof uploadBugLog };
};
export * from "./gen/index.js";
export type {
  CodeAgentFetchClient,
  CodeAgentFetchClientConfig,
} from "../client.js";
type StaticDirectory = { directory?: string };
export type CodeAgentFetchClientOptions = FetchOptions & StaticDirectory;
export type CodeAgentClientOptions<P extends ParseAs = ParseAs> =
  ClientOptions<P> & StaticDirectory;
export type CodeAgentDataClientOptions<P extends ParseAs = ParseAs> =
  DataOptions<P> & StaticDirectory;
export type CodeAgentApiOptions<P extends ParseAs = ParseAs> = ApiOptions<P> &
  StaticDirectory;

export type {
  CodeAgentLauncherOptions,
  CodeAgentServerOptions,
} from "../launcher.js";
export {
  startEarlySpawn,
  killEarlySpawn,
  bundledCodeAgentRuntimeName,
  resolveBundledCodeAgentRuntime,
  checkRuntimeVersion,
  TimeoutError,
} from "../launcher.js";
export {
  setLogger,
  registerEventCb,
  unregisterEventCb,
  ServerEvent,
  buildKillPayload,
  KnownBugType,
  hasBugLogUploadProvider,
  setBugLogUploadProvider,
  uploadBugLog,
} from "../support.js";
export type {
  HealthProbe,
  HealthState,
  LogLevel,
  LogCallback,
  BugLogUploadPhase,
  BugLogUploadMetadata,
  BugLogUploadResult,
  BugLogUploadProvider,
  KnownBugTypeValue,
  ServerKillPayload,
  KillReason,
} from "../support.js";

export function createCodeAgentFetchClient<
  const O extends CodeAgentFetchClientOptions,
>(
  options: O,
): Promise<
  CodeAgentFetchClient<
    Effective<O, "responseStyle", "fields">,
    Effective<O, "throwOnError", false>,
    Effective<O, "parseAs", "auto">
  >
>;
export function createCodeAgentFetchClient<
  S extends Style = "fields",
  T extends boolean = false,
  P extends ParseAs = "auto",
>(
  options: CodeAgentFetchClientOptions &
    Supplied<"responseStyle", S, "fields"> &
    Supplied<"throwOnError", T, false> &
    Supplied<"parseAs", P, "auto">,
): Promise<CodeAgentFetchClient<S, T, P>>;
export async function createCodeAgentFetchClient(
  options: CodeAgentFetchClientOptions,
): Promise<unknown> {
  const raw = transport("v1", options);
  await admit(raw, options);
  return raw;
}
function resource<Throw extends boolean, P extends ParseAs = "auto">(
  options: CodeAgentClientOptions<P>,
  throwOnError: Throw,
) {
  const raw = transport("v1", {
    ...options,
    responseStyle: "data",
    throwOnError,
  });
  return {
    raw,
    api: Object.assign(
      new CodeAgentApi({
        client: raw,
        defaultThrowOnError: throwOnError,
        defaultParseAs: options.parseAs ?? ("auto" as P),
      }),
      {
        bugLog: { uploadBugLog },
      },
    ),
  };
}
export function createCodeAgentClient<
  const O extends CodeAgentClientOptions<ParseAs>,
>(
  options: O,
): Promise<
  CodeAgentApi<true, Effective<O, "parseAs", "auto">> & {
    bugLog: { uploadBugLog: typeof uploadBugLog };
  }
>;
export function createCodeAgentClient<P extends ParseAs = "auto">(
  options: CodeAgentClientOptions<P> & Supplied<"parseAs", P, "auto">,
): Promise<
  CodeAgentApi<true, P> & { bugLog: { uploadBugLog: typeof uploadBugLog } }
>;
export async function createCodeAgentClient<P extends ParseAs = "auto">(
  options: CodeAgentClientOptions<P>,
) {
  const { api, raw } = resource(options, true);
  await admit(raw, options);
  return api;
}
export function createCodeAgentDataClient<
  const O extends CodeAgentDataClientOptions<ParseAs>,
>(
  options: O,
): Promise<
  CodeAgentApi<false, Effective<O, "parseAs", "auto">> & {
    bugLog: { uploadBugLog: typeof uploadBugLog };
  }
>;
export function createCodeAgentDataClient<P extends ParseAs = "auto">(
  options: CodeAgentDataClientOptions<P> & Supplied<"parseAs", P, "auto">,
): Promise<
  CodeAgentApi<false, P> & { bugLog: { uploadBugLog: typeof uploadBugLog } }
>;
export async function createCodeAgentDataClient<P extends ParseAs = "auto">(
  options: CodeAgentDataClientOptions<P>,
) {
  const { api, raw } = resource(options, false);
  await admit(raw, options);
  return api;
}
export class CodeAgentLauncher<in out C = CodeAgentApiWithBugLog> extends RuntimeLauncher<
  C,
  CodeAgentDataApi
> {
  constructor(
    ...args: [factory: Factory<C>] | (CodeAgentApiWithBugLog extends C ? [] : never)
  ) {
    // The empty argument list is available only when C includes the default SDK.
    super(args[0] ?? (createCodeAgentClient as Factory<C>), createCodeAgentDataClient, createCodeAgentFetchClient);
  }

  static start(options: CodeAgentServerOptions): Promise<CodeAgentLauncher>;
  static start<Later>(
    options: CodeAgentServerOptions,
  ): Promise<ServerHandle<CodeAgentApiWithBugLog | Later, CodeAgentDataApi>>;
  static start<C>(
    options: CodeAgentServerOptions,
    factory: Factory<C>,
  ): Promise<ServerHandle<C, CodeAgentDataApi>>;
  static start(
    options: CodeAgentServerOptions,
    factory?: Factory<unknown>,
  ): Promise<ServerHandle<unknown, CodeAgentDataApi, never>> {
    const launcher = factory ? new CodeAgentLauncher(factory) : new CodeAgentLauncher();
    return launcher.start(options);
  }
}
export type CodeAgentServer = import("../launcher.js").ServerConnection<
  CodeAgentApiWithBugLog,
  CodeAgentDataApi
>;
export type CodeAgentDataApi = CodeAgentApi<false> & {
  bugLog: { uploadBugLog: typeof uploadBugLog };
};
export const createCodeAgentServer = (
  options: import("../launcher.js").CodeAgentServerOptions,
) => CodeAgentLauncher.start(options);
export async function createCodeAgent(
  options: import("../launcher.js").CodeAgentServerOptions,
) {
  const server = await createCodeAgentServer(options);
  try {
    return { server, client: await server.client() };
  } catch (e) {
    await server.close();
    throw e;
  }
}
export type CodeAgentApp = {
  server: CodeAgentServer;
  client: CodeAgentApiWithBugLog;
};
export { createConfig as createCodeAgentFetchConfig } from "./gen/client/index.js";
export function createCodeAgentApi<
  const O extends CodeAgentApiOptions<ParseAs>,
>(
  options: O,
): CodeAgentApi<true, Effective<O, "parseAs", "auto">> & {
  bugLog: { uploadBugLog: typeof uploadBugLog };
};
export function createCodeAgentApi<P extends ParseAs = "auto">(
  options: CodeAgentApiOptions<P> & Supplied<"parseAs", P, "auto">,
): CodeAgentApi<true, P> & { bugLog: { uploadBugLog: typeof uploadBugLog } };
export function createCodeAgentApi<P extends ParseAs>(
  options: CodeAgentApiOptions<P>,
) {
  return resource({ appId: "", apiKey: "", ...options }, true).api;
}
export { isAssistantMessage, isUserMessage } from "../support.js";

export type { Message, MessageError } from "../support.js";
