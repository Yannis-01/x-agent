//! compact 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session_management::compact::{
    CompactDirection, CompactError, CompactRequest, CompactSummary, CompactionCommitted,
    CompactionFailure,
};
use crate::session_management::context::RequestContext;
use crate::session_management::session::MessageId;

/// compact 读取同一修订的会话快照。引擎从快照选择消息、构建压缩提示词并生成摘要。
pub trait CompactEngine: Send + Sync {
    /// 从同一修订的快照中选择消息、构建压缩提示词并生成摘要文本；结构校验与提交压缩边界由 compact 负责。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `request`：同一修订的会话快照，含系统提示、消息与工具清单。
    /// - `instructions`：经 `pre/compact` 确定的自定义摘要要求，仅影响压缩提示词、不改变切分与锚点；`None` 时使用内置缺省压缩提示词。
    /// - `direction`：部分压缩方向：`UpTo` 摘要分界消息之前（不含）的消息并保留其后（剔除旧边界/旧摘要），`From` 摘要分界消息起（含）的消息并保留其前；`None` 为全量压缩。
    /// - `message_id`：部分压缩的分界消息 ID；`None` 为全量压缩。
    /// # 返回值
    /// 摘要正文与生成累计的输出 token。失败时返回 `CompactError`：消息不足（< 2 条）或部分压缩摘要段为空返回 `NotEnoughMessages`，提示过长且两阶段重试耗尽返回 `PromptTooLong`，其余引擎/模型调用失败（如 loop 检测、摘要为空）返回 `Engine`。
    fn compact<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: &'a RequestContext,
        instructions: Option<String>,
        direction: Option<CompactDirection>,
        message_id: Option<MessageId>,
    ) -> BoxFuture<'a, Result<CompactSummary, CompactError>>;
}

/// compact 的业务接口，提供压缩请求、摘要生成与引擎注册。
pub trait CompactApi: Send + Sync {
    /// 统一压缩入口，手动/auto/reactive 三种触发共用：在 compact 主流程内走多级路径（会话记忆查询事件→可拦截 hook 拦截→引擎插槽）产出候选，经结构校验后提交压缩边界，随后自清并发布 `compact/completed`。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `request`：`trigger` 为触发来源（Manual/Auto/Reactive）；`custom_instructions` 为 `None` 时允许会话记忆快速路径，非空时跳过该路径且不使用预备摘要；`message_id` 与 `direction` 指定部分压缩的分界消息与方向，均为 `None` 时全量压缩；`deadline` 为单次压缩截止时间；`cancellation` 为用户取消/会话关闭信号。
    /// # 返回值
    /// `Ok`：提交成功，含新修订与操作 ID；`Err(CompactionFailure::Aborted)`：提交前收到取消信号，未写新边界；`Err(CompactionFailure::Failed)`：引擎错误、提交前校验不通过（`validation_failed`，不自动重试）或修订仲裁重试一次仍冲突（`revision_conflict`），均携带操作 ID。
    fn request_compaction<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>>;

    /// generation-only 触发入口，供 compact-prepare 后台预生成摘要专用：仅经 `CompactEngine` 插槽产出摘要正文，不提交压缩边界、不入史、不发布压缩事件。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `request`：压缩请求；预备生成不携带自定义指令（`custom_instructions` 为 `None`），`deadline` 与 `cancellation` 约束本次生成。
    /// # 返回值
    /// 摘要正文与生成累计的输出 token。取消返回 `Aborted`，超过 `deadline` 返回 `DeadlineExceeded`，引擎未注册或模型调用失败返回 `Engine`，消息不足返回 `NotEnoughMessages`，提示过长且两阶段重试耗尽返回 `PromptTooLong`，摘要为空返回 `ValidationFailed`。
    fn generate_summary<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactSummary, CompactError>>;

    /// 注册摘要引擎到 compact 的 `CompactEngine` 插槽：compact-llm 在进程启动 apply 阶段一次性注册，运行期 compact 经插槽调度。
    /// # 参数
    /// - `engine`：实现 `CompactEngine` 的摘要引擎。
    /// # 返回值
    /// 成功返回 `Ok(())`；已有引擎注册时返回 `Err(CompactError::EngineAlreadyRegistered)`，先注册者生效。
    fn register_engine(&self, engine: Box<dyn CompactEngine>) -> Result<(), CompactError>;
}
