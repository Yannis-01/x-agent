// Electron's utility process runs JavaScript even when the RunAsNode fuse is disabled.
import type { EventEmitter } from "node:events";
import { createRequire } from "node:module";
import type { Readable } from "node:stream";
import type { LaunchProcess } from "./process-runtime.js";

interface UtilityHost extends EventEmitter {
  pid?: number;
  stdout: Readable | null;
  stderr: Readable | null;
  postMessage(value: unknown): void;
  kill(): boolean;
}

export async function startElectronJob(
  script: string,
  cwd: string,
  request: { binary: string; args: string[]; env: NodeJS.ProcessEnv },
  bind: (pid: number) => () => Promise<void>,
  timeout: number,
  signal?: AbortSignal,
): Promise<{ child: LaunchProcess; release: () => Promise<void> }> {
  const { utilityProcess } = createRequire(import.meta.url)("electron");
  const host: UtilityHost = utilityProcess.fork(script, [], {
    cwd, stdio: "pipe", execArgv: [], env: { SystemRoot: process.env.SystemRoot },
  });
  let exitCode: number | null = null;
  const exited = new Promise<void>((resolve) => {
    host.once("exit", (code: number) => {
      exitCode = code;
      resolve();
    });
  });
  let release;
  try {
    await new Promise<void>((resolve, reject) => {
      const abort = () => finish(signal?.reason ?? Error("Windows job host cancelled"));
      const failed = () => finish(Error("Windows job host exited before handshake"));
      const handshake = (message: unknown) =>
        finish(message === "codeagent.job.ready" ? undefined : Error("Invalid Windows job host handshake"));
      const timer = setTimeout(() => finish(Error("Windows job host handshake timed out")), timeout);
      function finish(error?: unknown) {
        clearTimeout(timer);
        signal?.removeEventListener("abort", abort);
        host.off("message", handshake);
        host.off("exit", failed);
        host.off("error", failed);
        if (error) reject(error);
        else resolve();
      }
      host.once("message", handshake);
      host.once("exit", failed);
      host.once("error", failed);
      signal?.addEventListener("abort", abort, { once: true });
      if (signal?.aborted) abort();
    });
    signal?.throwIfAborted();
    if (!host.pid || !host.stdout || !host.stderr || exitCode !== null)
      throw Error("Windows job host unavailable");
    release = bind(host.pid);
    const child = {
      pid: host.pid, stdout: host.stdout, stderr: host.stderr,
      once: host.once.bind(host), kill: () => host.kill(),
      get exitCode() { return exitCode; },
      signalCode: null,
    };
    host.postMessage(request);
    return { child, release };
  } catch (error) {
    if (exitCode === null && !host.kill() && !host.pid) {
      // Cancellation can precede the native spawn notification.
      host.once("spawn", () => host.kill());
    }
    try {
      await release?.();
    } finally {
      await exited;
    }
    throw error;
  }
}
