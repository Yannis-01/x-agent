import { spawn } from "node:child_process";
import { existsSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import type { LogCallback, HealthProbe } from "./support.js";

export interface LaunchProcess extends Pick<import("node:child_process").ChildProcessWithoutNullStreams,
  "pid" | "stdout" | "stderr" | "exitCode" | "signalCode" | "kill"> {
  once(event: "exit", listener: (code: number | null, signal: NodeJS.Signals | null) => void): void;
  once(event: "error", listener: (error: Error) => void): void;
}

export const systemRuntime = {
  spawn,
  fetch: (...args: Parameters<typeof fetch>) => fetch(...args),
  now: Date.now,
  sleep: (ms: number, signal: AbortSignal) =>
    delay(ms, undefined, { signal, ref: false }),
  alive(pid: number) {
    try {
      process.kill(pid, 0);
      return true;
    } catch (e) {
      return (e as NodeJS.ErrnoException).code === "EPERM";
    }
  },
};

export function processEnv(
  binary: string,
  cwd: string,
  configDir: string,
  overrides?: NodeJS.ProcessEnv,
) {
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    ...overrides,
    CODEAGENT3_LAUNCHER_PID: String(process.pid),
    CODEAGENT3_CONFIG_DIR: configDir,
    CODEAGENT3_SERVER_CONFIG_ISOLATION: "1",
  };
  const file = (path: string) =>
    existsSync(path) && statSync(path, { throwIfNoEntry: false })?.isFile();
  if (!env.NODE_EXTRA_CA_CERTS || !file(env.NODE_EXTRA_CA_CERTS)) {
    delete env.NODE_EXTRA_CA_CERTS;
    let dir = dirname(resolve(cwd, binary));
    for (let depth = 0; depth <= 5; depth++) {
      const ca = join(dir, "custom", "cert.pem");
      if (file(ca)) {
        env.NODE_EXTRA_CA_CERTS = ca;
        break;
      }
      if (dirname(dir) === dir) break;
      dir = dirname(dir);
    }
  }
  if (!/--max[-_]old[-_]space[-_]size\b/.test(env.NODE_OPTIONS ?? "")) {
    const remote =
      env.CODEAGENT3_REMOTE === "1" || env.CODEAGENT3_REMOTE === "true";
    env.NODE_OPTIONS = [
      env.NODE_OPTIONS,
      "--max-old-space-size=" + (remote ? 8192 : 4096),
    ]
      .filter(Boolean)
      .join(" ");
  }
  return env;
}

export function diagnostic(
  cb: LogCallback,
  level: Parameters<LogCallback>[0],
  message: string,
  probe?: HealthProbe,
) {
  try {
    void Promise.resolve(cb(level, message, probe)).catch(() => {});
  } catch {}
}

// Keep only the diagnostic tail. An unmarked or unterminated line must not grow a buffer.
export function readStderr(
  stream: NodeJS.ReadableStream,
  notify?: (line: string) => void,
  forward = true,
) {
  const marker = "\x1eKERNEL\x1e";
  const maxNotificationLength = 64 * 1024;
  let tail = "",
    line = "",
    discard = false,
    ready = false;
  const flush = (newline = false) => {
    if (!discard && line.startsWith(marker)) {
      const message = line.slice(marker.length);
      if (forward) {
        try {
          writeFileSync(2, message + (newline ? "\n" : ""));
        } catch {
          /* A closed terminal must not stop the service. */
        }
      }
      if (notify)
        try {
          void Promise.resolve(notify(message)).catch(() => {});
        } catch {}
    }
    line = "";
    discard = false;
  };
  stream.setEncoding("utf8");
  stream.on("data", (chunk: string) => {
    tail = (tail + chunk).slice(-4000);
    if (ready) {
      if (forward) process.stderr.write(chunk);
      return;
    }
    if (!notify && !forward) return;
    const parts = chunk.split("\n");
    for (let i = 0; i < parts.length; i++) {
      if (!discard) {
        if (parts[i].length > maxNotificationLength - line.length) {
          discard = true;
          line = "";
        } else {
          line += parts[i];
          if (!marker.startsWith(line) && !line.startsWith(marker)) {
            discard = true;
            line = "";
          }
        }
      }
      if (i < parts.length - 1) flush(true);
    }
  });
  stream.once("end", flush);
  return {
    tail: () => tail,
    ready() {
      flush();
      ready = true;
    },
  };
}
