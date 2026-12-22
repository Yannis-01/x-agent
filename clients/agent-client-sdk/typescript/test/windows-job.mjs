import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { test } from "node:test";

test("Windows job reaps Core and a child created before ready when the SDK process dies", {
  skip: process.platform !== "win32", timeout: 15000,
}, async () => {
  const coreProgram = `
    const worker = require("node:child_process").spawn(process.execPath,
      ["-e", "setInterval(()=>{},1000)"], { stdio: "ignore" });
    console.log(JSON.stringify({type:"codeagent.server.ready", base_url:"http://localhost",
      auth:{token:JSON.stringify([process.pid,worker.pid])}}));
    setInterval(()=>{},1000);
  `;
  const program = `
    import { createCodeAgentServer } from ${JSON.stringify(new URL("../dist/v2/index.js", import.meta.url).href)};
    const server = await createCodeAgentServer({
      cwd:process.cwd(),configDir:process.cwd(),binaryPath:process.execPath,
      binaryArgs:["-e", ${JSON.stringify(coreProgram)}, "--"],processMonitoringEnabled:false,
    });
    console.log(JSON.stringify([server.pid,...JSON.parse(server.token)]));
  `;
  const parent = spawn(process.execPath, ["--input-type=module", "-e", program], {
    stdio: ["ignore", "pipe", "inherit"],
  });
  const exited = once(parent, "exit");
  const lines = createInterface({ input: parent.stdout });
  const descendants = [];
  const alive = (pid) => {
    try { process.kill(pid, 0); return true; }
    catch (e) { if (e.code === "ESRCH") return false; throw e; }
  };
  try {
    const line = await lines[Symbol.asyncIterator]().next();
    assert.equal(line.done, false);
    const [reported, core, worker] = JSON.parse(line.value);
    descendants.push(core, worker);
    assert.equal(reported, core);
    assert.ok(descendants.every(alive));
    parent.kill("SIGKILL");
    await exited;
    for (let i = 0; i < 100 && descendants.some(alive); i++) await delay(25);
    assert.ok(descendants.every((pid) => !alive(pid)));
  } finally {
    lines.close();
    parent.kill();
    for (const pid of descendants) if (alive(pid)) process.kill(pid, "SIGKILL");
  }
});

test("Electron main starts Core in a Windows job and closes it", {
  skip: process.platform !== "win32" || !process.env.CODEAGENT_TEST_ELECTRON,
  timeout: 30000,
}, async (t) => {
  const { mkdtemp, writeFile, rm, readFile } = await import("node:fs/promises");
  const { join } = await import("node:path");
  const { tmpdir } = await import("node:os");
  const dir = await mkdtemp(join(tmpdir(), "sdk-electron-"));
  let electron;
  try {
    const core = 'console.log(JSON.stringify({type:"codeagent.server.ready",base_url:"http://localhost",auth:{token:String(process.pid)}}));setInterval(()=>{},1000)';
    await writeFile(join(dir, "package.json"), JSON.stringify({ name: "sdk-test", main: "main.cjs" }));
    await writeFile(join(dir, "main.cjs"), `
      const { app } = require("electron");
      const fs = require("node:fs");
      app.whenReady().then(async () => {
        const { createCodeAgentServer } = await import(${JSON.stringify(new URL("../dist/v2/index.js", import.meta.url).href)});
        const warnings = [];
        const server = await createCodeAgentServer({
          cwd:__dirname, configDir:__dirname, binaryPath:${JSON.stringify(process.execPath)},
          binaryArgs:["-e",${JSON.stringify(core)},"--"], processMonitoringEnabled:false,
          onLog:(level, msg)=>{if(level==="warn") warnings.push(msg)},
          runtime:{fetch:async()=>new Response(null)}, timeoutMs:10000,
        });
        try { fs.writeFileSync("result.json", JSON.stringify([server.pid, Number(server.token),warnings])); }
        finally { await server.close(); }
        app.exit(0);
      }).catch(e=>{console.error(e);app.exit(1)});
    `);
    electron = spawn(process.env.CODEAGENT_TEST_ELECTRON, [dir], { cwd: dir, stdio: "inherit", signal: t.signal });
    const [code] = await once(electron, "exit");
    assert.equal(code, 0);
    const [reported, actual, warnings] = JSON.parse(await readFile(join(dir, "result.json"), "utf8"));
    assert.equal(reported, actual);
    assert.deepEqual(warnings, []);
    assert.throws(() => process.kill(actual, 0), { code: "ESRCH" });
  } finally {
    electron?.kill();
    await rm(dir, { recursive: true, force: true });
  }
});

test("Electron helper failure reaps the utility process before returning", async (t) => {
  const { default: Module } = await import("node:module");
  const { EventEmitter } = await import("node:events");
  const { startElectronJob } = await import("../dist/electron-job.js");
  const load = Module._load;
  const host = new EventEmitter();
  t.mock.method(Module, "_load", function (id, ...args) {
    if (id === "electron") return { utilityProcess: { fork: () => host } };
    return load.call(this, id, ...args);
  });
  for (const failure of ["invalid handshake", "timeout", "cancel", "postMessage"]) {
    const controller = new AbortController();
    const actions = [];
    Object.assign(host, {
      pid: 12, stdout: {}, stderr: {},
      postMessage() { throw Error("port closed"); },
      kill() {
        actions.push("kill");
        setImmediate(() => { actions.push("exit"); host.emit("exit", 1); });
      },
    });
    const start = startElectronJob("script.js", ".", { binary: "core", args: [], env: {} }, () => {
      actions.push("bind");
      return async () => { actions.push("release"); };
    }, failure === "timeout" ? 5 : 1000, controller.signal);
    if (failure === "cancel") controller.abort();
    if (failure === "postMessage") host.emit("message", "codeagent.job.ready");
    if (failure === "invalid handshake") host.emit("message", "wrong");
    await assert.rejects(start);
    assert.deepEqual(actions, failure === "postMessage"
      ? ["bind", "kill", "release", "exit"] : ["kill", "exit"]);
  }
});

test("job host reports missing Core before PID without echoing launch credentials", {
  timeout: 5000,
}, async () => {
  const { fileURLToPath } = await import("node:url");
  const host = spawn(process.execPath, [fileURLToPath(new URL("../dist/windows-job-host.js", import.meta.url))]);
  const closed = once(host, "close");
  let stdout = "", stderr = "";
  host.stdout.on("data", chunk => stdout += chunk);
  host.stderr.on("data", chunk => stderr += chunk);
  host.stdin.end(JSON.stringify({
    binary: "missing-launcher-004-core", args: ["private-argument"],
    env: { ...process.env, SDK_API_KEY: "private-key" },
  }));
  assert.equal((await closed)[0], 1);
  assert.deepEqual(JSON.parse(stdout), { jobSpawnError: "ENOENT" });
  assert.equal(stderr, "");
});
