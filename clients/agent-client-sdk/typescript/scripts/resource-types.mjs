// hey-api 0.90 fixes responseStyle in each generated operation and omits the
// resource's throw default from requests. Specialize its generated methods
// while the OpenAPI-derived parameter and response types are still available.
import { rawCalls, resourceCalls } from "./call-signatures.mjs";
import { readFile, writeFile } from "node:fs/promises";

export async function specializeResources(directory) {
  await specializeEventStream(directory);
  const typesFile = directory + "/client/types.gen.ts";
  const types = await readFile(typesFile, "utf8");
  // Keep the result and its options coupled. Explicit leading type arguments
  // disable inference for later parameters, so provide literal-mode overloads.
  let fetchTypes =
    "import type { HttpResult, Effective, Supplied, ParseAs } from '../../../http-types.js';\n" +
    types;
  fetchTypes = fetchTypes.replace(
    /export type RequestResult<[\s\S]*?export interface ClientOptions/,
    `export type RequestResult<D=unknown,E=unknown,T extends boolean=boolean,S extends ResponseStyle='fields',P extends ParseAs='auto'> = HttpResult<D,E,T,S,P>;
export interface ClientOptions`,
  );
  for (const name of ["MethodFn", "RequestFn"]) {
    const start = fetchTypes.indexOf("type " + name + " = <");
    const end =
      fetchTypes.indexOf(";", fetchTypes.indexOf(") => RequestResult", start)) +
      1;
    if (start < 0 || end <= start)
      throw new Error("Unsupported hey-api raw method template");
    fetchTypes =
      fetchTypes.slice(0, start) +
      `type ${name}<DS extends ResponseStyle='fields',DT extends boolean=false,DP extends ParseAs='auto'>={${rawCalls(name === "RequestFn")}};` +
      fetchTypes.slice(end);
  }
  fetchTypes = fetchTypes
    .replace(
      "export type Client = CoreClient<",
      "export type Client<S extends ResponseStyle='fields',T extends boolean=false,P extends ParseAs='auto'> = CoreClient<",
    )
    .replace("  RequestFn,", "  RequestFn<S,T,P>,")
    .replace("  MethodFn,", "  MethodFn<S,T,P>,");
  await writeFile(typesFile, fetchTypes);
  // An explicitly supplied {} is a JSON body; only strip the unused body slot.
  const paramsFile = directory + "/core/params.gen.ts";
  const params = await readFile(paramsFile, "utf8");
  await writeFile(
    paramsFile,
    params
      .replace(
        "stripEmptySlots = (params: Params)",
        "stripEmptySlots = (params: Params, emptyBody: object)",
      )
      .replace(
        "    if (value && typeof value",
        "    if (slot === 'body' && value !== emptyBody) continue;\n    if (value && typeof value",
      )
      .replace(
        "  const params: Params = {\n    body: {},",
        "  const emptyBody = {};\n  const params: Params = {\n    body: emptyBody,",
      )
      .replace(
        "stripEmptySlots(params);",
        "stripEmptySlots(params, emptyBody);",
      ),
  );
  const middlewareFile = directory + "/client/utils.gen.ts";
  const middleware = await readFile(middlewareFile, "utf8");
  await writeFile(
    middlewareFile,
    middleware
      .replace(
        "export const mergeHeaders = (",
        `export const headerRecord = (headers: Config['headers']) => {
  if (Array.isArray(headers)) headers = new Headers(headers);
  return headers instanceof Headers ? Object.fromEntries(headersEntries(headers)) : headers;
};

export const mergeHeaders = (`,
      )
      .replace(
        /const iterator =\s*header instanceof Headers\s*\? headersEntries\(header\)\s*: Object.entries\(header\);/,
        "const iterator = Object.entries(headerRecord(header) ?? {});",
      )
      .replace(
        "baseUrl: options.baseUrl as string,",
        String.raw`baseUrl: typeof options.baseUrl === 'string' ? options.baseUrl.replace(/\/+$/, '') : undefined,`,
      )
      .replace(
        "const config = { ...a, ...b };",
        "const config = { ...a, ...b, parseAs:b.parseAs ?? a.parseAs, throwOnError:b.throwOnError ?? a.throwOnError, responseStyle:b.responseStyle ?? a.responseStyle };",
      )
      .replaceAll(
        "ErrInterceptor<Err, Res, Req, Options>>",
        "ErrInterceptor<Err, Res | undefined, Req, Options>>",
      ),
  );
  const transportFile = directory + "/client/client.gen.ts";
  const transport = await readFile(transportFile, "utf8");
  await writeFile(
    transportFile,
    transport
      .replace(
        "  const beforeRequest =",
        `  const interceptError = async (error: unknown, response: Response | undefined, request: Request, options: ResolvedRequestOptions) => {
    let result = error;
    for (const fn of interceptors.error.fns) {
      if (fn) {
        result = await fn(result, response, request, options);
      }
    }
    return result;
  };

  const beforeRequest =`,
      )
      .replaceAll(
        /let finalError = error;[\s\S]*?finalError = finalError \|\| \(\{\} as (unknown|string)\);/g,
        (block) =>
          `const finalError = await interceptError(error, ${block.includes("undefined as any") ? "undefined" : "response"}, request, opts);`,
      )
      .replace(
        "fetch: options.fetch ??",
        "responseStyle: options.responseStyle ?? _config.responseStyle, throwOnError:options.throwOnError ?? _config.throwOnError, parseAs:options.parseAs ?? _config.parseAs, fetch: options.fetch ??",
      )
      .replace("response: undefined as any", "response: undefined")
      .replace(
        "const request: Client['request'] = async (options)",
        "const request: Client['request'] = async <Data>(options: RequestOptions<Data, 'fields' | 'data'>)",
      ),
  );

  const file = directory + "/sdk.gen.ts";
  let sdk = await readFile(file, "utf8");
  sdk =
    "import { headerRecord } from './client/utils.gen.js';\nimport type { HttpResult,Effective,Supplied,ParseAs } from '../../http-types.js';\nimport type { ResponseStyle } from './client/index.js';\n" +
    sdk;
  sdk = sdk.replaceAll(
    "...options?.headers,",
    "...headerRecord(options?.headers),",
  );
  sdk = sdk.replace(
    "ThrowOnError extends boolean = boolean> = Options2<TData, ThrowOnError>",
    "ThrowOnError extends boolean = boolean, Style extends ResponseStyle = ResponseStyle> = Options2<TData, ThrowOnError, unknown, Style> & {responseStyle?: Style}",
  );
  // Each nested resource inherits the constructor policy; supplying a raw
  // transport does not silently change a strict resource into a data client.
  sdk = sdk
    .replace(
      "class HeyApiClient {",
      "class HeyApiClient<DefaultThrow extends boolean = true, DefaultParse extends ParseAs='auto'> {\n    protected readonly defaultThrowOnError: DefaultThrow; protected readonly defaultParseAs:DefaultParse;",
    )
    .replaceAll(
      /class (\w+) extends HeyApiClient \{/g,
      "class $1<DefaultThrow extends boolean = true, DefaultParse extends ParseAs='auto'> extends HeyApiClient<DefaultThrow,DefaultParse> {",
    )
    .replaceAll(
      "constructor(args?: {",
      "constructor(args?: {\n        defaultThrowOnError?: DefaultThrow; defaultParseAs?: DefaultParse;",
    )
    .replace(
      "this.client = args?.client ?? client;",
      "this.client = args?.client ?? client;\n        this.defaultThrowOnError = (args?.defaultThrowOnError ?? true) as DefaultThrow; this.defaultParseAs=(args?.defaultParseAs ?? 'auto') as DefaultParse;",
    )
    .replace(
      /new HeyApiRegistry<(\w+)>/,
      "new HeyApiRegistry<$1<boolean,ParseAs>>",
    )
    .replace(
      /(private _\w+\?: |get \w+\(\): )(\w+)([; {])/g,
      "$1$2<DefaultThrow,DefaultParse>$3",
    )
    .replaceAll(
      "{ client: this.client }",
      "{ client:this.client,defaultThrowOnError:this.defaultThrowOnError,defaultParseAs:this.defaultParseAs }",
    );
  sdk = sdk
    .replaceAll(
      "<ThrowOnError extends boolean = true>",
      "<ThrowOnError extends boolean = DefaultThrow, Style extends ResponseStyle = 'data'>",
    )
    .replaceAll(
      "Options<never, ThrowOnError>",
      "Options<never, ThrowOnError, Style>",
    )
    .replaceAll("ThrowOnError, 'data'>({", "boolean, Style>({")
    .replaceAll(
      "responseStyle: 'data',",
      "responseStyle: 'data' as Style,\n            throwOnError: this.defaultThrowOnError,",
    );
  const operations =
    sdk.match(/return \(options\?\.client \?\? this\.client\)/g) ?? [];
  const policies = sdk.match(/throwOnError: this.defaultThrowOnError/g) ?? [];
  if (!operations.length || policies.length !== operations.length)
    throw new Error("Unexpected hey-api operation template in " + file);
  sdk = sdk.replace("type Client,", "type Client as TransportClient,");
  sdk =
    "type Client=Pick<TransportClient,'sse'> & Record<'get'|'post'|'put'|'patch'|'delete'|'head'|'options'|'connect'|'trace', <D,E,T extends boolean,S extends ResponseStyle,P extends ParseAs>(options:Omit<import('./client/types.gen.js').RequestOptions<D,ResponseStyle,boolean>,'method'> & {throwOnError:T;responseStyle:S;parseAs:P})=>HttpResult<D,E,T,S,P>>;\n" +
    sdk;
  sdk = specializeOperations(sdk);
  sdk = "import { operationTarget, type OperationArgs } from '../../operation.js';\n" + sdk.replace(
    "public static readonly __registry",
    `/** Call a JSON operation supplied by the connected host. */
    async call<T = unknown>(id: string, args: OperationArgs = {}): Promise<T> {
      if (!id || id === "." || id === "..") throw new TypeError("Invalid operation ID");
      const json = {responseStyle: "data", throwOnError: true, parseAs: "json"} as const;
      const descriptor = await this.client.get({url: "/sdk/operations/" + encodeURIComponent(id), ...json,
        requestValidator: undefined, responseValidator: undefined, responseTransformer: undefined});
      const {verb, url} = operationTarget(descriptor, args);
      return await this.client[verb]({url, query: {...args.query}, body: args.body,
        headers: {"x-codeagent-operation-id": encodeURIComponent(id), ...(args.body === undefined ? {} : {"content-type": "application/json"})},
        bodySerializer: JSON.stringify, ...json}) as T;
    }
    public static readonly __registry`,
  );
  await writeFile(file, sdk);
}

// Use the generated operation's own parameter list and response map for its
// overloads. Business DTOs and routes continue to come from OpenAPI.
function specializeOperations(sdk) {
  sdk = sdk
    .replaceAll(/constructor\(args\?: \{([\s\S]*?)\}\) \{/g, (_, props) => {
      const options = "{" + props + "}";
      // Generic arguments are erased at runtime. A nondefault policy needs a
      // value; otherwise callers could claim e.g. <false> and still get throws.
      return `constructor(args:${options} & {defaultThrowOnError:DefaultThrow;defaultParseAs:DefaultParse});
      constructor(...init: 'auto' extends DefaultParse ? [args:${options} & {defaultThrowOnError:DefaultThrow}] : never);
      constructor(...init: true extends DefaultThrow ? [args:${options} & {defaultParseAs:DefaultParse}] : never);
      constructor(...init: true extends DefaultThrow ? 'auto' extends DefaultParse ? [args?:${options}] : never : never);
      constructor(args?:${options}) {`;
    })
    .replace(
      "super(args);",
      "super({...args,defaultThrowOnError:(args?.defaultThrowOnError ?? true) as DefaultThrow,defaultParseAs:(args?.defaultParseAs ?? 'auto') as DefaultParse});",
    );
  const aliases = [];
  const output = sdk.replace(
    /    public (\w+)<ThrowOnError extends boolean = DefaultThrow, Style extends ResponseStyle = 'data'>\(([\s\S]*?)\) \{([\s\S]*?)\n    \}/g,
    (original, name, params, body) => {
      if (body.includes(").sse.")) {
        // The wire also carries connection frames, extension events and plain text.
        return original.replace(/(\.sse\.\w+)<[^,]+,/, "$1<unknown,");
      }
      const match = body.match(/\.\w+<([^,]+), ([^,]+), boolean, Style>/);
      if (!match) throw new Error("Unsupported HTTP operation: " + name);
      const [, data, error] = match;
      const idx = params.lastIndexOf(", options?:");
      let parameterAlias = "";
      if (idx >= 0) {
        parameterAlias = "OperationParams" + aliases.length;
        aliases.push(
          "type " +
            parameterAlias +
            " = " +
            params.slice(0, idx).replace(/^parameters\??: /, "") +
            (params.startsWith("parameters?:") ? " | undefined" : "") +
            ";",
        );
      }
      const signatures = resourceCalls({
        name,
        params,
        data,
        error,
        parameterAlias,
      });
      return (
        signatures +
        "\n" +
        original
          .replace(") {", "):Promise<unknown> {")
          .replace("boolean, Style>({", "boolean, Style, ParseAs>({")
          .replace("responseStyle: 'data' as Style,", "")
          .replace("throwOnError: this.defaultThrowOnError,", "")
          .replace(
            "...options",
            "...options, parseAs:options?.parseAs ?? this.defaultParseAs, responseStyle:options?.responseStyle ?? 'data' as Style, throwOnError:options?.throwOnError ?? this.defaultThrowOnError",
          )
      );
    },
  );
  return output + "\n" + aliases.join("\n");
}

// Keep the pinned transport's retry and interceptor behavior while preserving
// CRLF across reads and closing the body when an iterator is returned early.
async function specializeEventStream(directory) {
  const file = directory + "/core/serverSentEvents.gen.ts";
  let source = await readFile(file, "utf8");
  function replace(expected, replacement) {
    if (!source.includes(expected))
      throw new Error("Unexpected SSE template in " + file);
    source = source.replace(expected, () => replacement);
  }
  for (const field of ["data", "event", "id", "retry"]) {
    replace(String.raw`/^${field}:\s*/`, `/^${field}: ?/`);
  }
  replace(
    "lastEventId = line.replace(/^id: ?/, '');",
    String.raw`if (!line.includes('\0')) lastEventId = line.replace(/^id: ?/, '');`,
  );
  replace(
    `const reader = response.body
          .pipeThrough(new TextDecoderStream())
          .getReader();`,
    "const reader = response.body.getReader();\n        const decoder = new TextDecoder();",
  );
  replace(
    `const { done, value } = await reader.read();
            if (done) break;`,
    `const { done, value: bytes } = await reader.read();
            if (done) break;
            const value = decoder.decode(bytes, { stream: true });`,
  );
  replace(
    "let buffer = '';",
    "let buffer = '';\n        let endedWithCR = false;",
  );
  replace(
    String.raw`buffer += value;
            // Normalize line endings: CRLF -> LF, then CR -> LF
            buffer = buffer.replace(/\r\n/g, '\n').replace(/\r/g, '\n');`,
    String.raw`if (!value) continue;
            const chunk = endedWithCR && value.startsWith('\n') ? value.slice(1) : value;
            endedWithCR = value.endsWith('\r');
            buffer += chunk.replace(/\r\n?/g, '\n');`,
  );
  replace(
    `try {
            reader.cancel();
          } catch {
            // noop
          }`,
    "void reader.cancel().catch(() => {});",
  );
  replace(
    "reader.releaseLock();",
    "void reader.cancel().catch(() => {});\n          reader.releaseLock();",
  );
  replace(
    `  const sleep =
    sseSleepFn ??
    ((ms: number) => new Promise((resolve) => setTimeout(resolve, ms)));`,
    "",
  );
  replace("          while (true) {", "          while (!signal.aborted) {");
  replace(
    "for (const chunk of chunks) {",
    "for (const chunk of chunks) {\n              if (signal.aborted) return;",
  );
  replace(
    "if (responseTransformer) {",
    "if (signal.aborted) return;\n                if (responseTransformer) {",
  );
  replace(
    "onSseEvent?.({",
    "if (signal.aborted) return;\n              onSseEvent?.({",
  );
  replace(
    "yield data as any;",
    "if (signal.aborted) return;\n                yield data as any;",
  );
  replace(
    "break; // exit loop on normal completion",
    "if (signal.aborted) return;\n        throw new Error('SSE stream closed unexpectedly by server');",
  );
  replace(
    "// connection failed or aborted; retry after delay",
    "if (signal.aborted) return;",
  );
  const statusError =
    "throw new Error(\n            `SSE failed: ${response.status} ${response.statusText}`,\n          );";
  replace(
    "if (!response.ok)\n          " + statusError,
    "if (!response.ok) {\n          void response.body?.cancel().catch(() => {});\n          " +
      statusError +
      "\n        }",
  );
  replace(
    "await sleep(backoff);",
    "await waitForSseRetry(backoff, signal, sseSleepFn);",
  );
  source = "import { waitForSseRetry } from '../../../stream.js';\n" + source;
  await writeFile(file, source);
}
