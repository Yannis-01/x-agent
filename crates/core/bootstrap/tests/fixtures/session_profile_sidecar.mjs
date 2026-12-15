// NDJSON peer for the SP-31 integration harness. Only routing metadata is recorded.
import { appendFileSync } from "node:fs";
import { Socket, connect } from "node:net";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const pipe = process.env.CODEAGENT_UNIT_CHANNEL;
const channel = pipe ? connect(pipe) : new Socket({ fd: 3, readable: true, writable: true });
const send = message => channel.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
const methods = [
    "unit/initialize", "unit/shutdown", "plugin/load", "plugin/unload",
    "hook/invoke", "tool/execute", "event/notify", "event/truncated", "service/result", "signal/abort",
    "manifest/report", "event/ack",
];
const plugins = new Map();
let loadSeq = 0;
let trace;
const log = item => appendFileSync(trace, JSON.stringify(item) + "\n");

for await (const line of createInterface({ input: channel, crlfDelay: Infinity })) {
    const { id, method, params: p } = JSON.parse(line);
    if (method === "unit/initialize") {
        send({ id, result: { protocolVersion: "0.2", adapters: [],
            methods,
            isolation: { envFiltered: true, channel: "application-port" } } });
    } else if (method === "plugin/load") {
        trace = join(dirname(p.entry), "routing.ndjson");
        log({ method, plugin: p.pluginId, sessions: p.grants[0].sessionIds,
            capabilities: p.grants[0].capabilities,
            leaked: Object.keys(process.env).some(key => key.startsWith("CODEAGENT_SESSION_PROFILE_")) });
        plugins.set(p.pluginId, await import(pathToFileURL(p.entry).href));
        send({ method: "manifest/report", params: { pluginId: p.pluginId, tools: [], commands: [],
            hooks: [{ event: "chat/message", phase: "before", hook: "chat.message", mode: "chain" }],
            subscriptions: [] } });
        send({ id, result: { pluginId: p.pluginId, loadSeq: ++loadSeq } });
    } else if (method === "plugin/unload") {
        plugins.delete(p.pluginId);
        send({ id, result: {} });
    } else if (method === "hook/invoke") {
        const sid = p.ctx.sessionID;
        for (const plugin of p.batch) {
            log({ method, plugin, sid, valid: plugins.get(plugin)?.matches(sid) ?? false });
        }
        send({ id, result: { plugins: p.batch.map(pluginId => ({ pluginId, outcome: "ok" })) } });
    } else if (method === "event/notify") {
        // An untargeted event is a broadcast. Record every recipient so a scope leak fails SP-31.
        const sid = p.payload?.sessionID;
        for (const plugin of p.pluginIds ?? plugins.keys()) {
            log({ method, plugin, sid, valid: plugins.get(plugin)?.matches(sid) ?? false });
            send({ method: "event/ack", params: { pluginId: plugin, cursor: p.id } });
        }
    } else if (method === "tool/execute") {
        send({ id, error: { code: -32000, message: "profile fixture provides no tools" } });
    } else if (["event/truncated", "service/result", "signal/abort"].includes(method)) {
        // This peer has no pending SDK requests or long-running handlers.
        continue;
    } else if (method === "unit/shutdown") {
        send({ id, result: {} });
        break;
    } else if (id !== undefined && method) {
        send({ id, error: { code: -32601, message: "method not found" } });
    }
}
channel.end();
