//! 内容复读检测：流式历史累积、触发节流、检测前守卫与双层 SAM 检测。
//!
//! # 触发节流
//!
//! 两个触发条件相互独立，任一满足即触发对应层（AR-LD-C01 / C02）：
//!
//! - 密集层：距上次密集检测已满 [`LoopDetectorConfig::timer_trigger_ms`]（定时器条件），
//!   或自上次密集检测以来累计的增量达到 [`LoopDetectorConfig::dense_trigger_chars`]；
//! - 稀疏层：自上次稀疏检测以来累计的增量达到
//!   [`LoopDetectorConfig::sparse_trigger_chars`]。
//!
//! # 检测前守卫（AR-LD-C03）
//!
//! 剥离代码围栏 → 去重连续重复字符 → 归一化后长度不足直接返回未检测 → SAM 构建与检测整体
//! 兜底（Rust 侧用 `catch_unwind` 对应源码的 try/catch），异常按未检测处理并记 warn。

use context_management_contracts::context::context_loopdetect::{
    ContentDeltaKind, LoopDetectionResult, LoopDetectorConfig, LoopType,
};

use super::LOG_TARGET;
use super::feedback::truncate_chars;
use super::filters::FalsePositiveFilter;
use super::sam;

/// 复读对象摘要的最大字符数：模型输出不整段进入载荷与反馈文案。
const DETAIL_MAX_CHARS: usize = 200_usize;

/// 一段输出结束后流式历史保留的容量（字节）。
///
/// 流式历史峰值可达 [`LoopDetectorConfig::stream_history_max_chars`] 个字符（默认 5 万，
/// 中文约 150 KiB）；不收缩的话，空闲会话会一直占着这块容量。清空时只保留少量容量，
/// 下一段输出重新增长即可。
const HISTORY_RETAIN_BYTES: usize = 8 * 1024_usize;

/// 检测层。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer {
    Dense,
    Sparse,
}

impl Layer {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dense => "dense",
            Self::Sparse => "sparse",
        }
    }
}

/// 内容复读检测器（每会话一份）。
pub(super) struct ContentDetector {
    config: LoopDetectorConfig,
    filter: FalsePositiveFilter,
    /// 流式历史（尾部不超过 `stream_history_max_chars` 个字符）。
    history: String,
    /// `history` 的字符数缓存，避免每次重算。
    history_chars: usize,
    /// 自上次密集检测以来累计的增量子符数。
    pending_dense: usize,
    /// 自上次稀疏检测以来累计的增量字符数。
    pending_sparse: usize,
    /// 上次密集检测的时间戳（毫秒）。
    last_dense_check_ms: u64,
    /// 已命中的结果：命中后幂等返回同一份结果。
    detected: Option<LoopDetectionResult>,
    /// 当前累积的助手消息标识；换消息时清空本段流式状态。
    message_id: String,
    /// 累计重试次数（L1/L2 升级依据）。
    retry_count: u32,
    /// 本轮是否已命中。
    loop_detected: bool,
    /// 放养标志：置位后检测彻底短路，`reset` 不清除。
    skip_detection: bool,
}

impl ContentDetector {
    /// 用配置与会话起始时间构造检测器。
    pub(super) fn new(config: &LoopDetectorConfig, now_ms: u64) -> Self {
        Self {
            config: config.clone(),
            filter: FalsePositiveFilter::new(&config.filter),
            history: String::new(),
            history_chars: 0_usize,
            pending_dense: 0_usize,
            pending_sparse: 0_usize,
            last_dense_check_ms: now_ms,
            detected: None,
            message_id: String::new(),
            retry_count: 0_u32,
            loop_detected: false,
            skip_detection: false,
        }
    }

    /// 追加一段流式增量并检测。
    ///
    /// 流式历史按 `session_id + message_id` 累积：`kind` 区分 text / thinking，但两个通道追加
    /// 到同一份流式历史（与源码一致）；`message_id` 变化视为新的一段流式输出，历史与命中缓存
    /// 清空，重试计数与放养标志保留（L2 升级只看重试计数）。
    pub(super) fn check(
        &mut self,
        now_ms: u64,
        message_id: &str,
        _kind: ContentDeltaKind,
        delta: &str,
    ) -> LoopDetectionResult {
        if !self.config.enabled || self.skip_detection {
            return LoopDetectionResult::none();
        }
        if self.message_id != message_id {
            self.clear_message_state(now_ms);
            self.message_id = message_id.to_owned();
        }
        if let Some(cached) = &self.detected {
            return cached.clone();
        }
        if delta.is_empty() {
            return LoopDetectionResult::none();
        }
        self.append(delta);

        let timer_due =
            now_ms.saturating_sub(self.last_dense_check_ms) >= self.config.timer_trigger_ms;
        let dense_due = timer_due || self.pending_dense >= self.config.dense_trigger_chars;
        if dense_due {
            self.pending_dense = 0_usize;
            self.last_dense_check_ms = now_ms;
            if let Some(result) = self.run_layer(Layer::Dense) {
                return self.record_hit(result);
            }
        }
        if self.pending_sparse >= self.config.sparse_trigger_chars {
            self.pending_sparse = 0_usize;
            if let Some(result) = self.run_layer(Layer::Sparse) {
                return self.record_hit(result);
            }
        }
        LoopDetectionResult::none()
    }

    /// 命中：写入缓存、累加重试次数，返回结果副本。
    fn record_hit(&mut self, result: LoopDetectionResult) -> LoopDetectionResult {
        self.retry_count = self.retry_count.saturating_add(1_u32);
        self.loop_detected = true;
        self.detected = Some(result.clone());
        result
    }

    /// 清理本轮的检测中间态：历史、触发计数、命中缓存与命中标志；保留重试次数与放养标志。
    pub(super) fn reset(&mut self, now_ms: u64) {
        self.clear_message_state(now_ms);
        self.message_id.clear();
    }

    /// 中止后清空流式历史与命中缓存，但保留"本轮已命中"标志。
    ///
    /// 命中缓存不能带进下一次模型响应（否则下一个请求的第一个分片就会再次命中），
    /// 而 `loop_detected` 是轮次内的事实，仍供状态查询与轮末自愈使用。
    pub(super) fn clear_hit_cache(&mut self, now_ms: u64) {
        self.clear_message_state(now_ms);
        self.message_id.clear();
        self.loop_detected = true;
    }

    /// 清空一段流式输出的中间态（换消息与 `reset` 共用）。
    fn clear_message_state(&mut self, now_ms: u64) {
        self.history.clear();
        if self.history.capacity() > HISTORY_RETAIN_BYTES {
            // 一段输出结束后立即把峰值容量还给分配器：空闲会话只留少量缓冲。
            self.history.shrink_to(HISTORY_RETAIN_BYTES);
        }
        self.history_chars = 0_usize;
        self.pending_dense = 0_usize;
        self.pending_sparse = 0_usize;
        self.last_dense_check_ms = now_ms;
        self.detected = None;
        self.loop_detected = false;
    }

    /// 设置放养标志。
    pub(super) fn set_skip_detection(&mut self, skip: bool) {
        self.skip_detection = skip;
    }

    /// 一轮结束后的计数自愈：本轮没有内容复读时把重试计数清零。
    pub(super) fn record_turn(&mut self, content_loop_turn: bool) {
        if !content_loop_turn {
            self.retry_count = 0_u32;
        }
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

    /// 追加增量并维持尾部上限。
    fn append(&mut self, delta: &str) {
        self.history.push_str(delta);
        self.history_chars = self.history_chars.saturating_add(delta.chars().count());
        let max = self.config.stream_history_max_chars;
        if self.history_chars <= max {
            self.pending_dense = self.pending_dense.saturating_add(delta.chars().count());
            self.pending_sparse = self.pending_sparse.saturating_add(delta.chars().count());
            return;
        }
        let drop_chars = self.history_chars - max;
        let byte_index = self
            .history
            .char_indices()
            .nth(drop_chars)
            .map(|(index, _)| index)
            .unwrap_or(self.history.len());
        self.history.drain(..byte_index);
        self.history_chars = max;
        // 触发计数按本次增量累加：被截掉的旧字符不影响「新到达多少字符」的语义。
        let delta_chars = delta.chars().count();
        self.pending_dense = self.pending_dense.saturating_add(delta_chars);
        self.pending_sparse = self.pending_sparse.saturating_add(delta_chars);
    }

    /// 在指定层上跑一次完整检测。
    fn run_layer(&self, layer: Layer) -> Option<LoopDetectionResult> {
        let normalized: Vec<char> = normalize(&self.history).chars().collect();
        if normalized.len() < self.config.min_normalized_chars {
            return None;
        }
        let layer_config = match layer {
            Layer::Dense => &self.config.dense,
            Layer::Sparse => &self.config.sparse,
        };
        let window: &[char] = match layer_config.window_chars {
            Some(limit) if normalized.len() > limit => &normalized[normalized.len() - limit..],
            _ => &normalized[..],
        };
        // 稀疏层跳过误报过滤：超长子串的表层特征（URL / 路径 / 代码符号）不足以判定误报。
        let filter = if layer_config.skip_filters {
            None
        } else {
            Some(&self.filter)
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sam::find_repeat(window, layer_config, filter)
        }));
        match outcome {
            Ok(Some(repeat)) => Some(LoopDetectionResult::hit(
                LoopType::ChantingIdenticalSentences,
                truncate_chars(&repeat.text, DETAIL_MAX_CHARS),
                repeat.count,
            )),
            Ok(None) => None,
            Err(_) => {
                // 对应源码的 try/catch：检测异常按未检测处理，流式继续。
                agent_telemetry::event!(Warn, "content_loop_detection_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    layer = layer.as_str(),
                    "content_loop_detection_failed"
                );
                None
            }
        }
    }
}

/// 归一化：剥离代码围栏后去重连续重复字符。
pub(super) fn normalize(text: &str) -> String {
    deduplicate_consecutive(&strip_code_fences(text))
}

/// 剥离代码围栏：从每个 ``` 起删到下一个 ```（含）或文本结尾（未闭合围栏）。
///
/// 与设计给出的 ` ```[\s\S]*?(?:```|$) ` 等价：中间可以有任意字符、包含换行，非贪婪地找
/// 最近的闭合标记；找不到闭合时删到结尾。
pub(super) fn strip_code_fences(text: &str) -> String {
    const FENCE: &str = "```";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(FENCE) {
        out.push_str(&rest[..start]);
        let after = &rest[start + FENCE.len()..];
        match after.find(FENCE) {
            Some(end) => rest = &after[end + FENCE.len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// 去重连续重复字符：同一字符的连续游程最多保留两个。
///
/// 这一守卫针对模型卡死后逐字符重复输出（`aaaa…`）的形态；保留两个而不是一个，是因为
/// `://`、`--`、`**` 这类双字符标记本身是正常文本的一部分，收成一个会让 URL / 路径误报
/// 过滤失效，也让 Markdown 结构在归一化后失真。≥3 的游程是卡死形态，压到两个后交给 SAM
/// 判定（`min_len` 远大于 2，字符级重复不会被判成复读）。
pub(super) fn deduplicate_consecutive(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous: Option<char> = None;
    let mut run_length = 0_usize;
    for ch in text.chars() {
        if previous == Some(ch) {
            run_length += 1_usize;
        } else {
            run_length = 1_usize;
        }
        if run_length > 2_usize {
            continue;
        }
        out.push(ch);
        previous = Some(ch);
    }
    out
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_loopdetect/content.rs"]
mod tests;
