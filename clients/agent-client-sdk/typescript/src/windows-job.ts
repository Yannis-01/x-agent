import { setTimeout as delay } from "node:timers/promises";
import type { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";
// The SDK process owns the job handle. Windows closes it even on abrupt parent exit.
import koffi from "koffi";
import { startElectronJob } from "./electron-job.js";
const kernel = koffi.load("kernel32.dll");
const create = kernel.func("void * __stdcall CreateJobObjectW(void *,void *)");
const configure = kernel.func(
  "int __stdcall SetInformationJobObject(void *,int,void *,uint32_t)",
);
const open = kernel.func("void * __stdcall OpenProcess(uint32_t,int,uint32_t)");
const assign = kernel.func(
  "int __stdcall AssignProcessToJobObject(void *,void *)",
);
const terminate = kernel.func("int __stdcall TerminateJobObject(void *,uint32_t)");
const query = kernel.func("int __stdcall QueryInformationJobObject(void *,int,void *,uint32_t,void *)");
const belongs = kernel.func("int __stdcall IsProcessInJob(void *,void *,_Out_ int *)");
const wait = kernel.func("uint32_t __stdcall WaitForSingleObject(void *,uint32_t)");
const close = kernel.func("int __stdcall CloseHandle(void *)");
function processHandles(job: unknown) {
  const handles = [];
  const stride = koffi.sizeof("void *");
  let capacity = 16;
  while (true) {
    const ids = Buffer.alloc(8 + capacity * stride);
    const ok = query(job, 3, ids, ids.length, null);
    if (ids.readUInt32LE(0) > capacity) {
      capacity = ids.readUInt32LE(0);
      continue;
    }
    if (ok) {
      for (let i = 0; i < ids.readUInt32LE(4); i++) {
        const pid = ids.readUInt32LE(8 + i * stride);
        const handle = open(0x101000, 0, pid); // SYNCHRONIZE | QUERY_LIMITED_INFORMATION
        if (!handle) continue;
        const member = [0];
        if (belongs(handle, job, member) && member[0]) handles.push(handle);
        else close(handle);
      }
    }
    return handles;
  }
}

function bindJob(pid: number) {
  const job = create(null, null);
  if (!job) throw Error("Could not create Windows job");
  try {
    const info = Buffer.alloc(koffi.sizeof("void *") === 8 ? 144 : 112);
    info.writeUInt32LE(0x2000, 16); // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    if (!configure(job, 9, info, info.length))
      throw Error("Could not configure Windows job");
    const child = open(0x101, 0, pid); // PROCESS_SET_QUOTA | PROCESS_TERMINATE
    if (!child) throw Error("Could not open Core process");
    try {
      if (!assign(job, child))
        throw Error("Could not assign Core process to job");
    } finally {
      close(child);
    }
  } catch (error) {
    close(job);
    throw error;
  }
  return async () => {
    // Keep process handles until Windows releases their working directories.
    // TerminateJobObject may return while individual processes are exiting.
    const handles = processHandles(job);
    try {
      if (terminate(job, 1)) {
        while (handles.some((handle) => wait(handle, 0) === 258)) await delay(10);
      }
    } finally {
      for (const handle of handles) close(handle);
      close(job);
    }
  };
}

// The host waits on stdin. Only release it after job assignment, so even
// children created by Core's first instruction inherit the job.
export function spawnInJob(
  start: typeof spawn,
  binary: string,
  args: string[],
  cwd: string,
  env: NodeJS.ProcessEnv,
  timeout: number,
  signal?: AbortSignal,
) {
  const hostPath = fileURLToPath(new URL("./windows-job-host.js", import.meta.url));
  if (process.versions.electron) {
    return startElectronJob(hostPath, cwd, { binary, args, env }, bindJob, timeout, signal);
  }
  const host = start(process.execPath, [hostPath], {
    cwd, windowsHide: true, env: { SystemRoot: process.env.SystemRoot },
    stdio: ["pipe", "pipe", "pipe"],
  });
  if (!host.pid) {
    host.once("error", () => {}); // Node also emits the spawn failure asynchronously.
    throw Error("Could not start Windows job host");
  }
  host.stdin.on("error", () => host.kill());
  let release: ReturnType<typeof bindJob>;
  try {
    release = bindJob(host.pid);
  } catch (error) {
    host.stdin.end();
    throw error;
  }
  host.stdin.end(JSON.stringify({ binary, args, env }));
  return { child: host, release };
}
