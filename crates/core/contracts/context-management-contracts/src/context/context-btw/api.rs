//! context-btw 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::context::RequestContext;
use crate::context::context_btw::{BtwCallContext, BtwError, BtwReply};

/// context-btw 的业务接口，基于当前上下文回答旁路提问。
///
/// 接口是异步的：一次旁路提问要组装请求快照并完成一次模型往返，同步签名只能靠阻塞桥接，
/// 会把取消信号与时限挡在调用线程之外（见 RFC：`openspec/changes/context-btw-quick`）。
pub trait ContextBtwApi: Send + Sync {
    /// `/btw` 调用预处理：参数校验 / 使用计数 / `sideQuestionCache` 清空。
    ///
    /// 依据 3.1.6.6「接口设计 / context-btw 插件」的接口注释与 AR-BTW-06 / AR-BTW-07：
    /// 命令层每次 `/also`（UI 别名 `/btw`）进入时调用一次——预处理递增 `btwUseCount`；
    /// `sideQuestionCache` 在预处理时清空（AR-BTW-06：仅同一次调用内生效）；参数去空白后为空时
    /// 按 AR-BTW-07 回显用法提示且 `display` 为 `system`，并以 `question: None` 交回调用方，
    /// 调用方据此**不发起**旁路提问。
    ///
    /// `BLOCKED(design)`：3.1.6.6 的签名只带 `session_id`，而系统设计
    /// `系统设计-内核-上下文-会话-会话操作与辅助.md:2572` 与时序图
    /// `详细设计-内核-上下文-上下文管理.md:1174` 写作 `prepare_btw_call(question)`（参考实现
    /// `prepareBtwCall(question, sessionId, addSystemMessage)` 的提问是入参）——契约边界内拿不到
    /// 待校验的提问文本。缺省实现因此只表达「没有可下发的提问」：返回
    /// [`BtwCallContext::default`]，**调用方在签名确认前不得据此拒绝请求**；实现方仍自行完成
    /// 计数与清缓存两项。
    fn prepare_btw_call(&self, session_id: &SessionId) -> BtwCallContext {
        let _ = session_id;
        BtwCallContext::default()
    }

    /// 基于当前会话上下文回答一次旁路提问：fork 单轮无工具 agent（工具全禁用）复用主对话前缀缓存，回答纯依据已有信息；响应不写入主对话历史与缓存，主对话不被打断。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `question`：旁路提问内容；去空白后为空时不发起模型调用。
    /// - `request`：当前请求快照；实现据此重建缓存安全参数（系统提示等三段前缀）并取消息上下文，末尾进行中的 assistant 消息会被剥离（压缩边界消息已在快照投影阶段丢弃）。
    /// # 返回值
    /// `Ok`：回复文本与本次旁路请求的 token 用量；`Err(BtwError::Api)`：旁路请求 API 失败，携带透出的错误文本；`Err(BtwError::NoResponse)`：模型返回空响应或单轮截断无产出（空问题、运行时未就绪时亦为此变体）。
    fn run_side_question<'a>(
        &'a self,
        session_id: &'a SessionId,
        question: &'a str,
        request: &'a RequestContext,
    ) -> BoxFuture<'a, Result<BtwReply, BtwError>>;
}
