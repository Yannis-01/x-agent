// 临时 Token 草稿和工具进度只属于当前订阅连接。

const MAX_DRAFT_LENGTH = 32 * 1024;
const MAX_TURNS = 16;
const phases = new Map([
    ["started", "执行中"], ["completed", "执行完成"], ["approval_required", "等待审批"],
    ["denied", "已拒绝"], ["failed", "执行失败"],
]);
const operations = new Map([
    ["uppercase", "转为大写"], ["count_characters", "统计字符"], ["save_artifact", "保存产物"],
]);

export function isPreviewSignal(event) {
    return event.durability === "transient" && ["Token", "ToolProgress"].includes(event.event_type);
}

export class LivePreview {
    sequence = 0;
    drafts = new Map();

    accept(event, payload, currentVersion) {
        const { turn_id: turn, stream_sequence: sequence } = event;
        if (typeof turn !== "string" || !turn || !Number.isSafeInteger(sequence) || sequence <= this.sequence
            || event.sequence != null || event.cursor != null) return false;
        let draft = this.drafts.get(turn) ?? { text: "", progress: undefined };
        if (event.event_type === "Token") {
            const { text, token_index: index, turn_state_version: version } = payload ?? {};
            if (typeof text !== "string" || !text || !Number.isSafeInteger(index) || index < 1
                || !Number.isSafeInteger(version) || version < (currentVersion ?? 0)
                || version < (draft.version ?? 0)) return false;
            if (draft.version !== undefined && draft.version !== version) draft = { text: "" };
            const lastIndex = draft.tokenIndex ?? 0;
            if (index <= lastIndex) return false;
            // 实时信号丢失后，仅展示连续后缀，避免把不相邻的正文误拼为完整回复。
            if (index !== lastIndex + 1) {
                draft.text = "";
                draft.incomplete = true;
            }
            draft.incomplete ||= draft.text.length + text.length > MAX_DRAFT_LENGTH;
            draft.text = (draft.text + text).slice(0, MAX_DRAFT_LENGTH);
            draft.version = version;
            draft.tokenIndex = index;
        } else {
            const phase = phases.get(payload?.phase);
            const operation = operations.get(payload?.operation);
            if (!phase || !operation) return false;
            draft.progress = `${operation} · ${phase}`;
        }
        this.sequence = sequence;
        this.drafts.set(turn, draft);
        if (this.drafts.size > MAX_TURNS) this.drafts.delete(this.drafts.keys().next().value);
        return true;
    }

    clear() {
        const changed = this.drafts.size !== 0;
        this.drafts.clear();
        this.sequence = 0;
        return changed;
    }
}
