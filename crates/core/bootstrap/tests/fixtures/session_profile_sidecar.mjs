// NDJSON peer for the SP-31 integration harness. Only routing metadata is recorded.
import { appendFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const plugins = new Map();
const send = message => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
let trace;
const log = item => appendFileSync(trace, JSON.stringify(item) + "\n");

for await (const line of createInterface({ input: process.stdin })) {
    const { id, method, params: p } = JSON.parse(line);
    if (method === "unit/initialize") {
        send({ id, result: { protocolVersion: "0.2", adapters: [],
            methods: ["unit/initialize", "plugin/load", "hook/invoke"],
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
        send({ id, result: { pluginId: p.pluginId, loadSeq: plugins.size } });
    } else if (method === "hook/invoke" || method === "event/notify") {
        const targets = p.batch ?? p.pluginIds ?? [...plugins.keys()];
        const sid = p.ctx?.sessionID ?? p.payload?.sessionID;
        for (const plugin of targets) {
            log({ method, plugin, sid, valid: plugins.get(plugin).matches(sid) });
        }
        if (id !== undefined) {
            send({ id, result: { plugins: targets.map(pluginId => ({ pluginId, outcome: "ok" })) } });
        }
    } else if (method === "unit/shutdown") {
        send({ id, result: {} });
        break;
    }
}
