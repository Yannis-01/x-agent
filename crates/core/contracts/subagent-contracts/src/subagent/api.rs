//! 子代理的领域端口。
//!
//! 端口只回答“协同层能对子代理做什么”：派发、终止、续命、投递、恢复与查询；[`SubagentMetadataStore`]
//! 是唯一的持久化端口，只回答“子代理的元数据落在哪儿、怎么读写”。派发路由、门控、执行与结果
//! 汇总都由实现方决定，不通过端口暴露。
//!
//! 端口是对象安全的：每个方法都返回 [`BoxFuture`]，`Self` 不出现在参数与返回类型里，
//! 因此实现方可以放进 [`crate::SubagentService`] 的 `Arc<dyn Subagent>` 字段，
//! 消费方经 Cordis 服务引用调用。端口自身不保存调用方身份，需要归属校验的方法由
//! 调用方显式传入 [`CallerContext`]。

use std::future::Future;
use std::pin::Pin;

use core_contracts::{AgentId, SessionId};

use super::r#type::{
    CallerContext, DispatchInput, DispatchResult, RecoveryCandidate, RecoveryPipelineResult,
    ResumeResult, SubagentMessageResult, SubagentMetadata, SubagentMetadataLocation,
    SubagentResult, SubagentTask, TerminateResult,
};
use crate::SubagentError;

/// 端口方法的返回 Future。
///
/// 端口必须对象安全，因此不能用 `async fn`；实现方返回 `Box::pin(async move { .. })`，
/// 生命周期 `'a` 同时覆盖 `&'a self` 和借用的入参。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 子代理端口：派发、终止、续命、恢复与查询。
///
/// 调用方是工具管线（派发、终止、续命工具）和内部恢复链路（恢复候选扫描与批量恢复）；
/// 查询类方法不经工具管线，直接经端口调用。实现方是 agent_coordination 插件。
///
/// 端口不做隐式降级：能降级的只有“后台不可用时后台请求按同步执行”这一条，且降级
/// 结果由 [`DispatchResult::Sync`] 的 `actual_form` 显式说明；其余情况一律返回
/// [`SubagentError`] 的具体变体，由调用方决定是否提示用户。
pub trait Subagent: Send + Sync {
    /// 派发一个子代理，按实际执行形态返回结果。
    ///
    /// 职责：按 [`DispatchInput`] 与调用方身份完成定义解析、门控、派发并启动执行。
    /// [`DispatchInput::run_mode`] 只是请求，实际形态由路由规则决定；同步形态在本方法
    /// 内阻塞到子代理结束，后台与继承型在受理后立即返回。
    ///
    /// [`DispatchInput::silent`] 只对异步形态（后台与继承型 fork）生效：静默只收窄落盘与可见性
    /// ——不写元数据、不写派发台账、不登记任务、不发结果通知，也不出现在
    /// [`Subagent::list_subagents`] 里；派发记录只留在内存，结果仍可按标识经
    /// [`Subagent::wait_subagents`] 与 [`Subagent::get_subagent_result`] 取得，终止仍走
    /// [`Subagent::terminate`]。同步请求静默（显式 `Sync`，或未给运行方式且定义未声明后台而
    /// 落成同步）按 [`SubagentError::SilentRequiresAsync`] 拒绝。静默的异步派发不登记任务，
    /// 因此不受后台能力检查约束。
    ///
    /// 调用方限定：调用方必须是一个已受理的父代理或主会话，身份取自
    /// [`CallerContext`]；嵌套调用（父本身是子代理）只能同步派发。
    ///
    /// 失败约定：
    /// - 必填字段缺失返回 [`SubagentError::MissingField`]；
    /// - 定义类失败返回 [`SubagentError::AgentTypeNotFound`]、
    ///   [`SubagentError::AgentModeNotSubagent`] 或
    ///   [`SubagentError::CatalogueUnavailable`]；定义缺失不降级到通用代理；
    /// - 门控类失败返回 [`SubagentError::NestedDepthExceeded`]、
    ///   [`SubagentError::ConcurrencyExceeded`]、
    ///   [`SubagentError::NestedAsyncSubagentNotAllowed`]（嵌套层请求后台或继承型，
    ///   直接拒绝而不是静默降级）、[`SubagentError::SilentRequiresAsync`]（同步请求静默）或
    ///   [`SubagentError::InheritForkNotInteractive`]；
    /// - 宿主提供不了后台执行时，非静默的后台请求按同步执行并返回 [`DispatchResult::Sync`]；
    ///   非静默的继承型请求在建立分叉之前就以 [`SubagentError::BackgroundUnavailable`] 拒绝
    ///   （继承型强制后台）；静默请求没有这条约束；
    /// - 上游运行时、会话或分叉失败按原因映射为 [`SubagentError::Runtime`]、
    ///   [`SubagentError::SessionNotFound`] 或 [`SubagentError::Internal`]。
    ///
    /// 状态影响：成功时子代理进入 `Pending` 或 `Running` 并占用父会话的并发额度；失败时
    /// 不留下任务记录、不占用并发额度，也不产生子会话。
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>>;

    /// 终止一个子代理，中断它的执行并结算排队中的输入。
    ///
    /// 职责：先中断正在执行的 Run，再结算排队输入；子会话与转录保留，因此后续仍可经
    /// [`Subagent::resume_stopped`] 继续。触发来源是用户或父级终止工具，以及父会话、
    /// 父回合中止时的级联终止；运行时不自行终止子代理。
    ///
    /// 调用方限定：只能由该子代理的父级调用，归属以任务记录与父会话记录为准。
    ///
    /// 失败约定：调用方不是父级返回 [`SubagentError::NotOwner`]，子代理不受
    /// 影响继续运行；标识不存在返回 [`SubagentError::AgentNotFound`]；进程重启后
    /// 派发台账缺失返回 [`SubagentError::SessionRecordMissing`]；运行时中断失败
    /// 返回 [`SubagentError::Runtime`]。台账按
    /// `{session_data_dir(caller.session_id)}/subagents/agent-<agent_id>.ledger.json` 定位，
    /// 归属里的父会话就是调用方会话。
    ///
    /// 状态影响：成功返回后子代理处于终态 `Terminated`；`aborted` 说明是否中断了正在执行的
    /// Run，`disposed` 说明是否结算了排队输入，没有可中断或可结算对象时两者为 `false`。
    fn terminate<'a>(
        &'a self,
        caller: &'a CallerContext,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminateResult, SubagentError>>;

    /// 给一个已停止的子代理追加一条消息，让它在既有子会话上继续工作。
    ///
    /// 职责：按“运行中、已停止、仅有记录”的优先级路由到既有子会话，复用首次派发时的
    /// 运行参数继续执行，返回新的 submission 标识。这是用户手动续命的唯一入口，不经过
    /// 后台任务运行时的恢复接口。派发台账落在
    /// `{session_data_dir(parent_session)}/subagents/agent-<agent_id>.ledger.json`：
    /// 父会话既决定记录的位置，也是这次续命的归属校验依据。
    ///
    /// 前置条件：台账里的记录必须已经收场（`Completed`、`Failed` 或 `Terminated`）。`Running`
    /// 的记录正在跑，`Pending` 的记录还没开始，两者都不能续命；续命是同一子代理身份上的**新一次
    /// 运行**，不是“接着当前这次跑”。`Completed` 也放行是因为“继续一个已经跑完的子代理”与
    /// “重试一次失败的运行”是同一个动作；恢复候选的过滤（只挑可自动重试的失败类型）不在这
    /// 一层。
    ///
    /// 失败约定：子代理不存在返回 [`SubagentError::AgentNotFound`]；进程重启后
    /// 派发台账缺失返回 [`SubagentError::SessionRecordMissing`]；记录不是已停止
    /// 状态返回 [`SubagentError::Internal`]（`Running` 的固定说明是
    /// `the subagent is already running`）；运行时拒绝受理返回
    /// [`SubagentError::Runtime`]；会话已无法打开时返回
    /// [`SubagentError::SessionNotFound`]。
    ///
    /// 状态影响：成功受理后子代理重新进入 `Running`，随后由这次运行的终态结算成
    /// `Completed`/`Failed`/`Terminated`，返回值里的 `status` 就是台账读回的终态。续命
    /// **不预留**新的并发额度：门控的槽位属于派发链路，续命复用同一子代理身份，不占新名额。
    ///
    /// 失败后的状态：记录不会停在 `Running` 上——任何失败都会先把它结算成 `Failed` 并写一个
    /// 稳定的失败分类（`start_failed`/`run_failed`/`closing`/`faulted`/`cancelled`），既有的
    /// 转录不被改写。
    fn resume_stopped<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, SubagentError>>;

    /// 给一个**既有**子代理投递一条输入：运行中排队到下一轮，已收场则开新一轮。
    ///
    /// 职责：按记录现状路由。`Running` 的记录把输入作为插队输入排到当前 Run 的下一轮
    /// （不新建任务）；`Completed`/`Failed`/`Terminated` 的记录开新一轮——实例还在就复用，
    /// 已被回收时由运行时按同一份 `AgentOptions` 重建。这条方法与 [`Subagent::resume_stopped`]
    /// 的区别是**不对状态设限**：续命只服务“已停止”的记录，投递是主代理继续驱动一个子代理
    /// 的正常路径。
    ///
    /// 前置条件：台账里必须有该子代理的记录，且归属是 `parent_session`；`Pending` 的记录还没
    /// 开始执行，投递会被拒绝（固定 `Internal`）。
    ///
    /// 失败约定：记录不存在返回 [`SubagentError::AgentNotFound`]；记录归属别的父会话
    /// 返回 [`SubagentError::SessionRecordMissing`]；`Pending` 记录返回固定说明的
    /// [`SubagentError::Internal`]；运行时拒绝受理返回
    /// [`SubagentError::Runtime`]。
    ///
    /// 状态影响：成功受理后记录回到 `Running`（`Pending` 之外的活状态），随后由这次运行的终态
    /// 结算成 `Completed`/`Failed`/`Terminated`；排队**不**预留新的并发额度。
    fn send_message<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<SubagentMessageResult, SubagentError>>;

    /// 查询一个父会话下可以恢复的子代理候选。
    ///
    /// 职责：从**持久化派发台账**（内存未命中时回读父会话的 `subagents/` 目录，即
    /// `{session_data_dir(parent_session)}/subagents/agent-<agent_id>.ledger.json`）里筛出
    /// `Failed` 且失败分类属于已知上游分类的记录，以及上一进程遗留、被投影为 `Terminated` +
    /// `process_crashed` 的记录；给出失败类型、摘要与恢复推荐等级。不需要（也不读取）会话转录里
    /// 的失败通知：候选只由台账现状决定。只读操作，不经工具管线，也不改变任何子代理的运行状态。
    ///
    /// 失败约定：没有候选（父会话没有记录、或记录都不满足条件）时返回空列表，不返回错误。
    fn query_recovery_candidates<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, SubagentError>>;

    /// 批量恢复指定的子代理，逐个续跑并汇总每个的结果。
    ///
    /// 职责：对调用方选定的标识逐个走续命链路，把未被受理的标识与逐个执行结果分开报告，
    /// 单个失败不影响其他候选。
    ///
    /// 失败约定：本方法本身不返回整体性错误——未被受理的标识留在
    /// [`RecoveryPipelineResult::rejected_agent_ids`]，单个恢复失败记在对应
    /// [`crate::subagent::RecoveryAttempt`] 的 `error` 上（值是稳定错误码）。
    ///
    /// 状态影响：被受理的子代理各自走一次 [`Subagent::resume_stopped`] 的状态迁移（重新
    /// `Running`，随后由这次运行结算）；未被受理的不受影响。续命不预留新的并发额度。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, SubagentError>>;

    /// 查询单个子代理的结果视图。
    ///
    /// 职责：合成任务记录、运行时报告与子会话转录，给出状态、摘要、输出位置与用量。
    /// 只读操作，不经工具管线，也不改变子代理的运行状态。记录按
    /// `{session_data_dir(parent_session)}/subagents/agent-<agent_id>.ledger.json` 定位：父会话
    /// 决定去哪个会话目录找，缺了它就无从定位进程重启后留下的那份记录。
    ///
    /// 失败约定：标识不在该父会话的台账里返回 [`SubagentError::AgentNotFound`]；记录或
    /// 输出读取失败返回 [`SubagentError::Task`] 或 [`SubagentError::Runtime`]；
    /// 超长输出按实现约定截断，不返回错误。
    fn get_subagent_result<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, SubagentError>>;

    /// 等待多个子代理进入终态，超时返回它们当前的观察结果。
    ///
    /// 职责：批量等待，用于父级在一次调用里收集多个子代理的结果。只读操作，不改变
    /// 子代理的运行状态，也不会因为等待超时而终止子代理。所有标识都按同一个父会话的
    /// `subagents/` 台账定位：批量等待不跨会话聚合，父会话就是这次的查询范围。
    ///
    /// 失败约定：超时不是错误，返回当时的观察结果；空列表立即返回空结果；标识不存在
    /// 返回 [`SubagentError::AgentNotFound`]；运行时查询失败返回
    /// [`SubagentError::Runtime`]。
    fn wait_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
        timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, SubagentError>>;

    /// 列出一个父会话下台账里保留的子代理任务。
    ///
    /// 职责：按父会话查任务记录，供父级展示与后续选定要终止或恢复的子代理。只读操作，
    /// 不改变子代理的运行状态。每个父会话最多保留 20 条终态记录；被淘汰的不再出现。
    ///
    /// 失败约定：任务记录读取失败返回 [`SubagentError::Task`] 或
    /// [`SubagentError::Meta`]；该父会话没有子代理时返回空列表，不返回错误。
    fn list_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, SubagentError>>;
}

/// 子代理元数据存储端口：把一份元数据落到父会话的 `subagents/` 目录，并按标识查询回来。
///
/// 写入时机分两次，都由协同层驱动：**子会话建好之后、`run_agent` 受理之前**写身份字段与开始
/// 时间；子代理进入终态时由结果层读回文件、补上终态 `status` 与 `end_time` 后整体替换。此后
/// 这份文件就与子会话一一对应，进程重启、子会话被别的组件读取时都能据此还原"这个子代理是谁
/// 派发的、什么类型、多深、最后怎么了"。
///
/// 读接口只读，不创建目录、不改写文件。
///
/// 文件布局固定为 `{session_data_dir(parent_session_id)}/subagents/agent-{agent_id}.meta.json`：
/// 目录不存在时由实现建出（`create_dir_all`），文件名由 [`SubagentMetadataLocation`] 决定。
///
/// 失败约定：会话目录取不到、目录建不出来、写入未确认或读取/解析失败都返回
/// [`SubagentError::Meta`]（`detail` 是上游原因，可能含本机路径，只留在进程内）；
/// 查询一个从未写过的子代理返回 `Ok(None)`，**不是**错误。
///
/// 与 [`Subagent`] 的边界：本端口只做落盘，不参与门控、台账与结果结算；派发失败**不**回滚
/// 已写下的元数据——失败留下的子会话与元数据文件由会话生命周期统一收场。
pub trait SubagentMetadataStore: Send + Sync {
    /// 写出一份子代理元数据；同名文件已存在时整体替换。
    ///
    /// 目录 `{session_data_dir(parent_session_id)}/subagents` 不存在时先建出来（连同会话目录
    /// 的父级），因此调用方不需要预先建目录。写入是整体替换而不是追加：一份元数据对应一个
    /// 子代理，重复写入说明这份元数据被重新投影（派发时写身份、收场时写终态），后者才是当前
    /// 的正确取值。
    ///
    /// 失败约定：目录建不出来或写入未确认返回 [`SubagentError::Meta`]；元数据
    /// 序列化失败同样返回 [`SubagentError::Meta`]（`detail` 是固定说明，不带文件内容）。
    fn write_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
        metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), SubagentError>>;

    /// 读出一个子代理的元数据；没有落盘记录时返回 `Ok(None)`。
    ///
    /// 只读：不建目录、不创建空文件。文件存在但内容解析不出 [`SubagentMetadata`] 时返回
    /// [`SubagentError::Meta`]——损坏的元数据不静默当成"没有"，调用方据此区分
    /// "这个子代理没有元数据"与"元数据坏了"。
    ///
    /// 读方必须把 `status`/`end_time` 的缺失理解为"尚未收场或旧版本文件"，不要据此推断执行失败。
    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, SubagentError>>;
}
