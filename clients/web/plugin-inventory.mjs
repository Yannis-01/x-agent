// 目录由服务端按当前信任根验签。运行状态仍来自独立的在线路由查询。
const kinds = { builtin: "内置", wasm: "WASI", worker: "原生 Worker" };
const diagnoses = {
    untrusted_signature: "签名未受信", invalid_package: "无效包", incompatible_host: "宿主不兼容",
    corrupt_installation: "安装记录损坏", unavailable: "暂不可用", revoked: "已撤销",
};
const nonempty = value => typeof value === "string" && value.isWellFormed() && Boolean(value.trim());
const safeLabel = value => nonempty(value) && value.length <= 128
    && value !== "." && value !== ".." && !/[\u0000-\u001f\u007f-\u009f]/.test(value);
const digest = value => typeof value === "string" && value.length === 64 && /^[0-9a-f]+$/.test(value);
const invalid = () => new Error("服务端返回了无效的插件清单。");

function boundPackage({ manifest, receipt } = {}) {
    if (!manifest || !receipt || receipt.receipt_version !== 1 || manifest.manifest_version !== 1
        || receipt.source !== "local_signed_zip" || typeof receipt.runtime_kind !== "string"
        || !Object.hasOwn(kinds, receipt.runtime_kind)
        || ![receipt.plugin_id, receipt.version].every(safeLabel) || ![receipt.publisher_id, receipt.key_id].every(nonempty)
        || ![receipt.package_sha256, receipt.manifest_sha256, receipt.signature_sha256, receipt.artifact_sha256].every(digest)
        || !Array.isArray(receipt.target_platforms) || !receipt.target_platforms.length || !receipt.target_platforms.every(nonempty)
        || !Array.isArray(manifest.target_platforms) || manifest.target_platforms.length !== receipt.target_platforms.length
        || !receipt.target_platforms.every((platform, index) => manifest.target_platforms[index] === platform)
        || ["plugin_id", "publisher_id", "key_id", "runtime_kind"].some(field => receipt[field] !== manifest[field])
        || receipt.version !== manifest.plugin_version
        || typeof manifest.artifact_sha256 !== "string" || manifest.artifact_sha256.toLowerCase() !== receipt.artifact_sha256
        || (manifest.replace_policy !== undefined && !["fixed", "allowlisted"].includes(manifest.replace_policy))) {
        throw invalid();
    }
    return { pluginId: receipt.plugin_id, version: receipt.version, packageSha256: receipt.package_sha256,
        runtimeKind: receipt.runtime_kind, publisherId: receipt.publisher_id, replaceable: manifest.replace_policy === "allowlisted" };
}

export function validatePluginInventory(body) {
    if (typeof body?.configured !== "boolean" || !Array.isArray(body.verified) || !Array.isArray(body.rejected)
        || (!body.configured && (body.verified.length || body.rejected.length))) {
        throw invalid();
    }
    const versions = new Set();
    function remember(plugin) {
        const key = JSON.stringify([plugin.pluginId, plugin.version]);
        if (versions.has(key)) throw invalid();
        versions.add(key);
        return plugin;
    }
    const verified = body.verified.map(entry => remember(boundPackage(entry ?? undefined)));
    const keys = new Set();
    const rejected = body.rejected.map(entry => {
        const key = entry?.directory_key;
        if (typeof key !== "string" || !key.startsWith("plugin-") || !digest(key.slice(7)) || keys.has(key)
            || typeof entry.kind !== "string" || entry.kind.length > 64 || !/^[a-z0-9_]+$/.test(entry.kind)
            || /\s/.test(entry.kind)) {
            throw invalid();
        }
        keys.add(key);
        const { kind, revocation } = entry;
        if (revocation == null) return { kind };
        if (kind !== "revoked" || !safeLabel(revocation.plugin_id) || !safeLabel(revocation.version)
            || !digest(revocation.package_sha256) || !Number.isSafeInteger(revocation.revoked_at_unix_seconds)
            || revocation.revoked_at_unix_seconds <= 0 || revocation.revoked_at_unix_seconds > 8_640_000_000_000) {
            throw invalid();
        }
        return { kind, revocation: remember({ pluginId: revocation.plugin_id, version: revocation.version,
            packageSha256: revocation.package_sha256, revokedAt: revocation.revoked_at_unix_seconds }) };
    });
    return { configured: body.configured, verified, rejected };
}

export function bindPluginInventory(ui, { isActive, inspect, onUnauthorized }) {
    const panel = ui["plugin-inventory"];
    const list = ui["plugin-inventory-entries"];
    const status = ui["plugin-inventory-status"];
    const reload = ui["plugin-inventory-refresh"];
    let current;

    function visible(view) {
        return view && view === current && isActive(view.dialog);
    }

    function make(tag, text) {
        const node = list.ownerDocument.createElement(tag);
        if (text !== undefined) node.textContent = text;
        return node;
    }

    function describe(entry, runtime) {
        if (entry.revokedAt) {
            const date = new Date(entry.revokedAt * 1_000);
            return `已撤销 · ${date.toLocaleString("zh-CN")}`;
        }
        if (runtime?.plugin_id === entry.pluginId) {
            if (runtime.active_version === entry.version && runtime.active_package_sha256 === entry.packageSha256) return "活动版本";
            if (runtime.previous_version === entry.version && runtime.previous_package_sha256 === entry.packageSha256) return "上一版本";
        }
        return "已验签";
    }

    function render() {
        const view = current;
        const show = visible(view) && !view.dialog.draft;
        panel.hidden = !show;
        reload.disabled = !show || view.loading || view.dialog.busy;
        status.textContent = show ? view.message ?? "" : "";
        const report = show ? view.report : undefined;
        const entries = report ? [...report.verified, ...report.rejected.flatMap(item => item.revocation ? [item.revocation] : [])] : [];
        list.replaceChildren(...entries.map(entry => {
            const row = make("li");
            const detail = make("div");
            const binding = describe(entry, view.dialog.runtime);
            detail.append(make("strong", `${entry.pluginId} · ${entry.version}`), make("p",
                entry.revokedAt ? binding : `${binding} · ${kinds[entry.runtimeKind]} · ${entry.publisherId}`),
            make("code", entry.packageSha256));
            const action = make("button", "读取状态");
            action.type = "button";
            action.className = "quiet";
            action.disabled = view.dialog.busy;
            action.addEventListener("click", () => {
                if (visible(view) && view.report === report && !view.dialog.draft && !view.dialog.busy) inspect(entry);
            });
            row.append(detail, action);
            return row;
        }));
    }

    async function load(view) {
        if (!visible(view)) return;
        view.request?.abort();
        const request = new AbortController();
        view.request = request;
        view.loading = true;
        view.report = undefined;
        view.message = "正在读取已验签的插件版本…";
        render();
        const pending = () => visible(view) && view.request === request && !request.signal.aborted;
        try {
            const report = await view.dialog.connection.api.pluginInventory(request.signal);
            if (!pending()) return;
            view.report = report;
            if (!report.configured) view.message = "未配置插件目录。可按插件 ID 查询运行状态。";
            else {
                const details = [...new Set(report.rejected.filter(item => !item.revocation)
                    .map(item => Object.hasOwn(diagnoses, item.kind) ? diagnoses[item.kind] : "无法验证"))];
                const checked = `已验签 ${report.verified.length} 个版本，排除 ${report.rejected.length} 项。`;
                view.message = details.length ? checked + details.join("、") + "。" : checked;
            }
        } catch (error) {
            if (!pending()) return;
            if (error?.status === 401) {
                view.message = "凭据已失效，请重新连接。";
                return onUnauthorized(error);
            }
            view.message = "插件目录不可用。可按插件 ID 查询运行状态。";
        } finally {
            if (pending()) {
                view.loading = false;
                render();
            }
        }
    }

    reload.addEventListener("click", () => {
        if (visible(current) && !current.loading && !current.dialog.busy) void load(current);
    });
    return {
        open(dialog) {
            current?.request?.abort();
            current = { dialog };
            void load(current);
        },
        reset() {
            current?.request?.abort();
            current = undefined;
            render();
        },
        render,
        refresh() { void load(current); },
        isRevoked(pluginId, version, packageSha256) {
            return current?.report?.rejected.some(({ revocation }) => revocation && revocation.pluginId === pluginId
                && revocation.version === version && revocation.packageSha256 === packageSha256) === true;
        },
    };
}
