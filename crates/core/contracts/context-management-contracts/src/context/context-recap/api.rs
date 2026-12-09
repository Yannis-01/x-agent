//! context-recap 的业务 trait 接口。

use crate::BoxFuture;
use crate::context::context_recap::{Language, RecapError, RecapTrigger};
use crate::transcript::OperationId;
use crate::{CancellationToken, SessionId};

/// context-recap 的业务接口，生成会话回顾。
pub trait ContextRecapApi: Send + Sync {
    /// 基于最近消息生成 1-2 句会话回顾：优先走快路径（fork 单轮复用主线程提示缓存），内存消息缺失时走磁盘回退加载转录后生成；均经 subagent 单轮执行，不写转录与缓存。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `trigger`：触发来源，手动或自动；`None` 时由实现判定。
    /// - `signal`：取消令牌；触发时中止生成并返回 `Err(RecapError::Aborted)`（不计失败），`None` 时不可中止。
    /// - `op_id`：本次生成的操作 ID，用于关联 `recap.generation_started` / `recap.generation_finished` 等遥测事件。
    /// - `language_override`：总结提示词的语言覆写（HTTP 端点 body 的 language 通道）；`None` 时走已解析的全局语言（zh/en）。注意：仅切换提示词文案语言，输出恒为中文。
    /// - `directory`：工作目录覆写；`None` 时使用会话工作目录。
    /// # 返回值
    /// `Ok`：回顾文本；`Err(RecapError::NoTurn)`：LLM 轮次不足 5（或磁盘回退路径无会话 ID / 转录缺失 / 转录为空），携带提示文案；`Err(RecapError::Api)`：模型 API 失败，携带错误文案；`Err(RecapError::Aborted)`：被 `signal` 中止；`Err(RecapError::Failed)`：快路径无 assistant 消息或文本为空、磁盘回退加载转录失败。
    fn generate_recap<'a>(
        &'a self,
        session_id: &'a SessionId,
        trigger: Option<RecapTrigger>,
        signal: Option<CancellationToken>,
        op_id: OperationId,
        language_override: Option<Language>,
        directory: Option<String>,
    ) -> BoxFuture<'a, Result<String, RecapError>>;
}
