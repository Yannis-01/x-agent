import {
  createCodeAgentClient,
  createCodeAgentDataClient,
  type CodeAgentClientOptions,
  type Event,
} from "@codeagent3/sdk/v2";

export async function read(options: CodeAgentClientOptions<"auto">) {
  const client = await createCodeAgentClient(options);
  const healthy: boolean = (await client.global.health()).healthy;
  const data = await createCodeAgentDataClient(options);
  const optional: boolean | undefined = (await data.global.health())?.healthy;
  const { stream } = await client.event.subscribe();
  for await (const event of stream) {
    // @ts-expect-error Connection frames and text can also arrive here.
    const unchecked: Event = event;
    if (isHeartbeat(event)) return { healthy, optional, value: event };
  }
}

function isHeartbeat(value: unknown): value is Extract<Event, { type: "server.heartbeat" }> {
  return typeof value === "object" && value !== null &&
    "type" in value && value.type === "server.heartbeat" &&
    "id" in value && typeof value.id === "string" &&
    "properties" in value && typeof value.properties === "object" && value.properties !== null &&
    "intervalMs" in value.properties && typeof value.properties.intervalMs === "number";
}

// These imports and annotations mirror existing consumers. Compile the package
// declarations through its exports map, including all supported subpaths.
import * as root from "@codeagent3/sdk";
import * as v1 from "@codeagent3/sdk/v1";
import * as v2 from "@codeagent3/sdk/v2";
import { createCodeAgentFetchConfig } from "@codeagent3/sdk/v1/client";
import { createCodeAgentServer as startV1 } from "@codeagent3/sdk/v1/server";
import { CodeAgentApiV2 } from "@codeagent3/sdk/v2/client";
import {
  CodeAgentLauncher,
  type CodeAgentServer,
} from "@codeagent3/sdk/v2/server";

export type TuiTypes = [
  v2.SkillRemoveResponse,
  v2.SkillEnableResponse,
  v2.SkillDisableResponse,
  v2.PermissionRuleItem,
  v2.SessionFilesResponse,
  v2.SessionFile,
  v2.MessageWithParts,
  v2.ReloadResult,
  v2.Part,
  v2.UserMessage,
  v2.Event,
  root.Message,
  root.MessageError,
  v1.Event_,
  v2.Event_,
];

export async function compatibility(
  options: v1.CodeAgentClientOptions<"auto">,
  launch: v2.CodeAgentServerOptions,
) {
  const config: v1.CodeAgentFetchClientConfig = createCodeAgentFetchConfig();
  const raw = await v2.createCodeAgentFetchClient<
    "data" | "fields", boolean, "auto" | "text"
  >({ ...config, ...options, parseAs: "auto" });
  raw.setConfig({ responseStyle: "data", parseAs: "text" });
  const mutableResult = await raw.get<{ 200: { healthy: boolean } }>({ url: "/global/health" });
  // @ts-expect-error The mutable defaults can return data without an envelope.
  mutableResult.request;
  const explicitFields = await raw.get({ url: "/global/health", responseStyle: "fields" });
  const request: Request = explicitFields.request;
  raw.setConfig({ responseStyle: "fields", parseAs: "auto" });
  raw.interceptors.request.use((request) => request);
  const resource: CodeAgentApiV2 = new CodeAgentApiV2({ client: raw });
  const v1api: root.CodeAgentApi = await root.createCodeAgentClient(options);
  const api: v2.CodeAgentApiWithBugLog =
    await root.createCodeAgentClientV2(options);
  const typed: v2.CodeAgentApiV2 = api;
  const health: boolean = (await typed.global.health()).healthy;
  const strictOverride: boolean | undefined = (
    await resource.global.health({ throwOnError: false })
  )?.healthy;
  const data: v2.CodeAgentDataApi =
    await root.createCodeAgentDataClientV2(options);
  const required: boolean = (await data.global.health({ throwOnError: true }))
    .healthy;
  const optional: boolean | undefined = (await data.global.health())?.healthy;
  // @ts-expect-error A non-throwing call may yield undefined.
  (await data.global.health()).healthy;
  const instance: CodeAgentLauncher = new CodeAgentLauncher();
  const started: CodeAgentLauncher = await instance.start(launch);
  const cwd: string = started.cwd;
  const pid: number = started.serverPid;
  const handle: CodeAgentServer = await CodeAgentLauncher.start(launch);
  // @ts-expect-error cwd belongs to the launcher, not the server connection contract.
  handle.cwd;
  // @ts-expect-error serverPid belongs to the launcher.
  handle.serverPid;
  const endpoints: (string | undefined)[] = [
    handle.inspectorUrl,
    handle.proxyUrl,
  ];
  const launcher = await CodeAgentLauncher.start(launch);
  launcher.setClientFactory(v2.createCodeAgentClient);
  // @ts-expect-error The default handle promises the v2 SDK.
  launcher.setClientFactory(async () => ({ custom: true }));
  // @ts-expect-error A wider mutable alias could replace the default factory.
  const widened: CodeAgentLauncher<unknown> = launcher;
  const restarted = await launcher.restart();
  // @ts-expect-error Restart preserves the default client type.
  restarted?.setClientFactory(async () => ({ custom: true }));
  const v1Launcher = await v1.CodeAgentLauncher.start(launch);
  v1Launcher.setClientFactory(v1.createCodeAgentClient);
  // @ts-expect-error The default handle promises the v1 SDK.
  v1Launcher.setClientFactory(async () => ({ custom: true }));
  // @ts-expect-error A custom-only launcher requires its factory.
  new CodeAgentLauncher<{ custom: true }>();
  const mutable = await CodeAgentLauncher.start<{ custom: true }>(launch);
  mutable.setClientFactory(async () => ({ custom: true as const }));
  const changed = await mutable.client();
  if ("custom" in changed) {
    const flag: true = changed.custom;
  }
  const custom = await CodeAgentLauncher.start(
    launch,
    async ({ baseUrl, authToken }) => ({
      baseUrl,
      authToken,
    }),
  );
  const url: string = (await custom.client()).baseUrl;
  custom.setClientFactory(async ({ baseUrl, authToken }) => ({
    baseUrl,
    authToken,
  }));
  // @ts-expect-error Replacements must preserve the inferred custom client type.
  custom.setClientFactory(async () => ({ unrelated: true }));
  const replacement = await custom.restart();
  if (replacement) {
    const token: string = (await replacement.client()).authToken;
  }
  // @ts-expect-error A custom result has no global resource.
  (await custom.client()).global;
  const fieldsHealthy: boolean = (
    await typed.global.health({ responseStyle: "fields" })
  ).data.healthy;
  const optionalFields = await data.global.health({ responseStyle: "fields" });
  const maybeHealthy: boolean | undefined = optionalFields.data?.healthy;
  const rawHealthy: boolean | undefined = (
    await raw.get<{ 200: { healthy: boolean } }>({
      url: "/global/health",
      responseStyle: "data",
      parseAs: "auto",
    })
  )?.healthy;
  const rawUnknown = await raw.get({
    url: "/global/health",
    responseStyle: "data",
  });
  // @ts-expect-error The data-only response has no guaranteed Response object.
  rawUnknown.response.status;
  const cb: Function = v2.registerEventCb(
    v2.ServerEvent.LOST,
    ({ baseUrl }) => baseUrl,
  );
  v2.unregisterEventCb(v2.ServerEvent.LOST, cb);
  return {
    v1api,
    health,
    strictOverride,
    required,
    optional,
    endpoints,
    startV1,
  };
}

export async function checkHttpInference(
  options: v2.CodeAgentClientOptions<"auto">,
) {
  type Health = { 200: { healthy: boolean } };
  const raw = await v2.createCodeAgentFetchClient({
    ...options,
    responseStyle: "data",
  });
  type Direct = { healthy: boolean; version: string };
  type Failure = { code: string; detail: string };
  const direct: Direct = await raw.get<Direct>({
    url: "/global/health", parseAs: "json", responseStyle: "data", throwOnError: true,
  });
  const reply = await raw.request<Direct, Failure>({
    method: "GET", url: "/global/health", responseStyle: "fields", throwOnError: false,
  });
  const version: string | undefined = reply.data?.version;
  const code: string | undefined = reply.error?.code;
  const numericMap: Direct = await raw.get<Record<number, Direct>>({
    url: "/global/health", responseStyle: "data", throwOnError: true,
  });
  const variants: Direct | null = await raw.get<{ 200: Direct; "204": null }>({
    url: "/global/health", responseStyle: "data", throwOnError: true,
  });
  const body = await raw.get<Health>({ url: "/global/health" });
  const ok: boolean | undefined = body?.healthy;
  // @ts-expect-error Data-only results do not have response metadata.
  body?.response.status;
  const strict: { healthy: boolean } = await raw.get<Health>({
    url: "/global/health",
    responseStyle: "data",
    throwOnError: true,
  });
  const fields = await raw.request<Health>({
    method: "GET",
    url: "/global/health",
    responseStyle: "fields",
    throwOnError: false,
  });
  const status: number | undefined = fields.response?.status;
  // @ts-expect-error A network failure has no HTTP response.
  fields.response.status;
  raw.interceptors.error.use((err, response) => {
    const status: number | undefined = response?.status;
    return err;
  });
  const client = await v2.createCodeAgentClient(options);
  const explicit = await client.global.health<true>({
    responseStyle: "fields",
  });
  const healthy: boolean = explicit.data.healthy;
  const text: string = await client.global.health({ parseAs: "text" });
  const bytes: ArrayBuffer = (
    await client.global.health({
      responseStyle: "fields",
      parseAs: "arrayBuffer",
    })
  ).data;
  const defaultText = await v2.createCodeAgentClient({
    ...options,
    parseAs: "text",
  });
  const result: string = await defaultText.global.health();
  // @ts-expect-error A false generic requires a matching runtime setting.
  new v2.CodeAgentApiV2<false>({ client: raw });
  const soft = new v2.CodeAgentApiV2<false>({
    client: raw,
    defaultThrowOnError: false,
  });
  const optional: boolean | undefined = (await soft.global.health())?.healthy;
}

// A variable with optional settings can legally be empty, even after spreading.
export async function optionalPolicies(
  settings: { responseStyle?: "data"; parseAs?: "text" },
  options: { appId: string; apiKey: string; baseUrl: string },
) {
  type Health = { 200: { healthy: boolean } };
  const raw = await v2.createCodeAgentFetchClient({ ...options, ...settings });
  const reply = await raw.get<Health>({ url: "/global/health" });
  // @ts-expect-error Omitted settings return the default fields envelope.
  const onlyText: string | undefined = reply;
  const data = await v2.createCodeAgentDataClient(options);
  const value = await data.global.health(settings);
  // @ts-expect-error Omitted parseAs returns a health object.
  const onlyParsed: string | undefined = value;
  // @ts-expect-error Explicit generics alone cannot make a 404 throw.
  (await data.global.health<true>()).healthy;
  const text: string | undefined = await data.global.health<true>({
    parseAs: "text",
  });
  const v1api = v1.createCodeAgentApi({ ...options, ...settings });
  // @ts-expect-error The synchronous factory also falls back to auto.
  const v1text: string = await v1api.global.health();
  const ordinary = await v1.createCodeAgentFetchClient(options);
  // @ts-expect-error This client's result type guarantees the fields envelope.
  ordinary.setConfig({ responseStyle: "data" });
  const result = await ordinary.get<Health>({
    url: "/global/health",
    parseAs: "text",
  });
  const parsed: string | undefined = result.data;
  // @ts-expect-error Non-default parser needs a matching runtime option.
  await v2.createCodeAgentClient<"text">(options);
  return { text, parsed };
}

export const textOptions: v2.CodeAgentClientOptions = {
  baseUrl: "http://localhost",
  appId: "app",
  apiKey: "key",
  parseAs: "text",
};

// v1 captures a directory string; v2 may resolve it on each request.
export function directoryOptionsByVersion(
  baseUrl: string,
  appId: string,
  apiKey: string,
) {
  const dynamic = { baseUrl, appId, apiKey, directory: () => "/project" };
  const fixed = { ...dynamic, directory: "/project" };
  v1.createCodeAgentClient(fixed);
  v2.createCodeAgentClient(dynamic);
  v2.createCodeAgentDataClient(dynamic);
  v2.createCodeAgentFetchClient(dynamic);
  // @ts-expect-error v1 accepts only a directory string.
  v1.createCodeAgentClient(dynamic);
  // @ts-expect-error v1 data clients use the same directory contract.
  v1.createCodeAgentDataClient(dynamic);
  // @ts-expect-error v1 fetch clients use the same directory contract.
  v1.createCodeAgentFetchClient(dynamic);
  // @ts-expect-error v1 resource construction also uses a static directory.
  v1.createCodeAgentApi(dynamic);
}
