// The launcher owns the job and authorizes exactly one spawn over a private pipe.
import { spawn } from "node:child_process";

interface LaunchRequest {
  binary: string;
  args: string[];
  env: NodeJS.ProcessEnv;
}

const port = (process as NodeJS.Process & {
  parentPort?: {
    once(event: "message", listener: (event: { data: LaunchRequest }) => void): void;
    postMessage(message: string): void;
  };
}).parentPort;

function startCore({ binary, args, env }: LaunchRequest) {
  const core = spawn(binary, args, { env, windowsHide: true, stdio: ["ignore", "pipe", "inherit"] });
  core.once("error", () => { if (port) process.exit(1); process.exitCode = 1; });
  core.once("spawn", () => {
    process.stdout.write(JSON.stringify({ jobCorePid: core.pid }) + "\n");
    core.stdout.pipe(process.stdout, { end: false });
  });
  core.once("exit", (code) => {
    // Descendants may hold stdout open. Let the launcher observe our exit and close the job.
    core.stdout.destroy();
    if (port) process.exit(code ?? 1);
    process.exitCode = code ?? 1;
  });
}

if (port) {
  port.once("message", ({ data }) => startCore(data));
  port.postMessage("codeagent.job.ready");
} else {
  const chunks: Buffer[] = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  if (chunks.length) {
    try {
      startCore(JSON.parse(Buffer.concat(chunks).toString()));
    } catch {
      // A truncated launch message can contain environment secrets.
      process.exitCode = 1;
    }
  }
}
