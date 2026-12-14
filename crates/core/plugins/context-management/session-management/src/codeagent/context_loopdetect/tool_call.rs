//! 工具复读检测：滑动窗口 + 频率阈值 + 整链间隔否决。
//!
//! # 判定
//!
//! 1. key = `{name}:{JSON.stringify(input)}`，按 FNV-1a 32 位 hash 入史（AR-LD-T01）；
//! 2. 窗口固定 [`ToolCallLoopConfig::window_size`] 条最近的工具调用，
//!    窗口内相同 key 的次数达到 [`ToolCallLoopConfig::repeat_threshold`] 才进入下一步（T02）；
//! 3. 只有在次数达标后才检查间隔：该 key 在窗口内的**所有相邻间隔都必须小于**
//!    [`ToolCallLoopConfig::max_interval_ms`]，任一达到上限即整次否决（T03，慢速轮询防误报）。
//!
//! 与内容检测器是**独立实例**，不共用任何状态（T04）。

use std::collections::VecDeque;

use context_management_contracts::context::context_loopdetect::{
    LoopDetectionResult, LoopType, ToolCallLoopConfig,
};

use super::feedback::truncate_chars;

/// 复读对象摘要的最大字符数。
const DETAIL_MAX_CHARS: usize = 200_usize;

/// 窗口里的一条工具调用记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ToolCallRecord {
    /// `{name}:{JSON.stringify(input)}` 的 FNV-1a 32 位 hash。
    key: u32,
    /// 调用发生的时间戳（毫秒）。
    at_ms: u64,
}

/// 工具复读检测器（每会话一份，与内容检测器独立）。
pub(super) struct ToolCallDetector {
    config: ToolCallLoopConfig,
    window: VecDeque<ToolCallRecord>,
    detected: Option<LoopDetectionResult>,
    retry_count: u32,
    loop_detected: bool,
    skip_detection: bool,
    /// 连续非工具复读轮计数（自愈重置依据）。
    non_tool_loop_turns: u32,
}

impl ToolCallDetector {
    /// 用配置构造检测器。
    pub(super) fn new(config: &ToolCallLoopConfig) -> Self {
        Self {
            config: config.clone(),
            window: VecDeque::with_capacity(config.window_size.saturating_add(1_usize)),
            detected: None,
            retry_count: 0_u32,
            loop_detected: false,
            skip_detection: false,
            non_tool_loop_turns: 0_u32,
        }
    }

    /// 记录一次工具调用并检测。
    pub(super) fn check(
        &mut self,
        now_ms: u64,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> LoopDetectionResult {
        if !self.config.enabled || self.skip_detection {
            return LoopDetectionResult::none();
        }
        if let Some(cached) = &self.detected {
            return cached.clone();
        }
        // 只增量计算 key 的 hash：工具入参可能很大，不为了入史把整段 JSON 拼成字符串。
        let key = call_key_hash(tool_name, input);
        self.window.push_back(ToolCallRecord { key, at_ms: now_ms });
        while self.window.len() > self.config.window_size {
            self.window.pop_front();
        }

        let count = self
            .window
            .iter()
            .filter(|record| record.key == key)
            .count();
        if count < self.config.repeat_threshold {
            return LoopDetectionResult::none();
        }
        // 间隔检查只在次数达标后进行：整链任一相邻间隔超限即整次否决。
        let mut previous: Option<u64> = None;
        for record in self.window.iter().filter(|record| record.key == key) {
            if let Some(last) = previous
                && record.at_ms.saturating_sub(last) >= self.config.max_interval_ms
            {
                return LoopDetectionResult::none();
            }
            previous = Some(record.at_ms);
        }

        self.retry_count = self.retry_count.saturating_add(1_u32);
        self.loop_detected = true;
        // 只有命中时才拼一次完整体，用于反馈文案里的复读对象摘要。
        let result = LoopDetectionResult::hit(
            LoopType::ConsecutiveIdenticalToolCalls,
            truncate_chars(&call_key(tool_name, input), DETAIL_MAX_CHARS),
            u32::try_from(count).unwrap_or(u32::MAX),
        );
        self.detected = Some(result.clone());
        result
    }

    /// 清理本轮的命中缓存与命中标志；窗口跨轮保留（慢速轮询的重复序列要跨轮累计）。
    pub(super) fn reset(&mut self) {
        self.detected = None;
        self.loop_detected = false;
    }

    /// 中止后清理命中缓存，但保留"本轮已命中"标志与调用窗口。
    pub(super) fn clear_hit_cache(&mut self) {
        self.detected = None;
    }

    /// 设置放养标志。
    pub(super) fn set_skip_detection(&mut self, skip: bool) {
        self.skip_detection = skip;
    }

    /// 一轮结束后的自愈计数：连续 `self_heal_turns` 轮非工具复读后清零重试次数。
    pub(super) fn record_turn(&mut self, tool_loop_turn: bool) {
        let (retry_count, non_tool_loop_turns) = next_self_heal(
            self.retry_count,
            self.non_tool_loop_turns,
            tool_loop_turn,
            self.config.self_heal_turns,
        );
        self.retry_count = retry_count;
        self.non_tool_loop_turns = non_tool_loop_turns;
    }

    pub(super) fn loop_detected(&self) -> bool {
        self.loop_detected
    }

    pub(super) fn retry_count(&self) -> u32 {
        self.retry_count
    }

    pub(super) fn skip_detection(&self) -> bool {
        self.skip_detection
    }

    pub(super) fn non_tool_loop_turns(&self) -> u32 {
        self.non_tool_loop_turns
    }
}

/// 自愈计数的纯函数形式，便于单测（T06）。
///
/// - 本轮是工具复读轮：连续非复读轮计数清零，重试计数保留；
/// - 本轮不是工具复读轮：连续计数加一，达到 `self_heal_turns` 时把重试计数与连续计数一起清零。
pub(super) fn next_self_heal(
    retry_count: u32,
    non_tool_loop_turns: u32,
    tool_loop_turn: bool,
    self_heal_turns: u32,
) -> (u32, u32) {
    if tool_loop_turn {
        return (retry_count, 0_u32);
    }
    let turns = non_tool_loop_turns.saturating_add(1_u32);
    if turns >= self_heal_turns {
        (0_u32, 0_u32)
    } else {
        (retry_count, turns)
    }
}

/// 工具调用 key 的增量 FNV-1a 32 位 hash：与拼接整段 JSON 后求 hash 等价。
///
/// 入参可能很大（例如一次写入整份文件），只为入史就构造完整字符串会带来瞬时的成倍内存。
/// 这里把 `serde_json` 的分片写入直接喂给 hasher，序列化形状与 [`call_key`] 完全一致。
pub(super) fn call_key_hash(tool_name: &str, input: &serde_json::Value) -> u32 {
    use std::io::Write as _;
    let mut writer = Fnv1a32::new();
    let _ = writer.write_all(tool_name.as_bytes());
    let _ = writer.write_all(b":");
    let _ = serde_json::to_writer(&mut writer, input);
    writer.finish()
}

/// 只做 hash 的 `io::Write` 实现。
struct Fnv1a32 {
    hash: u32,
}

impl Fnv1a32 {
    const OFFSET_BASIS: u32 = 2_166_136_261_u32;
    const PRIME: u32 = 16_777_619_u32;

    fn new() -> Self {
        Self {
            hash: Self::OFFSET_BASIS,
        }
    }

    fn finish(self) -> u32 {
        self.hash
    }
}

impl std::io::Write for Fnv1a32 {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        for byte in bytes {
            self.hash ^= u32::from(*byte);
            self.hash = self.hash.wrapping_mul(Self::PRIME);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 工具调用的规范化 key：`{name}:{JSON.stringify(input)}`。
///
/// `serde_json::to_string` 与 `JSON.stringify` 的紧凑输出等价（无多余空白、键序按插入序）。
pub(super) fn call_key(tool_name: &str, input: &serde_json::Value) -> String {
    let input = serde_json::to_string(input).unwrap_or_default();
    format!("{tool_name}:{input}")
}

/// FNV-1a 32 位 hash。
///
/// 生产路径用 [`call_key_hash`] 增量计算；这里保留整段字节的版本给单测做等价性对照。
#[cfg(test)]
pub(super) fn fnv1a_32(bytes: &[u8]) -> u32 {
    const OFFSET_BASIS: u32 = 2_166_136_261_u32;
    const PRIME: u32 = 16_777_619_u32;
    let mut hash = OFFSET_BASIS;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_loopdetect/tool_call.rs"]
mod tests;
