//! `context-token-meter` 的域内实现：token 估算、实际用量读取、上下文窗口查询与分类计量入口。
//!
//! 计量口径单源（设计 §3.1.6.1 要点 2；按用户裁决把本地精确计数纳入估算链）：
//! 估算链为「API usage 锚点 / countTokens API（优先）→ 本地 BPE 词表精确计数 → 采样加权粗估（兜底）」。
//! 锚点回溯见 `super::anchors`、估算链结果组装见 `super::breakdown`、构成分解见 `super::stats`。
//! 调用方（context 的 /context 编排与请求组装、compact 系阈值检查、context-budget、状态栏）
//! 只依赖 [`ContextTokenMeterApi`] 的正式接口，不自行粗估。
//!
//! 尚未落地的外部依赖以 `TODO(design)` 标注并留痕，不伪造数值：
//! - countTokens API 本体属 llm 域，模型域尚无该接口（不可用时先回退本地 BPE）；
//! - 记忆文件 / skill / 自定义 agent / MCP 工具的提供方插件未实现；
//! - 模型上下文窗口的权威来源（模型配置）未实现，当前按模型族给保守窗口。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::codeagent::model_service;
use context_management_contracts::context::{
    Attachment, AttachmentEstimator, AttachmentType, CategoryOpts, ContextTokenMeterApi,
    ContextWindowLimits, CountTokensError, MeterError, NormalizedTokenUsage, TextEstimator,
    TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::pending_deps::ToolsContext;
use context_management_contracts::session::{Message, MessageBlock, MessageKind};
use cordis_plugin_sdk::Context;
use core_contracts::SessionId;
use core_contracts::{ModelCapabilities, ModelRef};
use serde_json::Value;

use super::LOG_TARGET;
use super::estimation::{
    OPAQUE_MEDIA_TOKENS, attachment_value_tokens, estimate_token_count_local, json_value_tokens,
    tool_result_tokens,
};
use super::tokenizer::LocalTokenizer;

/// 未知模型窗口的保守默认值（设计 AR-EST 兜底：保守窗口避免低估）。
const DEFAULT_CONTEXT_WINDOW: u64 = 200_000;
/// 长上下文模型族的窗口。
const LARGE_CONTEXT_WINDOW: u64 = 1_000_000;
/// 模型族 → 上下文窗口。按顺序匹配，首个命中即生效；未知模型回退默认窗口。
const WINDOW_RULES: &[(&str, u64)] = &[
    ("gemini", LARGE_CONTEXT_WINDOW),
    ("gpt-4.1", LARGE_CONTEXT_WINDOW),
    ("claude", DEFAULT_CONTEXT_WINDOW),
];
/// 输出上限不超过窗口的四分之一，避免保留窗口被输出预算吃满。
const MAX_OUTPUT_RATIO: u64 = 4;
/// 输出上限的绝对上界。
const MAX_OUTPUT_CAP: u64 = 32_000;
/// 无文本负载、且未注册专属预估器的附件保守估算。
const OPAQUE_ATTACHMENT_TOKENS: u64 = 1_000;
/// 文本计数的口径标识：本地 BPE 精确计数与采样加权粗估（可定位性埋点用）。
const ESTIMATOR_LOCAL_BPE: &str = "local_bpe";
const ESTIMATOR_SAMPLED_WEIGHTS: &str = "sampled_weights";

/// 附件类型专属估算器注册表：类型标识为附件类型在线上契约里的 snake_case 名，
/// 重复注册不做静默覆盖。
type Attachments = Arc<Mutex<HashMap<String, Arc<dyn AttachmentEstimator>>>>;

/// context-token-meter 的域内实现：token 估算、实际用量读取与上下文窗口查询都在本插件内完成。
#[derive(Clone)]
pub struct ContextTokenMeter {
    attachments: Attachments,
    /// 本地 BPE tokenizer：`None` 表示只走采样加权粗估（对照/测试路径）。
    tokenizer: Option<Arc<LocalTokenizer>>,
    /// 根访问视图：跨 apply 代次有效，窗口/上限与会话模型都在调用时经它解析。
    root: Option<Context>,
}

impl Default for ContextTokenMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ContextTokenMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextTokenMeter")
            .field("tokenizer", &self.tokenizer)
            .finish_non_exhaustive()
    }
}

impl AttachmentEstimator for ContextTokenMeter {
    fn estimate(
        &self,
        attachment: &Attachment,
        text_estimator: &TextEstimator<'_>,
    ) -> Result<TokenEstimate, MeterError> {
        match attachment.r#type {
            AttachmentType::Image | AttachmentType::Document => Ok(TokenEstimate {
                tokens: OPAQUE_MEDIA_TOKENS,
                estimator_id: "builtin.opaque-media".into(),
            }),
            _ => {
                if let Some(text) = attachment.content.downcast_ref::<String>() {
                    return Ok(TokenEstimate {
                        tokens: text_estimator(text)?.tokens,
                        estimator_id: "text".into(),
                    });
                }
                Ok(TokenEstimate {
                    tokens: OPAQUE_ATTACHMENT_TOKENS,
                    estimator_id: "builtin.opaque".into(),
                })
            }
        }
    }
}

impl ContextTokenMeter {
    /// 生产口径：启用内嵌 GLM4 词表的本地精确计数，失败时自动回退采样加权粗估。
    pub fn new() -> Self {
        Self {
            attachments: Attachments::default(),
            tokenizer: Some(Arc::new(LocalTokenizer::default())),
            root: None,
        }
    }

    /// 只走采样加权粗估的实例：用于对照、测试与"本地词表不可用"的显式装配。
    pub fn without_tokenizer() -> Self {
        Self {
            attachments: Attachments::default(),
            tokenizer: None,
            root: None,
        }
    }

    /// 绑定根访问视图：窗口/上限与会话模型都在调用时经它解析。
    pub fn with_root(mut self, root: Context) -> Self {
        self.root = Some(root);
        self
    }

    /// 本地 tokenizer 句柄（诊断用）。
    pub fn local_tokenizer(&self) -> Option<&LocalTokenizer> {
        self.tokenizer.as_deref()
    }

    /// 模型能力声明：先按入参模型查，查不到再按会话当前模型查（`/context` 等入口可能只带
    /// 占位模型）；两者都不可得时返回 `None`，由调用方回退规则表。
    fn declared_capabilities(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> Option<ModelCapabilities> {
        let root = self.root.as_ref()?;
        model_service::capabilities(root, model).or_else(|| {
            model_service::session_model(root, session_id.as_str())
                .and_then(|model| model_service::capabilities(root, &model))
        })
    }

    /// 文本 token 计数：该模型的本地词表可用时精确计数，否则回退采样加权粗估。
    fn text_tokens(&self, model: &ModelRef, text: &str) -> u64 {
        match self
            .tokenizer
            .as_ref()
            .and_then(|tokenizer| tokenizer.count(model, text))
        {
            Some(tokens) => tokens,
            None => estimate_token_count_local(text, None),
        }
    }

    /// 当前文本计数的实际口径：该模型词表已加载成功即精确计数，否则为采样加权。
    pub(super) fn estimator_id(&self, model: &ModelRef) -> &'static str {
        match self.tokenizer.as_ref() {
            Some(tokenizer) if tokenizer.is_loaded(model) => ESTIMATOR_LOCAL_BPE,
            _ => ESTIMATOR_SAMPLED_WEIGHTS,
        }
    }

    /// 附件类型的注册键：线上契约的 snake_case 名，序列化失败时退回 `Debug` 名。
    fn attachment_key(attachment_type: AttachmentType) -> String {
        serde_json::to_value(attachment_type)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{attachment_type:?}"))
    }

    /// 由注册键还原契约里的附件类型：非枚举内的扩展类型返回 `None`。
    fn attachment_type(key: &str) -> Option<AttachmentType> {
        serde_json::from_value(Value::String(key.to_owned())).ok()
    }

    /// 单块的计数：文本/思考走精确计数链，工具调用带上工具名前缀，工具结果递归折算，
    /// image/document 走保守常量，附件块优先命中注册表、未注册走 common 兜底。
    pub(super) fn block_tokens(&self, model: &ModelRef, block: &MessageBlock) -> u64 {
        let count_text = |text: &str| self.text_tokens(model, text);
        match block {
            MessageBlock::Text(text) | MessageBlock::Thinking(text) => {
                self.text_tokens(model, text)
            }
            MessageBlock::ToolUse { name, input, .. } => {
                self.text_tokens(model, &format!("{name}{input}"))
            }
            MessageBlock::ToolResult { content, .. } => tool_result_tokens(content, &count_text),
            MessageBlock::Image(_) | MessageBlock::Document(_) => OPAQUE_MEDIA_TOKENS,
            MessageBlock::Attachment(value) => {
                self.attachment_block_tokens(model, value, &count_text)
            }
            MessageBlock::Extension(value) => json_value_tokens(value, &count_text),
        }
    }

    /// 附件块：按块内的 `type` 查注册表，命中走专属预估；未注册或负载不是文本时走 common 链。
    fn attachment_block_tokens(
        &self,
        model: &ModelRef,
        value: &Value,
        count_text: &dyn Fn(&str) -> u64,
    ) -> u64 {
        let Some(key) = value.get("type").and_then(Value::as_str) else {
            return attachment_value_tokens(value, count_text);
        };
        let Some(attachment_type) = Self::attachment_type(key) else {
            return attachment_value_tokens(value, count_text);
        };
        // 注册表按 `Attachment` 契约取值，只有字符串负载能构造出附件实体。
        let Some(text) = value.get("content").and_then(Value::as_str) else {
            return attachment_value_tokens(value, count_text);
        };
        let attachment = Attachment {
            r#type: attachment_type,
            content: Arc::new(text.to_owned()),
        };
        match self.estimate_attachment(&attachment, model) {
            Ok(estimate) => estimate.tokens,
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    attachment_type = key,
                    error = ?error,
                    "attachment_estimate_fallback"
                );
                attachment_value_tokens(value, count_text)
            }
        }
    }

    /// 单条消息的计数：逐块折算后求和（AR-ECOM-R02）。
    pub(super) fn message_tokens(&self, model: &ModelRef, message: &Message) -> u64 {
        message
            .content
            .iter()
            .map(|block| self.block_tokens(model, block))
            .sum()
    }

    /// 消息序列级计数：逐消息分派求和（AR-ECOM-R02）。
    pub(super) fn rough_token_count_estimation_for_messages(
        &self,
        model: &ModelRef,
        messages: &[Message],
    ) -> u64 {
        messages
            .iter()
            .map(|message| self.message_tokens(model, message))
            .sum()
    }

    /// 工具定义的 token：空清单直接计 0，避免序列化出的 `[]` 产生结构字符噪声。
    pub(super) fn tools_tokens(
        &self,
        tools: &ToolsContext,
        model: &ModelRef,
    ) -> Result<u64, MeterError> {
        if tools.definitions.is_empty() {
            return Ok(0);
        }
        let serialized = serde_json::to_string(&tools.definitions).unwrap_or_default();
        Ok(self.text_tokens(model, &serialized))
    }

    /// 附件类型专属预估的注册表条目。
    fn estimator(&self, attachment_type: &str) -> Option<Arc<dyn AttachmentEstimator>> {
        self.attachments
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(attachment_type)
            .cloned()
    }
}

impl ContextTokenMeterApi for ContextTokenMeter {
    fn get_token(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        tools: &ToolsContext,
        model: &ModelRef,
        input_only: bool,
    ) -> Result<u64, MeterError> {
        // TODO(design): `pre/context-usage` / `post/context-usage` 的 waterfall 分发尚未接线——
        // 本入口在契约层是同步方法，而 Cordis 同步查询只接受同步订阅方；待契约改为异步后接入。
        Ok(self
            .estimate_breakdown(session_id, messages, tools, model, input_only)?
            .total_tokens)
    }

    fn estimate_text(&self, text: &str, model: &ModelRef) -> Result<u64, MeterError> {
        Ok(self.text_tokens(model, text))
    }

    fn estimate_messages(&self, messages: &[Message], model: &ModelRef) -> Result<u64, MeterError> {
        Ok(self.rough_token_count_estimation_for_messages(model, messages))
    }

    fn estimate_tools(&self, tools: &ToolsContext, model: &ModelRef) -> Result<u64, MeterError> {
        self.tools_tokens(tools, model)
    }

    fn estimate_attachment(
        &self,
        attachment: &Attachment,
        model: &ModelRef,
    ) -> Result<TokenEstimate, MeterError> {
        let key = Self::attachment_key(attachment.r#type);
        let text_estimator: &TextEstimator<'_> = &|text: &str| {
            Ok(TokenEstimate {
                tokens: self.text_tokens(model, text),
                estimator_id: "text".into(),
            })
        };
        match self.estimator(&key) {
            Some(estimator) => estimator.estimate(attachment, text_estimator),
            None => <Self as AttachmentEstimator>::estimate(self, attachment, text_estimator),
        }
    }

    fn get_last_api_usage(
        &self,
        session_id: &SessionId,
        messages: &[Message],
    ) -> Result<Option<NormalizedTokenUsage>, MeterError> {
        // 压缩边界之前的历史不再属于当前上下文：回溯到边界即停止，不返回旧用量。
        for message in messages.iter().rev() {
            if message.kind == MessageKind::CompactBoundary {
                return Ok(None);
            }
            if Self::is_usage_anchor(message) {
                return Ok(message.usage);
            }
        }
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            "context_api_usage_absent"
        );
        Ok(None)
    }

    fn get_effective_context_window_size(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        let declared = self.declared_capabilities(session_id, model);
        let limits = resolve_window_limits(declared.as_ref(), model);
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            model = %model.model_id,
            context_window = limits.context_window,
            source = if declared.is_some() { "catalog" } else { "rules" },
            "context_window_resolved"
        );
        Ok(limits)
    }

    fn register_attachment_estimate(
        &self,
        attachment_type: &str,
        estimator: Box<dyn AttachmentEstimator>,
    ) -> Result<(), MeterError> {
        let mut attachments = self
            .attachments
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if attachments.contains_key(attachment_type) {
            return Err(MeterError::AlreadyRegistered);
        }
        attachments.insert(attachment_type.to_owned(), Arc::from(estimator));
        Ok(())
    }

    fn get_token_category(
        &self,
        session_id: &SessionId,
        category: TokenCategory,
        opts: &CategoryOpts,
    ) -> Result<u64, MeterError> {
        match category {
            TokenCategory::Tools => self.tools_tokens(&opts.tools, &opts.model),
            // 其余分类的提供方尚未落地：/context 报告按 0 记录并留痕，不伪造数值。
            // - SystemPrompt：提示词文本由 context-prompt 组装，未进入本接口入参；
            // - Messages：消息序列不在 `CategoryOpts` 里，调用方经 `estimate_messages` 自行计量；
            // - Memory：记忆文件（codeagent.md 等）的加载方插件未实现；
            // - Skill：skill 清单的加载方插件未实现；
            // - Agents：自定义 agent 定义清单的提供方插件未实现。
            other => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    category = ?other,
                    model = %opts.model.model_id,
                    "token_category_provider_absent"
                );
                Err(MeterError::EstimateFailed(format!(
                    "token category {other:?} has no provider"
                )))
            }
        }
    }

    fn get_token_details(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> Result<TokenDetails, MeterError> {
        // TODO(design): 明细数据源（记忆文件逐文件 / MCP 工具逐工具 / 自定义 agent / skill）
        // 的提供方插件未实现；调用方按空明细记录并留痕。
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            model = %model.model_id,
            "token_details_provider_absent"
        );
        Err(MeterError::EstimateFailed(
            "token details have no provider".to_owned(),
        ))
    }

    fn count_tokens_via_api(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        tools: Option<&ToolsContext>,
    ) -> Result<u64, CountTokensError> {
        // TODO(design): countTokens API 本体属 llm 域（providers），模型域尚未提供该接口；
        // 不可用时调用方回退 estimate_*（本地 BPE 优先、采样加权兜底）。
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            messages = messages.len(),
            tools = tools.map_or(0, |tools| tools.definitions.len()),
            "count_tokens_api_absent"
        );
        Err(CountTokensError::ApiUnavailable)
    }
}

/// 窗口与输入/输出上限的解析顺序：模型能力声明 → 模型族规则表 → 默认保守窗口。
///
/// 声明里只给了窗口没给上限时，输入上限取窗口本身，输出上限按"窗口 1/4、绝对 32k"封顶，
/// 避免把保留窗口吃满；模型族表只作为没有声明时的兜底。
fn resolve_window_limits(
    declared: Option<&ModelCapabilities>,
    model: &ModelRef,
) -> ContextWindowLimits {
    let context_window = declared
        .and_then(|capabilities| capabilities.context_window)
        .filter(|size| *size > 0)
        .map(u64::from)
        .unwrap_or_else(|| {
            let id = model.model_id.to_ascii_lowercase();
            WINDOW_RULES
                .iter()
                .find(|(family, _)| id.contains(family))
                .map_or(DEFAULT_CONTEXT_WINDOW, |(_, window)| *window)
        });
    let max_input = declared
        .and_then(|capabilities| capabilities.max_input_tokens)
        .filter(|size| *size > 0)
        .map(u64::from)
        .unwrap_or(context_window);
    let max_output = declared
        .and_then(|capabilities| capabilities.max_output_tokens)
        .filter(|size| *size > 0)
        .map(u64::from)
        .unwrap_or_else(|| (context_window / MAX_OUTPUT_RATIO).min(MAX_OUTPUT_CAP));
    ContextWindowLimits {
        context_window,
        max_input,
        max_output,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_token_meter/window_tests.rs"]
mod window_tests;
