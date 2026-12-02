const cursorPattern = /^evt_([0-9a-f]{32})_(0|[1-9][0-9]*)$/;

function cursor(value) {
    const match = typeof value === "string" && cursorPattern.exec(value);
    if (!match || BigInt(match[2]) > 9223372036854775807n) throw new Error("事件总线游标无效。");
    return { epoch: match[1], sequence: BigInt(match[2]) };
}

function integer(value) {
    if (!Number.isSafeInteger(value) || value < 0) throw new Error("事件总线序号无效。");
    return value;
}

function sourceSequence(value) {
    if (typeof value === "number") return BigInt(integer(value));
    if (typeof value !== "string" || !/^(0|[1-9][0-9]*)$/.test(value)) throw new Error("事件来源序号无效。");
    const sequence = BigInt(value);
    if (sequence > 9223372036854775807n) throw new Error("事件来源序号无效。");
    return sequence;
}

export class EventBusDecoder {
    constructor(session, snapshot) {
        const base = cursor(snapshot?.last_event_id);
        if (snapshot.epoch !== base.epoch || snapshot.state?.sessions?.length !== 1
            || snapshot.state.sessions[0].snapshot?.session_id !== session) throw new Error("快照范围或运行身份不匹配。");
        this.session = session;
        this.epoch = base.epoch;
        this.sequence = base.sequence;
        this.source = sourceSequence(snapshot.source_sequence);
        this.snapshot = snapshot.state.sessions[0].snapshot;
        this.streamSequence = 0;
    }

    decode(frame) {
        const envelope = JSON.parse(frame.data);
        if (frame.type === "server.connected") {
            if (envelope.epoch !== this.epoch) throw new Error("服务已重启，需要重新读取快照。");
            return;
        }
        if (frame.type === "server.heartbeat") return;
        if (frame.type === "server.replay_truncated") throw new Error("事件窗口失效，需要重新读取快照。");
        if (envelope.type !== frame.type || !envelope.properties) throw new Error("事件总线格式无效。");
        const properties = envelope.properties;
        if (properties.sessionID !== this.session) return;
        if (frame.type === "session.deleted") throw new Error("会话已删除，需要重新读取状态。");
        if (["message.part.delta", "message.part.updated"].includes(frame.type)) {
            if (frame.hasId) throw new Error("实时增量不能携带持久游标。");
            if (typeof properties.attemptID !== "string" || typeof properties.turnID !== "string") throw new Error("实时输出缺少尝试或 Turn 身份。");
            return { event_id: `${properties.attemptID}:${properties.turnID}:${integer(properties.streamSequence)}`,
                event_type: frame.type === "message.part.delta" ? "Token" : "ToolProgress", event_version: 1,
                durability: "transient", session_id: this.session, turn_id: properties.turnID,
                stream_sequence: ++this.streamSequence, payload: frame.type === "message.part.delta"
                    ? { text: properties.text, token_index: properties.token_index, turn_state_version: properties.turn_state_version }
                    : { operation: properties.operation, phase: properties.phase }, occurred_at: properties.occurredAt };
        }
        const position = cursor(frame.id);
        if (position.epoch !== this.epoch || envelope.id !== frame.id) throw new Error("事件身份与当前运行不匹配。");
        if (position.sequence <= this.sequence) return;
        this.sequence = position.sequence;
        const source = sourceSequence(envelope.sourceSequence);
        if (source <= this.source) return;
        this.source = source;
        if (properties.sessionSequence === undefined) return;
        const sequence = integer(properties.sessionSequence);
        if (typeof properties.eventID !== "string" || !properties.eventID
            || typeof properties.eventType !== "string" || !properties.eventType
            || integer(properties.eventVersion) === 0) throw new Error("业务事实格式无效。");
        return { event_id: properties.eventID, event_type: properties.eventType, event_version: properties.eventVersion,
            durability: "durable", session_id: this.session, turn_id: properties.turnID,
            sequence, cursor: `${this.session}:${sequence}`, payload: properties.payload, occurred_at: properties.occurredAt };
    }
}
