import { EventEmitter } from "node:events";
import type { AssistantMessage, UserMessage } from "./v1/gen/types.gen.js";

export type Message = AssistantMessage | UserMessage;
export type MessageError = NonNullable<AssistantMessage["error"]>;
export const isUserMessage = (msg: Message): msg is UserMessage =>
  msg.role === "user";
export const isAssistantMessage = (msg: Message): msg is AssistantMessage =>
  msg.role === "assistant";
export type LogLevel = "info" | "warn" | "error";
export type HealthState = "NORMAL" | "ACCELERATE" | "DEAD";
export interface HealthProbe {
  readonly state: HealthState;
  readonly consecutiveFailures: number;
  readonly durationMs: number;
  readonly errorType?: "network" | "http" | "unknown";
}
export type LogCallback = (
  level: LogLevel,
  message: string,
  probe?: HealthProbe,
) => void;
let logger: LogCallback | undefined;
export const setLogger = (cb?: LogCallback) => {
  logger = cb;
};
export const log: LogCallback = (level, message, probe) =>
  logger?.(level, message, probe);
export enum ServerEvent {
  KILL,
  RESTART,
  LOST,
}
const bus = new EventEmitter();
type Payloads = {
  [ServerEvent.KILL]: ServerKillPayload;
  [ServerEvent.RESTART]: RestartEvent;
  [ServerEvent.LOST]: { baseUrl: string };
};
type Listener<E extends ServerEvent> = (payload: Payloads[E]) => void;
export function registerEventCb<E extends ServerEvent, F extends Listener<E>>(
  type: E,
  fn: F,
): F;
// Legacy callers also store independently typed callbacks before registering them.
export function registerEventCb<F extends (payload: any) => void>(
  type: ServerEvent,
  fn: F,
): F;
export function registerEventCb(type: ServerEvent, fn: (payload: any) => void) {
  bus.on(String(type), fn);
  return fn;
}
export function unregisterEventCb(type: ServerEvent, fn: Function) {
  bus.off(String(type), fn as (...args: unknown[]) => void);
}
export function notifyListeners<E extends ServerEvent>(
  type: E,
  payload: Payloads[E],
) {
  for (const listener of bus.listeners(String(type))) {
    try {
      void Promise.resolve(listener.call(bus, payload)).catch(() => {});
    } catch {
      continue;
    }
  }
}
export type KillReason =
  | {
      type: "health";
      errorType: "network" | "http" | "unknown";
      processAlive?: boolean;
    }
  | {
      type: "process_exit";
      code: number | null;
      signal: NodeJS.Signals | null;
      crashMessage?: string;
    }
  | { type: "process_error"; message: string; code?: string };
type Snapshot = {
  url: string;
  baseUrl: string;
  token: string;
  configDir: string;
  pid: number;
};
export type RestartEvent = Snapshot &
  import("./launcher.js").ServerHandle<unknown, unknown, never>;
export function buildKillPayload(reason: KillReason, ctx: Snapshot) {
  const detail =
    reason.type === "health"
      ? `reason=health; errorType=${reason.errorType}; failures=3; baseUrl=${ctx.baseUrl}; pid=${ctx.pid}`
      : reason.type === "process_exit"
        ? `reason=process_exit; exit code=${reason.code}; signal=${reason.signal}; pid=${ctx.pid}`
        : `reason=process_error; error: ${reason.message}; code=${reason.code ?? "null"}; pid=${ctx.pid}`;
  const { url, baseUrl, token, configDir, pid } = ctx;
  return {
    url,
    baseUrl,
    token,
    configDir,
    pid,
    errorCode: "server.kill",
    message: "Server进程异常终止",
    detail,
    causeDetail: detail,
  };
}
export type ServerKillPayload = ReturnType<typeof buildKillPayload>;
export const KnownBugType = Object.freeze({
  GARBLE: "乱码",
  STALL: "卡死",
  CRASH: "崩溃",
  ERROR: "错误",
} as const);
export type KnownBugTypeValue =
  (typeof KnownBugType)[keyof typeof KnownBugType];
export interface BugLogUploadMetadata {
  sessionId: string;
  userId: string;
  bugType: string;
  model: string;
  startTime: string;
  lastUpdated: string;
  description: string;
  responsibleTeam: string;
  platform: string;
  userEnv: string;
  reportType: string;
  clientType: string;
  version: string;
  fileType: string;
  packageType?: string;
  rootCause?: string;
  solution?: string;
}
export type BugLogUploadPhase =
  | "init"
  | "uploadPart"
  | "complete"
  | "timeout"
  | "file-read";
export interface BugLogUploadResult {
  ok: boolean;
  partCount: number;
  totalBytes: number;
  error?: {
    phase: BugLogUploadPhase;
    message: string;
    httpStatus?: number;
    partNumber?: number;
  };
}
export type BugLogUploadProvider = (
  path: string,
  metadata: BugLogUploadMetadata,
) => Promise<BugLogUploadResult>;
let provider: BugLogUploadProvider | null = null;
export const setBugLogUploadProvider = (next: BugLogUploadProvider | null) => {
  provider = next;
};
export const hasBugLogUploadProvider = () => provider !== null;
export async function uploadBugLog(
  path: string,
  metadata: BugLogUploadMetadata,
): Promise<BugLogUploadResult> {
  if (provider) return provider(path, metadata);
  return {
    ok: false,
    partCount: 0,
    totalBytes: 0,
    error: { phase: "init", message: "bugLog upload provider not configured" },
  };
}
