// 分支只接受当前会话的存储投影。历史快照和表单输入不能决定切点。

const control = /[\u0000-\u001f\u007f-\u009f]/;
const label = value => typeof value === "string" && Boolean(value.trim()) && !control.test(value);
export const validBranchId = value => label(value) && !value.includes(":");
export const isForkEventId = label;

export class SessionBranches {
    #sessionId;
    #selected;
    records = new Map();
    sequence = -1;

    constructor(sessionId) { this.#sessionId = sessionId; }

    get selected() {
        const item = this.records.get(this.#selected);
        return item && { session_id: this.#sessionId, ...item };
    }

    select(branchId) {
        if (!this.records.has(branchId)) return false;
        this.#selected = branchId;
        return true;
    }

    clearSelection() { this.#selected = undefined; }

    ensureSelection() {
        if (this.records.has(this.#selected)) return;
        const defaultBranch = `branch-${this.#sessionId}`;
        this.#selected = this.records.has(defaultBranch) ? defaultBranch : this.records.keys().next().value;
    }

    restore(snapshot) {
        if (snapshot.session_id !== this.#sessionId) throw new Error("分支快照不属于当前会话。");
        const catalog = snapshot.branch_catalog;
        if (catalog == null) return false;
        if (!Number.isSafeInteger(catalog.last_sequence) || catalog.last_sequence < 0 || !Array.isArray(catalog.branches)) {
            throw new Error("分支目录格式无效。");
        }
        if (catalog.last_sequence < this.sequence || (catalog.last_sequence === this.sequence && this.records.size !== 0)) return false;
        const next = new Map();
        for (const item of catalog.branches) {
            if (!validBranchId(item?.branch_id) || next.has(item.branch_id)
                || (item.parent_branch_id !== null && !validBranchId(item.parent_branch_id))
                || item.parent_branch_id === item.branch_id || !isForkEventId(item.latest_fork_event_id)) {
                throw new Error("分支目录条目无效。");
            }
            const { branch_id, parent_branch_id, latest_fork_event_id } = item;
            next.set(branch_id, { branch_id, parent_branch_id, latest_fork_event_id });
        }
        for (const item of next.values()) {
            if (item.parent_branch_id !== null && !next.has(item.parent_branch_id)) {
                throw new Error("分支缺少同一会话的父分支。");
            }
        }
        this.records = next;
        this.sequence = catalog.last_sequence;
        this.ensureSelection();
        return true;
    }
}

export function bindBranches(ui, { getSelection, canWrite, renderSession, onUnauthorized, onMissing, onRecoveryRequired }) {
    const panel = ui["branches-panel"];
    const choice = ui["branch-select"];
    const input = ui["branch-name"];
    const submit = ui["branch-create"];
    const status = ui["branch-status"];

    function active(current) {
        return current && getSelection() === current && !current.abort.signal.aborted;
    }

    function writable(current) {
        return active(current) && current.connection.sessionBranches && canWrite(current)
            && current.projection.acceptsTurns;
    }

    function available(current) {
        return writable(current) && !current.lifecyclePending && !current.deletionPending && !current.deleteDraft
            && !current.branchOperation && !current.submittingTurn && !current.resumePending;
    }

    function reset() {
        input.value = "";
        choice.replaceChildren();
        delete choice.dataset.branches;
        status.textContent = "";
        panel.hidden = true;
    }

    function render(current) {
        if (!active(current)) return;
        const branches = current.projection.branches;
        if (!current.connection.sessionBranches || !writable(current) || branches.sequence < 0 || !branches.records.size) {
            if (!writable(current)) {
                // 进入只读、归档或权限失效时放弃旧分支选择和请求草稿。
                branches.clearSelection();
                current.branchDraft = undefined;
                current.branchMessage = undefined;
                current.branchOperation?.abort();
                current.branchOperation = undefined;
                reset();
            } else {
                panel.hidden = true;
            }
            return;
        }
        branches.ensureSelection();
        panel.hidden = false;
        const selected = branches.selected?.branch_id;
        const stamp = JSON.stringify([...branches.records.keys()]);
        if (choice.dataset.branches !== stamp) {
            choice.replaceChildren(...[...branches.records.keys()].map(id => {
                const option = document.createElement("option");
                option.value = id;
                option.textContent = id;
                return option;
            }));
            choice.dataset.branches = stamp;
        }
        choice.value = selected;
        choice.disabled = !available(current);
        input.disabled = choice.disabled;
        submit.disabled = choice.disabled;
        status.textContent = current.branchMessage ?? "";
        if (current.projection.branchCreatedSequence > branches.sequence && !current.branchOperation
            && current.branchRefreshSequence !== current.projection.branchCreatedSequence) {
            current.branchRefreshSequence = current.projection.branchCreatedSequence;
            void refresh(current).then(changed => {
                if (changed && active(current)) renderSession(current);
            }).catch(error => loseAccess(current, error));
        }
    }

    async function refresh(current, signal = current.abort.signal) {
        const snapshot = await current.connection.api.snapshot(current.projection.sessionId, signal);
        if (!active(current) || signal.aborted) return false;
        if (current.projection.observeRecovery(snapshot)) {
            renderSession(current);
            return false;
        }
        current.projection.branches.restore(snapshot);
        current.projection.recordSession(snapshot);
        if (!writable(current)) {
            renderSession(current);
            return false;
        }
        return true;
    }

    function loseAccess(current, error) {
        if (!active(current)) return;
        if (error?.status === 401) onUnauthorized(error);
        if ([403, 404].includes(error?.status)) onMissing(current, error);
    }

    choice.addEventListener("change", () => {
        const current = getSelection();
        if (!available(current)) return;
        current.projection.branches.select(choice.value);
        renderSession(current);
    });

    ui["create-branch"].addEventListener("submit", async event => {
        event.preventDefault();
        const current = getSelection();
        const branchId = input.value.trim();
        if (!available(current) || !validBranchId(branchId)) return;
        const branches = current.projection.branches;
        const parent = branches.selected?.branch_id;
        if (!parent) return;
        const operation = new AbortController();
        const signal = AbortSignal.any([operation.signal, current.abort.signal]);
        current.branchOperation = operation;
        current.branchMessage = "正在创建分支…";
        renderSession(current);
        try {
            if (current.branchDraft?.branch_id !== branchId || current.branchDraft.parent_branch_id !== parent) {
                if (!await refresh(current, signal)) return;
                const cut = branches.records.get(parent)?.latest_fork_event_id;
                if (!cut) throw new Error("父分支已不可用。");
                current.branchDraft = Object.freeze({ branch_id: branchId, parent_branch_id: parent, fork_event_id: cut });
            }
            const receipt = await current.connection.api.createBranch(current.projection.sessionId, current.branchDraft, signal);
            if (!await refresh(current, signal)) return;
            if (!branches.select(receipt.branch_id)) throw new Error("尚未读取到新分支。");
            input.value = "";
            current.branchDraft = undefined;
            current.branchMessage = "分支已创建，后续 Turn 将提交到该分支。";
        } catch (error) {
            if (!active(current) || signal.aborted) return;
            if ([401, 403, 404].includes(error?.status)) return loseAccess(current, error);
            if (error?.status === 409 && error.code === "session_recovery_required") return onRecoveryRequired?.(current);
            if (error?.status && !error.retryable) current.branchDraft = undefined;
            current.branchMessage = error?.status === 409 && !error.retryable
                ? "分支标识或当前状态冲突。" : "暂未确认分支创建结果，可重试原请求。";
        } finally {
            if (active(current) && current.branchOperation === operation) {
                current.branchOperation = undefined;
                renderSession(current);
            }
        }
    });
    return { reset, render };
}
