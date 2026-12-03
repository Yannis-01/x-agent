//! `session-meta-title` 的核心：`custom_title` / `ai_title` / `first_prompt` 三个标题字段的
//! 写入规则、显示优先级与 AI 覆盖门控。
//!
//! 字段不是 `SessionHeader` 的一部分，一律经 `SessionMetaService` 写入：事实是转录里的
//! `MetadataChanged` 事件，`session_meta` 表只是可重建的投影，`session.updated` 由 session-meta
//! 在耐久提交后统一发布一次，本插件不重复推送。
//!
//! 两条规则都以**数据表**表达，控制流只有一份遍历实现：
//! - 显示链 [`TitleField::DISPLAY_ORDER`]（AR-ST-06）：顺序即优先级，占位/空值降级规则挂在
//!   每个字段上；
//! - 生成门控 [`GenerationGate::PRE_WRITE`]（AR-ST-04）：①/② 在本架构同源，合并为
//!   `CustomTitlePresent`；④ 是写入前对同一张表的重跑。
//!
//! 实现范围（本模块已落地）：显示链、占位标题过滤（5 前缀 + 空串/纯空白）、用户命名优先
//! （`Auto` 被拒 + `ai_title` 覆盖写在 `session.meta.change.pre` 上被拦截 + 写前终点复查）。
//!
//! 尚未接入（依赖尚未开发的 agentloop 与模型插件）：`session.turn_started` 驱动标题生成、
//! small-fast 小模型调用、1000 字符描述截断与 3-7 词提示词——见插件适配器的 TODO。

use std::path::PathBuf;
use std::sync::Arc;

use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::service::session::SessionMetaService;
use context_management_contracts::session_management::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaChangeSource, MetaError, MetaValue,
    SetSessionMetaParams,
};
use context_management_contracts::session_management::session::session_meta_title::{
    SessionMetaTitleApi, TitleSource,
};
use core_contracts::SessionId;

use crate::codeagent::session_meta::projection::TITLE_PLUGIN_NAME;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta_title";

/// 写入方插件名：与 session-meta 旧条目投影共用同一常量，避免两处字面量漂移。
pub const PLUGIN_NAME: &str = TITLE_PLUGIN_NAME;

/// 用户（或系统自动）显式命名的标题字段。
pub const CUSTOM_TITLE: &str = "custom_title";

/// 小模型生成的标题字段。
pub const AI_TITLE: &str = "ai_title";

/// 首条用户提示：显示链的最后回退。
pub const FIRST_PROMPT: &str = "first_prompt";

/// 三种标题字段都缺失时调用方使用的占位标题（AR-ST-06 回退链末端）。
pub const DISPLAY_FALLBACK_TITLE: &str = "(session)";

/// 占位标题前缀（AR-ST-05）：无业务语义，不落盘、不阻止 AI 生成。
pub const PLACEHOLDER_TITLE_PREFIXES: [&str; 5] = [
    "TUI session:",
    "TUI:",
    "opentui:",
    "New session",
    "untitled:",
];

/// 显示链上的一个标题字段（AR-ST-06）。字段名与降级规则都挂在本枚举上。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TitleField {
    /// 用户（或系统自动）显式命名；占位标题按缺失降级。
    Custom,
    /// 小模型生成。
    Ai,
    /// 首条用户提示。
    FirstPrompt,
}

impl TitleField {
    /// 显示优先级：顺序即显示链，`(session)` 回退由调用方负责。
    pub const DISPLAY_ORDER: [TitleField; 3] = [Self::Custom, Self::Ai, Self::FirstPrompt];

    /// 元数据字段名。
    fn name(self) -> &'static str {
        match self {
            Self::Custom => CUSTOM_TITLE,
            Self::Ai => AI_TITLE,
            Self::FirstPrompt => FIRST_PROMPT,
        }
    }

    /// 字段值是否可参与显示：占位标题与空串都按缺失降级。
    fn accept(self, raw: String) -> Option<String> {
        match self {
            Self::Custom => (!is_placeholder_title(&raw)).then_some(raw),
            Self::Ai | Self::FirstPrompt => (!raw.is_empty()).then_some(raw),
        }
    }
}

/// AI 标题生成的前置门控（AR-ST-04）。
///
/// 设计稿的门控①（内存当前标题）与②（落盘 `custom-title`）在本架构是同一份事实，合并为
/// [`Self::CustomTitlePresent`]；③是已有 AI 标题。门控④不是新门控，而是写入前对同一张表的重跑。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GenerationGate {
    /// 门控①/②：已有有效命名（用户或系统自动）→ 不生成候选。
    CustomTitlePresent,
    /// 门控③：已有 AI 标题 → 不重复固化。
    AiTitlePresent,
}

impl GenerationGate {
    /// 生成前依次评估的门控表；顺序即设计编号顺序。
    pub const PRE_WRITE: [GenerationGate; 2] = [Self::CustomTitlePresent, Self::AiTitlePresent];

    /// 该门控读取的字段。
    fn field(self) -> TitleField {
        match self {
            Self::CustomTitlePresent => TitleField::Custom,
            Self::AiTitlePresent => TitleField::Ai,
        }
    }
}

/// 标题字段的进程级门面：所有读写都经 `session-meta`，本类型自持无状态。
#[derive(Clone)]
pub struct SessionMetaTitle {
    meta: Arc<SessionMetaService>,
}

impl SessionMetaTitle {
    /// 用 session-meta 服务句柄构造。
    pub fn new(meta: Arc<SessionMetaService>) -> Self {
        Self { meta }
    }

    /// 标题显示链（AR-ST-06）：按 [`TitleField::DISPLAY_ORDER`] 取第一个有效值。
    ///
    /// 全部缺失时返回 `None`，由调用方回退到 [`DISPLAY_FALLBACK_TITLE`]——回退是展示语义，
    /// 不属于字段事实。
    pub async fn title(&self, session_id: &SessionId) -> Result<Option<String>, MetaError> {
        for field in TitleField::DISPLAY_ORDER {
            if let Some(title) = self.read_field(session_id, field).await? {
                return Ok(Some(title));
            }
        }
        Ok(None)
    }

    /// 用户（`TitleSource::User`）或系统自动（`TitleSource::Auto`）设置显示标题。
    ///
    /// 占位标题跳过落盘（AR-ST-05）；`Auto` 来源在已有有效非占位标题时被拒绝，用户命名优先
    /// （AR-ST-04 前置门控）。`full_path` 是源码跨会话写文件的参数，目标态事实按会话经
    /// session-meta 提交，保留参数只为契约兼容。
    pub async fn save_custom_title(
        &self,
        session_id: &SessionId,
        title: &str,
        source: TitleSource,
        full_path: Option<PathBuf>,
    ) -> Result<(), MetaError> {
        let _ = full_path;
        let title = title.trim();
        if is_placeholder_title(title) {
            return Ok(());
        }
        if source == TitleSource::Auto
            && self
                .read_field(session_id, TitleField::Custom)
                .await?
                .is_some()
        {
            return Err(rejected(
                CUSTOM_TITLE,
                "user title takes precedence over auto title",
            ));
        }
        self.set_text(session_id, CUSTOM_TITLE, title).await
    }

    /// 记录首条用户提示，作为显示链的最后回退。
    ///
    /// TODO(agentloop): `session.turn_started` 落地后由轮次开始处理器在首次轮次调用；写入时机
    /// 由调用方决定（rewind 后重新记录同一条提示是允许的）。
    pub async fn save_first_prompt(
        &self,
        session_id: &SessionId,
        prompt: &str,
    ) -> Result<(), MetaError> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Ok(());
        }
        self.set_text(session_id, FIRST_PROMPT, prompt).await
    }

    /// 固化小模型给出的 AI 标题候选。
    ///
    /// 门控①②③在生成前判断，门控④在写入前做终点复查：小模型调用期间用户可能已经重命名。
    /// 返回 `Ok(false)` 表示候选被跳过、没有落盘。
    ///
    /// 若写入仍被 `session.meta.change.pre` 拦下（并发 rename 恰好落在复查与其后），按跳过处理，
    /// 不固化偶发竞争结果。
    pub async fn save_ai_title(
        &self,
        session_id: &SessionId,
        candidate: &str,
    ) -> Result<bool, MetaError> {
        let candidate = candidate.trim();
        if candidate.is_empty() {
            return Ok(false);
        }
        if self
            .any_gate_blocks(session_id, &GenerationGate::PRE_WRITE)
            .await?
        {
            return Ok(false);
        }
        if self.recheck_before_write(session_id).await? {
            return Ok(false);
        }
        match self.set_text(session_id, AI_TITLE, candidate).await {
            Ok(()) => Ok(true),
            Err(MetaError::Rejected { reason, .. }) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason,
                    "session_meta_title_ai_title_rejected"
                );
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// `session.meta.change.pre` 上的门控：用户命名后拒绝 `ai_title` 的覆盖写（AR-ST-04）。
    ///
    /// 读取不到用户命名时同样拒绝——小模型超时/限速/投影故障属于预期运维失败，不固化偶发
    /// 结果比覆盖用户命名安全（AR-ST-02）。
    pub async fn guard_change_pre(&self, payload: &MetaChangePayload) -> MetaChangeDecision {
        if !is_ai_title_overwrite(payload) {
            return MetaChangeDecision::Allow;
        }
        match self
            .read_field(&payload.session_id, TitleField::Custom)
            .await
        {
            Ok(None) => MetaChangeDecision::Allow,
            Ok(Some(_)) => rejection("user title takes precedence over generated title"),
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = payload.session_id.as_str(),
                    error = ?error,
                    "session_meta_title_gate_projection_unavailable"
                );
                rejection(format!("title projection unavailable: {error:?}"))
            }
        }
    }

    /// 单一门控评估：字段有效即拦截，`true` 表示本次生成应跳过。
    async fn gate_blocks(
        &self,
        session_id: &SessionId,
        gate: GenerationGate,
    ) -> Result<bool, MetaError> {
        Ok(self.read_field(session_id, gate.field()).await?.is_some())
    }

    /// 依次评估门控表：任一命中即拦截（顺序见 [`GenerationGate::PRE_WRITE`]）。
    async fn any_gate_blocks(
        &self,
        session_id: &SessionId,
        gates: &[GenerationGate],
    ) -> Result<bool, MetaError> {
        for gate in gates {
            if self.gate_blocks(session_id, *gate).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 门控④：写前终点复查——小模型调用耗时期间用户可能已经重命名，落盘前重跑门控表。
    async fn recheck_before_write(&self, session_id: &SessionId) -> Result<bool, MetaError> {
        self.any_gate_blocks(session_id, &GenerationGate::PRE_WRITE)
            .await
    }

    /// 读取一个字段的有效显示值：缺失、类型不符或占位降级都返回 `None`。
    async fn read_field(
        &self,
        session_id: &SessionId,
        field: TitleField,
    ) -> Result<Option<String>, MetaError> {
        let Some(raw) = self.text_field(session_id, field.name()).await? else {
            return Ok(None);
        };
        Ok(field.accept(raw))
    }

    /// 读取一个字段的原始文本值；非字符串值按缺失处理并留下可诊断的告警。
    async fn text_field(
        &self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<Option<String>, MetaError> {
        match self
            .meta
            .api
            .get_session_meta(session_id, PLUGIN_NAME, name)
            .await?
        {
            Some(MetaValue::String(text)) => Ok(Some(text)),
            Some(other) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    field = name,
                    value = %other,
                    "session_meta_title_field_not_text"
                );
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// 以本插件身份写入一个字段。
    async fn set_text(
        &self,
        session_id: &SessionId,
        name: &str,
        value: &str,
    ) -> Result<(), MetaError> {
        self.meta
            .api
            .set_session_meta(SetSessionMetaParams {
                session_id: session_id.clone(),
                plugin_name: PLUGIN_NAME.to_owned(),
                name: name.to_owned(),
                value: MetaValue::String(value.to_owned()),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .map(|_| ())
    }
}

/// 占位标题判定：trim 后为空，或以 [`PLACEHOLDER_TITLE_PREFIXES`] 任一前缀开头。
fn is_placeholder_title(title: &str) -> bool {
    let title = title.trim();
    title.is_empty()
        || PLACEHOLDER_TITLE_PREFIXES
            .iter()
            .any(|prefix| title.starts_with(prefix))
}

/// 一次 `session.meta.change.pre` 载荷是否在覆盖式写入本插件的 `ai_title`。
fn is_ai_title_overwrite(payload: &MetaChangePayload) -> bool {
    payload.plugin_name == PLUGIN_NAME
        && payload.name == AI_TITLE
        && matches!(payload.source, MetaChangeSource::Set)
        && payload
            .value
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
}

/// 构造被门控拒绝的元数据错误。
fn rejected(name: &str, reason: impl Into<String>) -> MetaError {
    MetaError::Rejected {
        plugin_name: PLUGIN_NAME.to_owned(),
        name: name.to_owned(),
        reason: reason.into(),
    }
}

/// 构造被门控拒绝的 waterfall 决策。
fn rejection(reason: impl Into<String>) -> MetaChangeDecision {
    MetaChangeDecision::Reject {
        reason: reason.into(),
    }
}

impl SessionMetaTitleApi for SessionMetaTitle {
    fn get_title<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>> {
        Box::pin(self.title(session_id))
    }

    fn save_custom_title<'a>(
        &'a self,
        session_id: &'a SessionId,
        title: &'a str,
        source: TitleSource,
        full_path: Option<PathBuf>,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(SessionMetaTitle::save_custom_title(
            self, session_id, title, source, full_path,
        ))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta_title/tests.rs"]
mod tests;
