//! 结果层：把派发计划登记成台账、收敛终态通知、查询与批量等待。
//!
//! 本层是**派发台账的唯一写入口**：执行层只负责跑，结果由这里沉淀——谁派的、跑到哪一步、
//! 摘要多长、失败类型是什么。终止、续命与协调器的查询都读同一份记录，不各自维护影子副本
//! （见 [`crate::subagent::types`] 的模块文档）。
//!
//! # 落盘与内存
//!
//! 生产装配注入 [`crate::subagent::result::ledger::LedgerStoreLayer`] 后，台账变成“活跃在内存、
//! 终态落盘”：子会话建好后第一次写盘，终态与失败分类写盘成功后立刻从内存删除；查询/列表/续命
//! 在内存未命中时回读父会话的 `subagents/` 目录
//! （`{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`，见
//! [`crate::subagent::result::ledger`]）。写盘顺序固定为**先分类、后终态**，避免盘上留下
//! “Failed 但没有分类”的窗口。每个父会话最多保留 20 条终态记录，淘汰只删台账文件，不动
//! `meta.json` 与子会话转录。没有注入存储层时保持原行为（终态记录留在内存），供测试与未接线
//! 的装配使用。
//!
//! # 哪些入口读盘、哪些只读内存
//!
//! 记录在终态落盘后立刻离开内存，因此“按标识定位一条记录”的入口都带 `parent_session`：父会话
//! 决定去哪个会话目录找那份盘上记录（[`SubagentResults::get_result`]、
//! [`SubagentResults::wait_many`]、[`SubagentResults::record`]、
//! [`SubagentResults::claim_termination`]、[`SubagentResults::release_termination`]、
//! [`SubagentResults::settle_background`]、[`SubagentResults::settle_background_classified`] 与
//! [`ResultLayer::begin_resume`]）。
//!
//! 父会话不只是找文件用的目录名，也是**查询范围与归属**：内存里挂在别的父会话下的同名记录同样
//! 不属于这次查询（[`DispatchGate::record_in`]），否则“越界的标识按不存在处理”就只对已经落盘
//! 的记录成立。终止链路需要一个例外来遵守自己的契约——不属于调用方的标识回答 `NotOwner` 而不是
//! `AgentNotFound`——它走只回答一个布尔事实的
//! [`SubagentResults::is_owned_by_another_session`]，看不到记录内容。
//!
//! 另一类入口**只读内存**，签名里也没有父会话：终态通知、失败分类、任务编号与提交标识
//! （[`SubagentResults::notify_terminal`]、[`SubagentResults::classify_failure`]、
//! [`SubagentResults::attach_task`]、[`SubagentResults::attach_submission`] 与
//! [`ResultLayer::classify`]）。它们只在“这次运行还活着、记录一定在内存里”时被调用：`notify_terminal`
//! 里已有 `debug_assert!(live, ...)`。这类入口**不跨重启**——记录已经离开内存就按
//! [`SubagentError::AgentNotFound`] 报出，不去盘上找一个可能属于上一进程的旧副本。
//!
//! # 名字为什么是 `SubagentResults`
//!
//! 契约里已经有一个数据类 [`SubagentResult`] 表示“单个子代理的查询视图”，trait 再叫
//! `SubagentResult` 会在 `use` 处撞名（裁决 41）。trait 用复数表示它管的是**一族**结果，
//! 单个视图仍叫 [`SubagentResult`]。
//!
//! # 首终态生效
//!
//! 一个子代理的一次运行只会有一个终态。重复的终态通知（重试、上层收敛、双写）不改台账，
//! 只记一条固定 WARN：把后到的通知当成新事实会让摘要与终态时间来回跳，查询方看到的历史就
//! 不是历史了。判断与写入在同一个写锁内完成（`DispatchGate::update_record`），因此“先到
//! 者胜”在并发下也成立。
//!
//! “已收场”看两件事：状态是终态，**或**已经写过 `terminal_at`。只看时间戳会漏掉“由
//! [`DispatchGate::upsert_record`] 直接写入 `Completed` 却没有时间戳”的记录，那种记录随后
//! 会被后到的通知改写。
//!
//! # 续命写台账的入口
//!
//! 续命是同一子代理身份上的**新一次运行**，因此它不走 [`SubagentResults::register`]，也不
//! 能直接 [`SubagentResults::notify_terminal`]：旧终态会让“首终态生效”把新运行的终态当成
//! 重复通知丢掉。恢复层用两个内部入口完成这件事：
//!
//! 1. `ResultLayer::begin_resume`：在同一个写锁内要求记录已收场，然后把它重新打开为
//!    `Running`（清终态时间与摘要、保留失败分类）。这一步同时是**占位**：并发到达的第二次
//!    续命会看到非终态而失败，不会在同一身份上开出两条运行。
//! 2. `ResultLayer::classify`：新运行收场后写入或清掉失败分类，让“这次运行失败了吗、为什么”
//!    成为台账的当前事实，而不是沿用它失败之前的旧分类。
//!
//! # 协调器与后台台账的额外入口
//!
//! 协调器只按 trait 持有本层（`Arc<dyn SubagentResults>`），但它需要的几件事不在“登记、通知、
//! 查询”的常规写路径上，因此本层额外暴露八个入口：
//!
//! 1. [`SubagentResults::record`]：读整条记录。终止的归属校验（记录的计划里是不是这个调用方）、
//!    幂等判断（是否已经收场）与任务编号都需要计划与时间戳，结果投影给不全。
//! 2. [`SubagentResults::classify_failure`]：派发失败时按稳定错误码写分类，与
//!    [`SubagentResults::notify_terminal`] 配合完成一次失败结算。
//! 3. [`SubagentResults::attach_task`]：后台/继承型受理后把任务编号写回台账，供随后终止时请求
//!    `stop`；同步形态从不登记任务，也就不写。
//! 4. [`SubagentResults::attach_submission`]：各执行形态在 `run_agent` 返回后把提交标识写回
//!    台账，供列表/查询与续命对齐运行时里的提交。
//! 5. [`SubagentResults::rekey`]：继承型在分叉之后把记录与深度登记迁到子会话标识上；契约要求
//!    记录键等于子会话标识，而计划标识在分叉之前就已铸造。
//! 6. [`SubagentResults::claim_termination`]：终止方在 `abort`/`dispose` 之前**原子认领**这条
//!    记录（置 `terminating`）；已经收场时返回既有终态，终止因此是幂等的。
//! 7. [`SubagentResults::release_termination`]：`abort`/`dispose` 失败（尚未 `stop`）时**回滚**
//!    认领，让监控台账回到按运行报告结算；已收场或已过 `stop` 的认领不受影响。
//! 8. [`SubagentResults::settle_background`]：在途 activation 表的收场入口。在同一个写锁里依次裁决三件事：
//!    报告是不是记录**当前**那次运行的（不是 → `Stale`，什么都不写）；终止方是否已认领（是 →
//!    `Terminated`）；其余按运行报告写终态。
//!
//! 八者都是本层写锁的普通使用者，不引入绕开台账的第二条写路径。
//!
//! # 终止认领（竞态的裁决点）
//!
//! 一个正在跑的后台运行可能同时收到两条收场消息：运行报告（`wait_submission` 返回）与终止
//! （`SubagentCoordinator::terminate`）。谁先写终态谁赢（首终态生效），但“谁先”不能取决于两个
//! 异步任务谁先被调度，否则同一次终止有时记 `Terminated`、有时记 `Completed`。
//!
//! 裁决点是 [`DispatchRecord::terminating`](crate::subagent::types::DispatchRecord)：终止方在
//! `abort` 之前置位，收场方在写任何终态之前与它同一个写锁内复读。置位成功的一方决定终态：
//! 认领先到 → 记录写 `Terminated`、任务登记簿交给终止链路的 `stop`；报告先到 → 记录与任务都按
//! 报告结算，之后的终止只做幂等返回。两条路径都不再看 `finish` 的返回值。
//!
//! # 摘要截断
//!
//! 摘要按**字符**截断并保留尾部（[`truncate_tail`]）：结果总是最后才说明结论，丢头比丢尾
//! 有用；省略号只在真的截断时出现，长度包含省略号本身，因此不会超过 [`RESULT_MAX_CHARS`]。
//!
//! # 没有输出位置
//!
//! [`SubagentResult::output_path`] 恒为 `None`：输出文件由任务运行时创建并登记在任务台账里，
//! 进程内派发记录不持有它。本层不为此去查任务运行时——那会让一次纯内存查询依赖上游可用性，
//! 而输出位置属于任务台账的读取路径；需要它的调用方按 `task_id` 查任务运行时。
//! [`SubagentResult::usage`] 同理：用量来自执行时拿到的运行报告，台账不存它。
//!
//! # 批量等待
//!
//! [`SubagentResults::wait_many`] 每 50ms 轮询一次台账，全部终态就返回；超时返回**当前
//! 快照**而不是错误——调用方常常只想要“现在到哪一步了”，把超时报成失败会让它丢掉已经完成
//! 的那部分结果。`timeout` 为 `None` 表示一直等下去。

//! # 文件
//!
//! 本模块放结果层本身（[`SubagentResults`]、[`ResultLayer`]、记录与结果投影）；
//! [`ledger`] 是派发记录落盘与淘汰，[`metadata`] 是展示用元数据的落盘副本，[`outcome`] 是
//! “提交报告 → 状态/摘要/失败分类”的唯一投影点。

pub mod ledger;
pub mod metadata;
pub mod outcome;

pub use metadata::MetadataStoreLayer;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::SubmissionId;
use chrono::Utc;
use core_contracts::{AgentId, SessionId};
use subagent_contracts::SubagentError;
use subagent_contracts::ports::TaskId;
use subagent_contracts::subagent::{
    BoxFuture, SubagentMetadataLocation, SubagentMetadataStore, SubagentResult, SubagentStatus,
    SubagentTask,
};

use crate::subagent::dispatch::gate::DispatchGate;
use crate::subagent::result::ledger::{LEDGER_CAP_PER_SESSION, LedgerStoreLayer, project_restart};
use crate::subagent::result::metadata::record_terminal_metadata;
use crate::subagent::types::{DispatchPlan, DispatchRecord};

use crate::subagent::TERMINATED_BY_CALLER;

/// 单次结果通知的字符上限（设计 §3.1.6.5 的 8000 字符预算）。
///
/// 超出部分按尾部保留；这是**本层**的上限，通知预算里的条数与总字符数由协调器在发送侧
/// 另行计算，两者不要混用。
pub const RESULT_MAX_CHARS: usize = 8_000;

/// 唤醒摘要的字符上限。
///
/// 唤醒摘要（“子代理已完成”之类的一句话）在通知路径上单独受限，比完整结果短得多：它要进入
/// 提示词，长摘要会把父级的上下文挤掉。由协调器发送通知时使用，本层只提供常量。
pub const WAKEUP_SUMMARY_MAX_CHARS: usize = 120;

/// 静默 fork 的内存保留条数：每个父会话只留最近这么多条终态记录。
///
/// 静默记录不写盘，终态后也不会像持久化台账那样用文件保留历史；没有上限会让内存随调用次数
/// 无限增长。并发上限（每会话 10）小于本值，因此在途记录不会被淘汰。
pub const SILENT_CAP_PER_SESSION: usize = 20;

/// 批量等待的轮询间隔。
///
/// 50ms 是“人眼察觉不到、又不会把台账读成忙等”的经验值：同步子代理常在几十毫秒内结束，
/// 更长的间隔会让父级明显多等一截。
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// 一次终止认领的结果。
///
/// 认领是终止与运行报告之间的裁决点：置位成功的一方决定终态（见模块文档“终止认领”）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminationClaim {
    /// 记录仍是活的，终止方已认领：`terminating` 已置位，后续收场必须写 `Terminated`。
    Claimed,
    /// 记录已经收场：没有可中断的对象，调用方按幂等返回这个终态。
    AlreadyTerminal(SubagentStatus),
}

/// 一次后台收场的裁决结果。
///
/// 由 [`SubagentResults::settle_background`] 在一个写锁内产生，顺序固定：先回答“这份报告是不是
/// 记录当前那次运行的”（[`BackgroundSettlement::Stale`]），再认领优先（
/// [`BackgroundSettlement::Terminated`]），最后按运行报告写终态（[`BackgroundSettlement::Reported`]）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackgroundSettlement {
    /// 报告属于记录当前的那次运行、且没有被终止方认领：本次调用已按运行报告写入终态，调用方仍需
    /// 结算任务端口。
    Reported,
    /// 终止方已认领：本次调用已把记录写成 `Terminated`，任务登记簿的终态由终止链路的 `stop`
    /// 产生，调用方**不要**再 `finish`。
    Terminated,
    /// 记录在本次调用之前已经收场：什么也没写，调用方不要再写任何东西。
    AlreadyTerminal,
    /// 报告不属于记录当前的那次运行：同一条记录已经被续命重新打开并换了提交标识，这份报告是上一次
    /// 运行的迟到结论。本次调用什么也没写，调用方**不要** `finish`——那条任务由它自己的收场方
    /// 结算，用旧报告结算会把一次新运行记成结束。
    Stale,
}

/// 结果层端口：登记、终态通知、单条查询、批量等待与列表。
///
/// 对象安全（返回 [`BoxFuture`]）；实现是 [`ResultLayer`]。本 trait 不执行、不恢复，也不
/// 触发通知的发送——它只管台账里的状态。
pub trait SubagentResults: Send + Sync {
    /// 登记一条派发计划，返回它的任务投影。
    ///
    /// 新记录的 `created_at` 与 `updated_at` 取同一时刻、状态为 [`SubagentStatus::Pending`]。
    /// 同一子代理重复登记会替换旧记录（重新派发），不合并。
    fn register<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<SubagentTask, SubagentError>>;

    /// 子会话建好之后，把这条派发记录第一次落盘。
    ///
    /// 同步/后台形态在 `create_child_session` 之后调用；继承型在 `fork_session` + `rekey` 之后
    /// 调用，因此盘上的 agent id 一定是最终的子会话 id，不会出现临时键。没有持久化台账时是
    /// no-op（测试与未接线的装配）。写失败由实现记 WARN，不让派发失败。
    fn persist_dispatch<'a>(&'a self, plan: DispatchPlan) -> BoxFuture<'a, ()> {
        let _ = plan;
        Box::pin(async {})
    }

    /// 收敛一次终态通知。
    ///
    /// 首个终态生效，`summary` 按 [`RESULT_MAX_CHARS`] 截断。`status` 必须是终态
    /// （[`SubagentStatus::Completed`]、[`SubagentStatus::Failed`]、
    /// [`SubagentStatus::Terminated`]）：参数错误先于台账状态校验，否则一次写错状态的调用会
    /// 被“首终态生效”静默吞掉。
    ///
    /// 重复通知分两种：记录还在内存时是 no-op（只记 WARN）；记录已经落盘并移出内存之后按
    /// [`SubagentError::AgentNotFound`] 报出——本入口不回读盘上那份已经成立的终态，
    /// 调用方照惯例只记 WARN，不据此改写任何状态。
    ///
    /// **只接受本进程内存里的活记录，不跨重启**：调用方是这次运行的收场方（执行层、协调器、
    /// 恢复层、在途 activation 表），记录一定还在内存里。因此本方法没有父会话参数，也不会回读盘上
    /// 属于上一进程的旧副本。
    ///
    /// 失败约定：台账里没有这个子代理 → [`SubagentError::AgentNotFound`]；状态不是
    /// 终态 → [`SubagentError::Internal`]。
    fn notify_terminal<'a>(
        &'a self,
        agent_id: &'a AgentId,
        status: SubagentStatus,
        summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SubagentError>>;

    /// 查询单个子代理的结果视图。
    ///
    /// 非终态的后台/继承型记录是**正常事实**，不是卡死（裁决 50）：受理到运行收场之间记录就是
    /// `Running`，终态由在途 activation 表（[`crate::subagent::Activations`]）在运行报告到达后
    /// 写入。因此 `Pending`/`Running` 的后台记录只说明“任务仍在任务侧推进”，调用方不该据此重试、
    /// 终止或报告异常。
    ///
    /// 记录按父会话定位：内存未命中时回读
    /// `{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`。
    ///
    /// 失败约定：该父会话的台账里没有记录 → [`SubagentError::AgentNotFound`]。
    fn get_result<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, SubagentError>>;

    /// 等待一批子代理全部进入终态，或等到 `timeout` 用尽。
    ///
    /// 返回顺序与 `agent_ids` 一致；超时返回当时的快照（不是错误）。`timeout` 为 `None`
    /// 表示一直等下去；过大的超时会饱和到一个足够远的截止时刻，而不会退化成“永远等待”。
    /// 所有标识都按同一个父会话的 `subagents/` 台账定位。
    ///
    /// 失败约定：任一标识在该父会话的台账里没有记录 → [`SubagentError::AgentNotFound`]；
    /// 空切片立即返回空结果，不轮询。
    fn wait_many<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
        timeout: Option<Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, SubagentError>>;

    /// 列出一个父会话名下的全部记录，按创建时间排序。
    ///
    /// 没有记录的会话返回空列表，不是错误：父会话可能只是还没派发过。
    fn list<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, SubagentError>>;

    /// 读一条完整的派发记录。
    ///
    /// 协调器用它做三件事：终止前的归属校验（记录的 `plan.caller.agent_id` 与调用方是否同一个）、
    /// “是否已经收场”的幂等判断（[`SubagentStatus`] 与 `terminal_at`），以及取后台任务编号去
    /// 请求终止。这些判断需要计划与时间戳，不是 [`SubagentResults::get_result`] 的结果投影能给全的。
    ///
    /// 记录按父会话定位：内存未命中时回读
    /// `{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`，并做重启投影。
    ///
    /// 返回值是记录副本：调用方拿到的是快照，后续写入要再走本层的方法，不会绕过台账的写锁。
    ///
    /// 失败约定：该父会话的台账里没有记录 → [`SubagentError::AgentNotFound`]。
    fn record<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<DispatchRecord, SubagentError>>;

    /// 该子代理是否登记在**别的**父会话名下（终止前的归属判定）。
    ///
    /// 记录按父会话定位（[`SubagentResults::record`]）：越界的标识在读取处就被当成“没有这条
    /// 记录”。终止链路需要一个例外来遵守自己的契约——不属于调用方的标识回答
    /// [`SubagentError::NotOwner`]，而不是 `AgentNotFound`。本方法只回答这一个布尔
    /// 事实，**不返回记录内容**：越界的调用方只该知道这条标识不归自己，不该看到别的会话记录里的
    /// 提示词与摘要。
    ///
    /// 只读本进程内存：记录一收场就离开内存，那时本来也没有可中断的对象，终止按“没有记录”处理。
    fn is_owned_by_another_session<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, bool>;

    /// 写入或清掉一条记录的失败分类。
    ///
    /// 协调器在一次派发失败时按 [`SubagentError::code`] 写入稳定分类，成功时不写。
    /// 分类与终态分两步落库（终态走 [`SubagentResults::notify_terminal`]）：分类只用于恢复候选
    /// 识别、不参与任何一致性判断，因此不值得为它把终态写入拆成两份实现。
    ///
    /// **只接受本进程内存里的活记录，不跨重启**（与 [`SubagentResults::notify_terminal`] 同一
    /// 前提）：分类属于“这次运行为什么没跑成”，记录一定还在内存里。
    ///
    /// 失败约定：没有记录 → [`SubagentError::AgentNotFound`]。
    fn classify_failure<'a>(
        &'a self,
        agent_id: &'a AgentId,
        error_type: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SubagentError>>;

    /// 记录后台/继承型派发登记出来的任务编号，并把记录推进到 [`SubagentStatus::Running`]。
    ///
    /// 异步形态在受理后就把任务编号交给任务运行时，而台账要等终态通知才知道这次尝试收场；
    /// 中间这段时间里，终止链路只能靠这里写下的编号去请求 `stop`。同时把状态从 `Pending` 推到
    /// `Running` 并刷新 `updated_at`（裁决 51）：列表与查询因此不会把一个正在跑的后台子代理报成
    /// “还没开始”。记录若已经收场（正常路径不会发生），只补编号、不改状态。
    ///
    /// 同步形态从不登记任务，也就从不调用本方法。
    ///
    /// **只接受本进程内存里的活记录，不跨重启**：调用方在受理后立刻调用，记录刚由
    /// [`SubagentResults::register`] 写进内存。
    ///
    /// 失败约定：没有记录 → [`SubagentError::AgentNotFound`]。
    fn attach_task<'a>(
        &'a self,
        agent_id: &'a AgentId,
        task_id: TaskId,
    ) -> BoxFuture<'a, Result<(), SubagentError>>;

    /// 记录这次运行受理时拿到的 submission 标识。
    ///
    /// 各执行形态在 `run_agent` 返回之后各调用一次：提交标识是"这次尝试"的凭据，
    /// [`SubagentTask::submission_id`](crate::subagent::SubagentTask) 与续命/查询据此对齐运行时里
    /// 的提交。**不改状态**：记录仍停在 `Pending`，直到 `attach_task`（异步形态受理）或终态通知
    /// 推进它——同步形态没有任务编号，它的状态迁移只发生在收场时。
    ///
    /// 与 [`SubagentResults::attach_task`] 走同一条写锁路径（分两次取锁会让"补编号"与"写终态"
    /// 互相覆盖）。记录已经收场时仍然补写：晚到的提交标识比丢失好，它属于这次尝试而不是终态。
    ///
    /// **只接受本进程内存里的活记录，不跨重启**：调用方在 `run_agent` 受理之后立刻调用，记录
    /// 一定还在内存里（后台形态在把运行交给监控台账之前）。
    ///
    /// 失败约定：没有记录 → [`SubagentError::AgentNotFound`]。调用方（执行层）只记一条
    /// WARN，不把派发改成失败——运行已经受理，台账写不进去是另一件事。
    fn attach_submission<'a>(
        &'a self,
        agent_id: &'a AgentId,
        submission_id: String,
    ) -> BoxFuture<'a, Result<(), SubagentError>>;

    /// 把一条派发记录与它的深度登记迁到新的子代理标识上。
    ///
    /// 继承型 fork 先登记计划标识、分叉之后才知道子会话标识；契约要求记录键、深度登记与
    /// [`SubagentTask::agent_id`](crate::subagent::SubagentTask) 都等于子会话标识，因此在分叉
    /// 与父链接校验之后、任务登记与运行提交之前调用本方法。计划里的 `agent_id` 同时更新，
    /// 结果投影与后续提交编号因此都落在同一个标识上。
    ///
    /// 旧标识没有登记时是 no-op（直接的执行层调用不经过协调器的登记步骤），调用方不必把
    /// 它当成失败。记录已经收场时同样迁移：它仍属于这个子代理，只是终态先到了。
    ///
    /// 失败约定：无。台账是进程内状态，迁移只做键替换，没有可失败的 I/O。
    fn rekey<'a>(&'a self, from: &'a AgentId, to: AgentId) -> BoxFuture<'a, ()>;

    /// 原子认领一次终止：把记录置为“终止中”，并回答它是否已经收场。
    ///
    /// 置位与“是否已经收场”在同一个写锁内完成，因此它是终止与运行报告之间唯一的裁决点：
    /// 认领成功的一方决定终态（见模块文档“终止认领”）。认领之后，在途 activation 表的
    /// [`SubagentResults::settle_background`] 会把收场写成 `Terminated`，而不是运行报告里的
    /// `Completed`/`Failed`。
    ///
    /// 同步形态也用这个入口：它的收场由终止链路自己的终态写入完成，认领只用于让“已经收场”
    /// 的判断保持同一条原子路径。
    ///
    /// 记录按父会话定位（`{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`）：
    /// 已经收场并离开内存的记录仍然回答“已经收场”，终止因此保持幂等。
    ///
    /// 失败约定：该父会话的台账里没有记录 → [`SubagentError::AgentNotFound`]。
    fn claim_termination<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminationClaim, SubagentError>>;

    /// 释放一次尚未生效的终止认领：只在该记录尚未收场时清 `terminating`。
    ///
    /// 终止链路在 `stop` 之前失败（`abort`/`dispose` 报错）时调用：那一次终止没有成立，运行仍在
    /// 继续，监控台账应当回到“按运行报告结算”，不能凭空写 `Terminated`、也不能跳过任务结算。
    /// 已经收场或没有认领的记录什么也不改。
    ///
    /// 只改内存里的活记录：认领本身只存在于内存（记录一收场就离开内存），盘上没有可回滚的认领。
    /// 父会话参数因此只用于与其他入口保持同一形状。
    ///
    /// 失败约定：没有记录 → [`SubagentError::AgentNotFound`]。调用方只记 WARN，不掩盖
    /// 原始的中断/释放错误。
    fn release_termination<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<(), SubagentError>>;

    /// 结算一次后台收场：先校验报告归属，再认领优先，否则写运行报告给出的终态。
    ///
    /// `submission` 是**这次等待**的提交标识，台账据此判定报告归属：记录里的 `submission_id` 与它
    /// 不同，说明这条记录已经被续命重新打开（续命是同一子代理身份上的新一次运行），而手上的报告
    /// 属于上一次运行。这种报告不能改写记录，也不能结算任务，结论是
    /// [`BackgroundSettlement::Stale`]。
    ///
    /// 记录里的 `submission_id` 为 `None` 时按“无法证伪”接受这份报告：受理与写回标识之间的窗口
    /// 只有一次 `attach_submission`，宁可按报告结算，也不要让一次真实收场落空。
    ///
    /// `status` 必须是终态（[`SubagentStatus::Completed`]、[`SubagentStatus::Failed`] 或
    /// [`SubagentStatus::Terminated`]）：参数错误先于台账状态校验。`summary` 按
    /// [`RESULT_MAX_CHARS`] 截断。
    ///
    /// 四种结论见 [`BackgroundSettlement`]：报告不属于当前运行 → `Stale`（什么都不写）；认领过的
    /// 记录写 `Terminated`（摘要固定为终止文案）；其余按 `status` 写入；已经收场则什么都不写。
    /// 任务端口的结算由调用方按结论决定——`Terminated`、`AlreadyTerminal` 与 `Stale` 都**不**调用
    /// `finish`。
    ///
    /// 记录按父会话定位：在途 activation 表从运行报告醒来时，终止链路可能已经抢先写好终态并把记录移出
    /// 内存。此时回读盘上的同一条记录，答案必须是“已经收场”（`AlreadyTerminal`），而不是“没有
    /// 记录”——后者会让调用方补一次 `finish`，把一次已经终止的运行写成完成。
    ///
    /// 失败约定：该父会话的台账里没有记录 → [`SubagentError::AgentNotFound`]；状态不是
    /// 终态 → [`SubagentError::Internal`]。
    fn settle_background<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        submission: &'a SubmissionId,
        status: SubagentStatus,
        summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BackgroundSettlement, SubagentError>>;

    /// 带失败分类的后台收场。
    ///
    /// 默认实现忽略分类并转发到 [`SubagentResults::settle_background`]；生产实现用它在同一次
    /// 写里落下 `status` / `summary` / `error_type`。分类来自
    /// [`crate::subagent::result::outcome::project_outcome`]——上游结构化分类（C8）落地前，它给的是
    /// “这次运行为什么没跑完”的稳定分类。
    fn settle_background_classified<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        submission: &'a SubmissionId,
        status: SubagentStatus,
        summary: Option<&'a str>,
        error_type: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BackgroundSettlement, SubagentError>> {
        let _ = error_type;
        self.settle_background(parent_session, agent_id, submission, status, summary)
    }
}

/// 结果层的实现：只有一份台账句柄，内部无可变状态。
///
/// 门控以 `Arc` 共享：派发层用它算并发与深度，本层用它读写记录，两边看到的是同一份台账。
pub struct ResultLayer {
    /// 派发台账：记录按父会话分组，本层是它唯一的写入口。
    gate: Arc<DispatchGate>,
    /// 持久化台账；缺席时退化为原进程内行为（测试与未接线的装配）。
    ledger: Option<Arc<LedgerStoreLayer>>,
    /// 子代理元数据存储：终态回写用；写失败只记告警，不影响台账。
    metadata_store: Arc<dyn SubagentMetadataStore>,
}

impl ResultLayer {
    /// 用台账句柄与元数据存储构造结果层。
    ///
    /// 装配方把同一个 [`DispatchGate`] 的 `Arc` 交给派发层与本层；测试按同样的形状构造。
    /// 没有持久化台账时保持原行为：终态记录留在内存里。
    pub fn new(gate: Arc<DispatchGate>, metadata_store: Arc<dyn SubagentMetadataStore>) -> Self {
        Self {
            gate,
            ledger: None,
            metadata_store,
        }
    }

    /// 构造带持久化台账的结果层。
    ///
    /// 生产装配用这个构造函数；记录在终态写盘后从内存删除，读取时按需回读磁盘。
    pub(crate) fn with_ledger(
        gate: Arc<DispatchGate>,
        ledger: Arc<LedgerStoreLayer>,
        metadata_store: Arc<dyn SubagentMetadataStore>,
    ) -> Self {
        Self {
            gate,
            ledger: Some(ledger),
            metadata_store,
        }
    }

    /// 把本次收场的终态回写到子代理元数据。
    ///
    /// 只在台账确实由**本次**调用写入终态之后调用：重复的终态通知不改台账，也不该改写元数据。
    /// 写失败只记告警（[`record_terminal_metadata`]），元数据是展示用的落盘副本，不改写台账里
    /// 已经成立的终态。必须在记录从内存删除**之前**调用。
    ///
    /// 元数据位置按 `(父会话, 子代理)` 定位：父会话取**本次收场**的那一份，而不是再按标识从
    /// 内存里反查——反查会命中别的父会话下的同名记录，把终态写到不归这次的元数据文件里。
    async fn persist_terminal_metadata(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
        status: SubagentStatus,
        end_time: chrono::DateTime<Utc>,
    ) {
        let location = SubagentMetadataLocation {
            parent_session_id: parent_session.clone(),
            agent_id: agent_id.clone(),
        };
        record_terminal_metadata(self.metadata_store.as_ref(), &location, status, end_time).await;
    }

    /// 读一条记录：内存优先（活跃记录），否则读盘并做重启投影。
    ///
    /// 记录按 `(父会话, 子代理)` 定位：内存里挂在别的父会话下的记录不属于这次查询（见
    /// [`DispatchGate::record_in`]），只有这条定位规则成立，“父会话就是查询范围”才不是一句空话。
    /// 盘上那条记录同样按父会话定位（`{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`），
    /// 因此内存未命中时读的也是同一个父会话的台账。
    /// 返回值第二项表示它是否来自本进程内存；终态写盘后据此决定要不要从内存删除。
    async fn load(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
    ) -> Result<Option<(DispatchRecord, bool)>, SubagentError> {
        if let Some(record) = self.gate.record_in(parent_session, agent_id) {
            return Ok(Some((record, true)));
        }
        let Some(ledger) = &self.ledger else {
            return Ok(None);
        };
        Ok(ledger
            .read(parent_session, agent_id)
            .await?
            .map(|record| (project_restart(&record, false), false)))
    }

    /// 在已持有台账写锁时读一条记录（语义同 [`ResultLayer::load`]）。
    async fn load_locked(
        &self,
        ledger: &LedgerStoreLayer,
        parent_session: &SessionId,
        agent_id: &AgentId,
    ) -> Result<Option<(DispatchRecord, bool)>, SubagentError> {
        if let Some(record) = self.gate.record_in(parent_session, agent_id) {
            return Ok(Some((record, true)));
        }
        Ok(ledger
            .read(parent_session, agent_id)
            .await?
            .map(|record| (project_restart(&record, false), false)))
    }

    /// 只读内存里那条活记录；缺失按 [`SubagentError::AgentNotFound`] 报出。
    ///
    /// 收场类入口（终态通知、失败分类、任务编号、提交标识）用它：它们的前提是“这次运行还活着”，
    /// 记录一定在内存里，**不跨重启**（见模块文档“哪些入口读盘、哪些只读内存”）。
    fn live(&self, agent_id: &AgentId) -> Result<DispatchRecord, SubagentError> {
        self.gate
            .record(agent_id)
            .ok_or_else(|| SubagentError::AgentNotFound {
                agent_id: agent_id.to_string(),
            })
    }

    /// 把一条记录写穿到磁盘；失败只记一条固定 WARN，不改写主流程结果。
    ///
    /// 先写一次；失败再重试一次（设计 D12）。两次都失败时调用方继续删内存——台账是旁路能力，
    /// 不能为了它把已经发生的派发/终止/续命报成失败。
    async fn write_through(&self, ledger: &LedgerStoreLayer, record: &DispatchRecord) {
        let mut last = None;
        for _ in 0..2 {
            match ledger.write(record).await {
                Ok(()) => return,
                Err(error) => last = Some(error),
            }
        }
        if let Some(error) = last {
            agent_telemetry::event!(Warn, "the dispatch ledger record could not be persisted");
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %record.plan.agent_id,
                code = error.code(),
                "the dispatch ledger record could not be persisted"
            );
        }
    }

    /// 终态写盘后把记录移出内存（没有持久化台账时保持原行为）。
    ///
    /// 只删**本次收场的父会话**下的那一条：同一标识在别的父会话下的记录是另一份事实（见
    /// [`DispatchGate::remove_record_in`]）。
    fn forget_terminal(&self, parent_session: &SessionId, agent_id: &AgentId) {
        if self.ledger.is_some() {
            self.gate.remove_record_in(parent_session, agent_id);
        }
    }

    /// 终态写盘后做一次淘汰；失败只记 WARN。
    async fn prune(&self, parent_session: &SessionId) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        let live: std::collections::HashSet<AgentId> = self
            .gate
            .session_state(parent_session)
            .records()
            .into_keys()
            .collect();
        if let Err(error) = ledger
            .prune(parent_session, LEDGER_CAP_PER_SESSION, &live)
            .await
        {
            agent_telemetry::event!(Warn, "the dispatch ledger eviction pass failed");
            tracing::warn!(
                target: crate::LOG_TARGET,
                code = error.code(),
                "the dispatch ledger eviction pass failed"
            );
        }
    }

    /// 这是不是一条静默记录：不写 meta、不登记任务、不发通知、不写派发台账文件。
    ///
    /// 静默记录只在内存里存在，所有「写盘 / 写元数据 / 移出内存」的分支都要先看它。
    fn is_silent_record(&self, agent_id: &AgentId) -> bool {
        self.gate
            .record(agent_id)
            .is_some_and(|record| record.plan.is_silent())
    }

    /// 静默记录的内存淘汰：每个父会话保留最近 [`SILENT_CAP_PER_SESSION`] 条终态，淘汰最旧的。
    ///
    /// 只淘汰终态记录：在途记录被淘汰会让 `wait_subagents` / `terminate` 找不到它。并发上限
    /// 小于保留条数，因此在途记录不会被这条规则碰到。
    fn trim_silent(&self, parent_session: &SessionId) {
        let mut terminal: Vec<DispatchRecord> = self
            .gate
            .session_state(parent_session)
            .records()
            .into_values()
            .filter(|record| record.plan.is_silent() && record_is_terminal(record))
            .collect();
        if terminal.len() <= SILENT_CAP_PER_SESSION {
            return;
        }
        terminal.sort_by_key(|record| record.terminal_at.unwrap_or(record.updated_at));
        let excess = terminal.len() - SILENT_CAP_PER_SESSION;
        for record in terminal.into_iter().take(excess) {
            self.gate
                .remove_record_in(parent_session, &record.plan.agent_id);
        }
    }

    /// 为一次续命**占住**这条记录：要求它已收场，然后重新打开为 [`SubagentStatus::Running`]。    ///
    /// 续命复用同一子代理身份，产生的是新的一次运行。这一步必须在提交运行之前完成，理由有
    /// 两条：
    ///
    /// 1. **占位**：判断“已收场”与置为 `Running` 在同一个写锁内完成，因此并发的第二次续命
    ///    （或批量恢复里的重复标识）会看到 `Running` 而当场失败，不会在同一身份上开出两条运行。
    /// 2. **让位**：记录离开旧终态之后，新运行的终态才不会被“首终态生效”当成重复通知丢掉。
    ///
    /// 清掉 `terminal_at` 与 `summary`（它们属于已经收场的那次运行），保留 `error_type`：续命
    /// 本身还没失败或成功，分类要等新运行收场由 `classify` 覆盖；保留它让“续命途中”的诊断仍能
    /// 看到上一次失败的原因。同时把终止认领（`terminating`）清回 `false`：那是上一次运行的
    /// 终止方留下的标记，新一次运行必须能按报告结算。
    ///
    /// 只在恢复层内部使用：它不是结果层对外契约的一部分——trait 上的写读入口是登记、终态通知、
    /// 单条查询、批量等待、列表，以及协调器与后台台账需要的记录读取、失败分类、任务编号、提交
    /// 标识、标识迁移、终止认领、认领回滚与后台收场（共十五个方法）；“续命占位”只属于恢复层的
    /// 一次运行，不该成为通用入口。
    ///
    /// 失败约定：没有记录 → [`SubagentError::AgentNotFound`]；记录未收场（`Running`、
    /// `Pending` 或 `Completed` 之外的活状态）→ [`SubagentError::Internal`]，`detail`
    /// 固定为 `"the subagent is already running"`。
    ///
    /// 盘上的记录按父会话定位：重启后内存里没有它，续命必须能读到上一进程留下的那份。
    pub(crate) async fn begin_resume(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
    ) -> Result<(), SubagentError> {
        let now = Utc::now();
        let Some(ledger) = &self.ledger else {
            let claimed = self
                .gate
                .update_record_in(parent_session, agent_id, |record| {
                    if !record_is_terminal(record) {
                        return Err(SubagentError::Internal {
                            detail: ALREADY_RUNNING_DETAIL.to_owned(),
                        });
                    }
                    record.status = SubagentStatus::Running;
                    record.terminal_at = None;
                    record.summary = None;
                    record.terminating = false;
                    record.updated_at = now;
                    Ok(())
                });
            return match claimed {
                Some(result) => result,
                None => Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                }),
            };
        };
        let _guard = ledger.lock().await;
        let Some((record, _live)) = self.load_locked(ledger, parent_session, agent_id).await?
        else {
            return Err(SubagentError::AgentNotFound {
                agent_id: agent_id.to_string(),
            });
        };
        if !record_is_terminal(&record) {
            return Err(SubagentError::Internal {
                detail: ALREADY_RUNNING_DETAIL.to_owned(),
            });
        }
        let mut record = record;
        record.status = SubagentStatus::Running;
        record.terminal_at = None;
        record.summary = None;
        // 认领属于上一次运行：新一次运行没有终止方，监控台账必须能按报告结算它。
        record.terminating = false;
        record.updated_at = now;
        self.write_through(ledger, &record).await;
        let parent_session = record.plan.parent_session_id.clone();
        let depth = record.plan.depth;
        self.gate.upsert_record(&parent_session, record);
        // 终态删除时深度登记也被清掉；续命后的子代理再次派发时仍要按原来的嵌套深度计算。
        self.gate.record_depth(agent_id, depth);
        Ok(())
    }

    /// 写入或清掉一条记录的失败分类。
    ///
    /// 续命的新运行收场之后调用：`Some(code)` 表示这次运行以失败收场、`code` 是它的稳定分类，
    /// `None` 表示这次运行成功、旧分类必须消失（“一次成功的运行不该带着失败类型”）。
    ///
    /// 调用顺序是**先分类、后终态**（设计 D6）：分类写入时记录还不是终态，候选过滤因此不会
    /// 看到“失败但没有分类”的中间态；终态写入随后把状态、摘要与终态时间一次落盘并删内存。
    ///
    /// 失败约定：没有记录 → [`SubagentError::AgentNotFound`]。
    ///
    /// **只读内存**：分类描述的是“这次运行为什么没跑成”，记录一定还在内存里（见模块文档）。
    /// 写盘只是把内存里的这条事实同步到盘上，不靠回读盘来定位它。
    pub(crate) async fn classify(
        &self,
        agent_id: &AgentId,
        error_type: Option<&str>,
    ) -> Result<(), SubagentError> {
        let error_type = error_type.map(str::to_owned);
        // 静默记录只改内存：它不进恢复候选，也没有磁盘副本需要同步。
        if self.is_silent_record(agent_id) {
            let classified = self
                .gate
                .update_record(agent_id, |record| record.error_type = error_type);
            return match classified {
                Some(()) => Ok(()),
                None => Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                }),
            };
        }
        let Some(ledger) = &self.ledger else {
            let classified = self
                .gate
                .update_record(agent_id, |record| record.error_type = error_type);
            return match classified {
                Some(()) => Ok(()),
                None => Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                }),
            };
        };
        let _guard = ledger.lock().await;
        let mut record = self.live(agent_id)?;
        record.error_type = error_type;
        record.updated_at = Utc::now();
        self.write_through(ledger, &record).await;
        let parent_session = record.plan.parent_session_id.clone();
        self.gate.upsert_record(&parent_session, record);
        Ok(())
    }

    /// 写入一条记录的 submission 标识（续命路径与执行层共用的同步入口）。
    ///
    /// 与 [`SubagentResults::attach_submission`] 是同一件事的两条入口：执行层按 trait 持有本层，
    /// 只能走对象安全的那条；恢复层持有具体类型，直接调这里。两者写的是同一条记录、同一把锁。
    ///
    /// 只写 `submission_id`，**不改状态**：状态由 [`SubagentResults::attach_task`]（异步受理）与
    /// [`SubagentResults::notify_terminal`]（收场）推进，提交标识本身不说明"跑到哪一步"。
    ///
    /// 失败约定：没有记录 → [`SubagentError::AgentNotFound`]。
    ///
    /// **只读内存**（与 [`SubagentResults::attach_submission`] 同一前提）：执行层在 `run_agent`
    /// 受理后立刻调用，记录一定还在内存里。
    pub(crate) async fn attach_submission(
        &self,
        agent_id: &AgentId,
        submission_id: &str,
    ) -> Result<(), SubagentError> {
        let submission_id = submission_id.to_owned();
        // 静默记录只更新内存：它没有磁盘副本，写回盘只会造出一份不该存在的台账。
        if self.is_silent_record(agent_id) {
            let attached = self.gate.update_record(agent_id, |record| {
                record.submission_id = Some(submission_id)
            });
            return match attached {
                Some(()) => Ok(()),
                None => Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                }),
            };
        }
        let Some(ledger) = &self.ledger else {
            let attached = self.gate.update_record(agent_id, |record| {
                record.submission_id = Some(submission_id)
            });
            return match attached {
                Some(()) => Ok(()),
                None => Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                }),
            };
        };
        let _guard = ledger.lock().await;
        let mut record = self.live(agent_id)?;
        record.submission_id = Some(submission_id);
        record.updated_at = Utc::now();
        self.write_through(ledger, &record).await;
        let parent_session = record.plan.parent_session_id.clone();
        self.gate.upsert_record(&parent_session, record);
        Ok(())
    }
}

impl SubagentResults for ResultLayer {
    /// 见 [`SubagentResults::register`]。
    fn register<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<SubagentTask, SubagentError>> {
        Box::pin(async move {
            let now = Utc::now();
            let record = DispatchRecord {
                plan,
                status: SubagentStatus::Pending,
                terminating: false,
                submission_id: None,
                task_id: None,
                summary: None,
                error_type: None,
                created_at: now,
                updated_at: now,
                terminal_at: None,
            };
            let task = task_projection(&record);
            let parent_session = record.plan.parent_session_id.clone();
            self.gate.upsert_record(&parent_session, record);
            Ok(task)
        })
    }

    /// 见 [`SubagentResults::persist_dispatch`]：把内存里的 `Pending` 记录写盘。
    fn persist_dispatch<'a>(&'a self, plan: DispatchPlan) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // 静默记录不落盘：派发时如此，终态时也不会补写。
            if plan.is_silent() {
                return;
            }
            let Some(ledger) = &self.ledger else {
                return;
            };
            let _guard = ledger.lock().await;
            let Some(record) = self.gate.record(&plan.agent_id) else {
                return;
            };
            self.write_through(ledger, &record).await;
        })
    }

    /// 见 [`SubagentResults::notify_terminal`]。
    fn notify_terminal<'a>(
        &'a self,
        agent_id: &'a AgentId,
        status: SubagentStatus,
        summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
        Box::pin(async move {
            // 先校验参数：写错状态是调用方的 bug，不该被“首终态生效”当成重复通知咽下去。
            if !is_terminal(status) {
                return Err(SubagentError::Internal {
                    detail: format!("the status {status:?} of agent {agent_id} is not terminal"),
                });
            }
            let now = Utc::now();
            let summary = summary.map(|text| truncate_tail(text, RESULT_MAX_CHARS));
            // 静默记录：只写内存、保留记录，不落盘、不写元数据，并按保留条数淘汰最旧的终态。
            if self.is_silent_record(agent_id) {
                let parent_session = self
                    .gate
                    .record(agent_id)
                    .map(|record| record.plan.parent_session_id.clone());
                let stored = self.gate.update_record(agent_id, |record| {
                    if record_is_terminal(record) {
                        return Err(());
                    }
                    record.status = status;
                    record.summary = summary;
                    record.updated_at = now;
                    record.terminal_at = Some(now);
                    Ok(())
                });
                return match stored {
                    None => Err(SubagentError::AgentNotFound {
                        agent_id: agent_id.to_string(),
                    }),
                    Some(Err(())) => {
                        agent_telemetry::event!(
                            Warn,
                            "a terminal notification arrived for an agent that had already reached a terminal state",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            agent_id = %agent_id,
                            "a terminal notification arrived for an agent that had already reached a terminal state"
                        );
                        Ok(())
                    }
                    Some(Ok(())) => {
                        if let Some(parent_session) = parent_session {
                            self.trim_silent(&parent_session);
                        }
                        Ok(())
                    }
                };
            }
            let Some(ledger) = &self.ledger else {
                let stored = self.gate.update_record(agent_id, |record| {
                    if record_is_terminal(record) {
                        return Err(());
                    }
                    record.status = status;
                    record.summary = summary;
                    record.updated_at = now;
                    record.terminal_at = Some(now);
                    // 元数据位置用记录自己的归属：收场类入口只认内存里的活记录，不再按标识反查。
                    Ok(record.plan.parent_session_id.clone())
                });
                return match stored {
                    None => Err(SubagentError::AgentNotFound {
                        agent_id: agent_id.to_string(),
                    }),
                    Some(Err(())) => {
                        agent_telemetry::event!(
                            Warn,
                            "a terminal notification arrived for an agent that had already reached a terminal state",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            agent_id = %agent_id,
                            "a terminal notification arrived for an agent that had already reached a terminal state"
                        );
                        Ok(())
                    }
                    Some(Ok(parent_session)) => {
                        self.persist_terminal_metadata(&parent_session, agent_id, status, now)
                            .await;
                        Ok(())
                    }
                };
            };
            let parent_session = {
                let _guard = ledger.lock().await;
                // 收场类入口只接受本进程内存里的活记录：记录已经离开内存说明它早在别处收场了。
                let mut record = self.live(agent_id)?;
                if record_is_terminal(&record) {
                    agent_telemetry::event!(
                        Warn,
                        "a terminal notification arrived for an agent that had already reached a terminal state",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = %agent_id,
                        "a terminal notification arrived for an agent that had already reached a terminal state"
                    );
                    return Ok(());
                }
                record.status = status;
                record.summary = summary;
                record.updated_at = now;
                record.terminal_at = Some(now);
                self.write_through(ledger, &record).await;
                // 终态已经落盘（或重试后仍失败）：先把内存副本刷成同一个终态，再删除；
                // 这样删除前到达的并发读取不会看到“内存 Running、磁盘 Failed”的短暂分裂。
                self.gate
                    .upsert_record(&record.plan.parent_session_id, record.clone());
                self.persist_terminal_metadata(
                    &record.plan.parent_session_id,
                    agent_id,
                    status,
                    now,
                )
                .await;
                self.forget_terminal(&record.plan.parent_session_id, agent_id);
                record.plan.parent_session_id.clone()
            };
            self.prune(&parent_session).await;
            Ok(())
        })
    }

    /// 见 [`SubagentResults::get_result`]。
    fn get_result<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, SubagentError>> {
        Box::pin(async move {
            match self.load(parent_session, agent_id).await? {
                Some((record, _live)) => Ok(result_projection(&record)),
                None => Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                }),
            }
        })
    }

    /// 见 [`SubagentResults::wait_many`]。
    fn wait_many<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
        timeout: Option<Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, SubagentError>> {
        Box::pin(async move {
            if agent_ids.is_empty() {
                return Ok(Vec::new());
            }
            let deadline = deadline_of(timeout);
            // 调用内缓存：已经看到终态的 id 不再读内存/读盘（终态记录不会再变，除非有人续命；
            // 续命是另一个调用，等待方按“已经到达过终态”处理）。
            let mut observed: HashMap<AgentId, SubagentResult> = HashMap::new();
            loop {
                for agent_id in agent_ids {
                    if observed.get(agent_id).is_some_and(result_is_terminal) {
                        continue;
                    }
                    let Some((record, _live)) = self.load(parent_session, agent_id).await? else {
                        return Err(SubagentError::AgentNotFound {
                            agent_id: agent_id.to_string(),
                        });
                    };
                    let result = result_projection(&record);
                    observed.insert(agent_id.clone(), result);
                }
                let all_terminal = agent_ids
                    .iter()
                    .all(|agent_id| observed.get(agent_id).is_some_and(result_is_terminal));
                let expired = deadline.is_some_and(|deadline| Instant::now() >= deadline);
                if all_terminal || expired {
                    return Ok(agent_ids
                        .iter()
                        .map(|agent_id| {
                            observed
                                .get(agent_id)
                                .cloned()
                                .expect("每次循环都会为每个 id 留下一份观察")
                        })
                        .collect());
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        })
    }

    /// 见 [`SubagentResults::list`]。
    fn list<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, SubagentError>> {
        Box::pin(async move {
            // 活跃记录在内存；终态记录在盘上。按 agent id 去重时内存优先（它是最新状态）。
            let mut records: BTreeMap<AgentId, DispatchRecord> =
                self.gate.session_state(parent_session).records();
            // 静默记录不出现在列表里：它没有 meta 也没有台账，列表是「可跟踪子代理」的视图。
            records.retain(|_, record| !record.plan.is_silent());
            if let Some(ledger) = &self.ledger {
                match ledger.list(parent_session).await {
                    Ok(persisted) => {
                        for record in persisted {
                            let projected = project_restart(&record, false);
                            records
                                .entry(projected.plan.agent_id.clone())
                                .or_insert(projected);
                        }
                    }
                    Err(error) => {
                        agent_telemetry::event!(
                            Warn,
                            "the persisted dispatch records could not be listed",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            code = error.code(),
                            "the persisted dispatch records could not be listed"
                        );
                    }
                }
            }
            let mut tasks: Vec<SubagentTask> = records.values().map(task_projection).collect();
            // 台账按标识索引，列表要按创建时间：时间相同（同一纳秒）时再按标识定序，
            // 让返回顺序在任何时钟精度下都稳定。
            tasks.sort_by(|left, right| {
                left.created_at
                    .cmp(&right.created_at)
                    .then_with(|| left.agent_id.cmp(&right.agent_id))
            });
            Ok(tasks)
        })
    }

    /// 见 [`SubagentResults::record`]。
    fn record<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<DispatchRecord, SubagentError>> {
        Box::pin(async move {
            match self.load(parent_session, agent_id).await? {
                Some((record, _live)) => Ok(record),
                None => Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                }),
            }
        })
    }

    /// 见 [`SubagentResults::is_owned_by_another_session`]：只读本进程内存里的归属，不返回内容。
    fn is_owned_by_another_session<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.gate
                .record(agent_id)
                .is_some_and(|record| record.plan.parent_session_id != *parent_session)
        })
    }

    /// 见 [`SubagentResults::classify_failure`]。
    fn classify_failure<'a>(
        &'a self,
        agent_id: &'a AgentId,
        error_type: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
        Box::pin(async move { self.classify(agent_id, error_type).await })
    }

    /// 见 [`SubagentResults::attach_task`]。
    ///
    /// 状态推进只在记录还没收场时发生：已经写下终态时间的记录不该被“受理”改回 `Running`。
    /// 记录收场之后仍然补写任务编号——编号是这次尝试的凭据，晚到也比丢失好。
    fn attach_task<'a>(
        &'a self,
        agent_id: &'a AgentId,
        task_id: TaskId,
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
        Box::pin(async move {
            let now = Utc::now();
            let Some(ledger) = &self.ledger else {
                let attached = self.gate.update_record(agent_id, |record| {
                    record.task_id = Some(task_id);
                    if !record_is_terminal(record) {
                        record.status = SubagentStatus::Running;
                        record.updated_at = now;
                    }
                });
                return match attached {
                    Some(()) => Ok(()),
                    None => Err(SubagentError::AgentNotFound {
                        agent_id: agent_id.to_string(),
                    }),
                };
            };
            let _guard = ledger.lock().await;
            let mut record = self.live(agent_id)?;
            record.task_id = Some(task_id);
            if !record_is_terminal(&record) {
                record.status = SubagentStatus::Running;
                record.updated_at = now;
            }
            self.write_through(ledger, &record).await;
            let parent_session = record.plan.parent_session_id.clone();
            self.gate.upsert_record(&parent_session, record);
            Ok(())
        })
    }

    /// 见 [`SubagentResults::attach_submission`]：写提交标识，不改状态。
    fn attach_submission<'a>(
        &'a self,
        agent_id: &'a AgentId,
        submission_id: String,
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
        Box::pin(
            async move { ResultLayer::attach_submission(self, agent_id, &submission_id).await },
        )
    }

    /// 见 [`SubagentResults::claim_termination`]：同一个写锁内判断“是否已收场 + 置 `terminating`”。
    fn claim_termination<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminationClaim, SubagentError>> {
        Box::pin(async move {
            let Some(ledger) = &self.ledger else {
                let claimed = self
                    .gate
                    .update_record_in(parent_session, agent_id, |record| {
                        if record_is_terminal(record) {
                            return TerminationClaim::AlreadyTerminal(record.status);
                        }
                        record.terminating = true;
                        TerminationClaim::Claimed
                    });
                return claimed.ok_or_else(|| SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                });
            };
            let _guard = ledger.lock().await;
            let Some((record, live)) = self.load_locked(ledger, parent_session, agent_id).await?
            else {
                return Err(SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                });
            };
            // 已经收场、或记录只存在于盘上（上一进程留下的、或本次已收场被移出内存）：没有可中断的
            // 活记录，终止按幂等返回既有终态。
            if record_is_terminal(&record) || !live {
                return Ok(TerminationClaim::AlreadyTerminal(record.status));
            }
            let claimed = self
                .gate
                .update_record_in(parent_session, agent_id, |record| {
                    record.terminating = true;
                    TerminationClaim::Claimed
                });
            claimed.ok_or_else(|| SubagentError::AgentNotFound {
                agent_id: agent_id.to_string(),
            })
        })
    }

    /// 见 [`SubagentResults::rekey`]：把记录与深度登记一起换键。
    fn rekey<'a>(&'a self, from: &'a AgentId, to: AgentId) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(ledger) = &self.ledger else {
                self.gate.rekey_record(from, to);
                return;
            };
            let _guard = ledger.lock().await;
            let record = self.gate.record(from);
            if !self.gate.rekey_record(from, to.clone()) {
                return;
            }
            let Some(mut record) = record else {
                return;
            };
            record.plan.agent_id = to;
            // 只有已经落盘的记录才需要搬文件：正常的继承型第一次落盘在 rekey 之后；失败路径
            // 把键迁回计划标识时，这里同步搬回，避免盘上留下孤儿记录。
            //
            // 盘上的父会话是记录自己的 `plan.parent_session_id`（迁移只换键，不换归属）：台账
            // 因此仍然落在同一个会话目录里，只换文件名。
            let parent_session = record.plan.parent_session_id.clone();
            match ledger.read(&parent_session, from).await {
                Ok(Some(_)) => {
                    if let Err(error) = ledger.write(&record).await {
                        agent_telemetry::event!(
                            Warn,
                            "the dispatch ledger record could not be rekeyed",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            agent_id = %record.plan.agent_id,
                            code = error.code(),
                            "the dispatch ledger record could not be rekeyed"
                        );
                        return;
                    }
                    if let Err(error) = ledger.delete(&parent_session, from).await {
                        agent_telemetry::event!(
                            Warn,
                            "the old dispatch ledger record could not be removed after rekey",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            agent_id = %from,
                            code = error.code(),
                            "the old dispatch ledger record could not be removed after rekey"
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "the dispatch ledger record could not be read before rekey",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = %from,
                        code = error.code(),
                        "the dispatch ledger record could not be read before rekey"
                    );
                }
            }
        })
    }

    /// 见 [`SubagentResults::release_termination`]：尚未收场时清掉 `terminating`。
    ///
    /// 认领只存在于内存（记录一收场就离开内存），盘上没有可回滚的认领：本方法因此不读盘。父会话
    /// 仍然是**范围**——它与其他按 `(父会话, 子代理)` 定位的入口一致，越界的释放改不到别的会话
    /// 下的记录，缺记录时按幂等处理。
    fn release_termination<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
        Box::pin(async move {
            if self.ledger.is_some() {
                // 有持久化台账时，记录可能已经落盘并从内存消失；没有可释放的认领按幂等处理。
                if let Some(record) = self.gate.record_in(parent_session, agent_id)
                    && !record_is_terminal(&record)
                {
                    self.gate
                        .update_record_in(parent_session, agent_id, |record| {
                            record.terminating = false;
                        });
                }
                return Ok(());
            }
            let released = self
                .gate
                .update_record_in(parent_session, agent_id, |record| {
                    // 与认领同一口径：已经收场的记录不再改；未收场时无条件清掉落空认领（幂等）。
                    if !record_is_terminal(record) {
                        record.terminating = false;
                    }
                });
            released.ok_or_else(|| SubagentError::AgentNotFound {
                agent_id: agent_id.to_string(),
            })
        })
    }

    /// 见 [`SubagentResults::settle_background`]：先校验报告归属，再认领优先，否则写运行报告的终态。
    ///
    /// 判断与写入在同一个写锁内完成：认领与运行报告的收场不可能都成功，先到的一方决定终态。
    /// 认领过（`terminating`）时写 [`SubagentStatus::Terminated`]，摘要固定为终止文案
    /// `terminated by caller`——与终止链路写的是同一句事实。
    fn settle_background<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        submission: &'a SubmissionId,
        status: SubagentStatus,
        summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BackgroundSettlement, SubagentError>> {
        ResultLayer::settle_background_classified(
            self,
            parent_session,
            agent_id,
            submission,
            status,
            summary,
            None,
        )
    }

    /// 见 [`SubagentResults::settle_background_classified`]。
    fn settle_background_classified<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        submission: &'a SubmissionId,
        status: SubagentStatus,
        summary: Option<&'a str>,
        error_type: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BackgroundSettlement, SubagentError>> {
        Box::pin(async move {
            // 先校验参数：写错状态是调用方的 bug，不该被“首终态生效”当成重复通知咽下去。
            if !is_terminal(status) {
                return Err(SubagentError::Internal {
                    detail: format!("the status {status:?} of agent {agent_id} is not terminal"),
                });
            }
            let now = Utc::now();
            let summary = summary.map(|text| truncate_tail(text, RESULT_MAX_CHARS));
            // 静默记录：无任务可结算，只把终态写回内存记录并做保留淘汰。
            //
            // TODO(silent-result-summary): `summary` 已按 [`RESULT_MAX_CHARS`] 截断；静默 fork
            // 的子会话不写转录、没有正文可回读，调用方要拿完整正文只能靠为该形态单独放宽上限
            // 或另存内存正文。
            if self.is_silent_record(agent_id) {
                let settled = self
                    .gate
                    .update_record_in(parent_session, agent_id, |record| {
                        if record_is_terminal(record) {
                            return BackgroundSettlement::AlreadyTerminal;
                        }
                        if !reports_on_current_run(record, submission) {
                            return BackgroundSettlement::Stale;
                        }
                        if record.terminating {
                            record.status = SubagentStatus::Terminated;
                            record.summary = Some(TERMINATED_BY_CALLER.to_owned());
                            record.error_type = None;
                            record.updated_at = now;
                            record.terminal_at = Some(now);
                            return BackgroundSettlement::Terminated;
                        }
                        record.status = status;
                        record.summary = summary;
                        record.error_type = if status == SubagentStatus::Completed {
                            None
                        } else {
                            error_type.map(str::to_owned)
                        };
                        record.updated_at = now;
                        record.terminal_at = Some(now);
                        BackgroundSettlement::Reported
                    });
                let settlement = settled.ok_or_else(|| SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                })?;
                if !matches!(
                    settlement,
                    BackgroundSettlement::AlreadyTerminal | BackgroundSettlement::Stale
                ) {
                    self.trim_silent(parent_session);
                }
                return Ok(settlement);
            }
            let Some(ledger) = &self.ledger else {
                let settled = self
                    .gate
                    .update_record_in(parent_session, agent_id, |record| {
                        if record_is_terminal(record) {
                            return BackgroundSettlement::AlreadyTerminal;
                        }
                        if !reports_on_current_run(record, submission) {
                            return BackgroundSettlement::Stale;
                        }
                        if record.terminating {
                            record.status = SubagentStatus::Terminated;
                            record.summary = Some(TERMINATED_BY_CALLER.to_owned());
                            record.error_type = None;
                            record.updated_at = now;
                            record.terminal_at = Some(now);
                            return BackgroundSettlement::Terminated;
                        }
                        record.status = status;
                        record.summary = summary;
                        record.error_type = if status == SubagentStatus::Completed {
                            None
                        } else {
                            error_type.map(str::to_owned)
                        };
                        record.updated_at = now;
                        record.terminal_at = Some(now);
                        BackgroundSettlement::Reported
                    });
                let settlement = settled.ok_or_else(|| SubagentError::AgentNotFound {
                    agent_id: agent_id.to_string(),
                })?;
                if !matches!(
                    settlement,
                    BackgroundSettlement::AlreadyTerminal | BackgroundSettlement::Stale
                ) {
                    let written = if matches!(settlement, BackgroundSettlement::Terminated) {
                        SubagentStatus::Terminated
                    } else {
                        status
                    };
                    self.persist_terminal_metadata(parent_session, agent_id, written, now)
                        .await;
                }
                return Ok(settlement);
            };
            let (settlement, parent_session) = {
                let _guard = ledger.lock().await;
                // 这一层可能内存缺失：终止链路可能已经抢先写好终态并把记录移出内存。回读盘上的
                // 同一条记录，答案才是“已经收场”（见方法的契约说明）。
                let Some((mut record, live)) =
                    self.load_locked(ledger, parent_session, agent_id).await?
                else {
                    return Err(SubagentError::AgentNotFound {
                        agent_id: agent_id.to_string(),
                    });
                };
                if record_is_terminal(&record) {
                    return Ok(BackgroundSettlement::AlreadyTerminal);
                }
                // 报告归属先于认领：迟到的旧报告既不能结算记录，也不能替新运行写 `Terminated`。
                if !reports_on_current_run(&record, submission) {
                    return Ok(BackgroundSettlement::Stale);
                }
                debug_assert!(live, "a live dispatch record belongs to this process");
                let settlement = if record.terminating {
                    record.status = SubagentStatus::Terminated;
                    record.summary = Some(TERMINATED_BY_CALLER.to_owned());
                    record.error_type = None;
                    BackgroundSettlement::Terminated
                } else {
                    record.status = status;
                    record.summary = summary;
                    record.error_type = if status == SubagentStatus::Completed {
                        None
                    } else {
                        error_type.map(str::to_owned)
                    };
                    BackgroundSettlement::Reported
                };
                record.updated_at = now;
                record.terminal_at = Some(now);
                self.write_through(ledger, &record).await;
                if live {
                    self.gate
                        .upsert_record(&record.plan.parent_session_id, record.clone());
                }
                let written = if matches!(settlement, BackgroundSettlement::Terminated) {
                    SubagentStatus::Terminated
                } else {
                    status
                };
                self.persist_terminal_metadata(
                    &record.plan.parent_session_id,
                    agent_id,
                    written,
                    now,
                )
                .await;
                self.forget_terminal(&record.plan.parent_session_id, agent_id);
                (settlement, record.plan.parent_session_id.clone())
            };
            self.prune(&parent_session).await;
            Ok(settlement)
        })
    }
}

/// 状态是否是终态：只有这三个会写 `terminal_at`。
fn is_terminal(status: SubagentStatus) -> bool {
    matches!(
        status,
        SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Terminated
    )
}

/// 记录是否已经收场：状态是终态，**或**已经写过终态时间。
///
/// 两个条件都要看：台账允许调用方用 [`DispatchGate::upsert_record`] 直接写入 `Completed`
/// 而不带时间戳，只看 `terminal_at` 会让这种记录被后到的通知改写。
///
/// 协调器做终止的幂等判断时用同一个口径：收场之后既没有可中断的 Run，也没有可结算的排队输入。
pub(crate) fn record_is_terminal(record: &DispatchRecord) -> bool {
    is_terminal(record.status) || record.terminal_at.is_some()
}

/// 这份收场报告是否属于记录**当前**的那次运行。
///
/// 续命是同一子代理身份上的新一次运行：`begin_resume` 把记录重新打开，`attach_submission` 随后
/// 写上新运行的提交标识。上一次运行的监控还挂在 `wait_submission` 上时，它拿到的报告与记录里的
/// 标识不同——按标识判断，迟到的那份报告只会得到“不属于当前运行”，不会把新运行记成结束。
///
/// 记录里还没有 `submission_id` 时按“无法证伪”接受：受理与写回标识之间只有一次
/// `attach_submission`，误拒会让一次真实收场落空，而误接受只是一次与后台形态等价的行为。
fn reports_on_current_run(record: &DispatchRecord, submission: &SubmissionId) -> bool {
    match record.submission_id.as_deref() {
        Some(current) => current == submission.as_str(),
        None => true,
    }
}

/// 结果快照是否已经收场；口径与 [`record_is_terminal`] 一致。
fn result_is_terminal(result: &SubagentResult) -> bool {
    is_terminal(result.status) || result.terminal_at.is_some()
}

/// 把超时换算成截止时刻；`None` 表示一直等下去。
///
/// 过大的超时会被饱和到一个足够远的截止时刻（[`FAR_FUTURE`]），而不是让 `Instant` 溢出后
/// 悄悄退化成“永远等待”：调用方明确给了上限，就必须有一个上限。极端情况下连饱和后的值都
/// 加不上（`Instant` 表示范围极小），此时才退化为没有截止时间——仍然不 panic。
fn deadline_of(timeout: Option<Duration>) -> Option<Instant> {
    let timeout = timeout?;
    let now = Instant::now();
    now.checked_add(timeout.min(FAR_FUTURE))
        .or_else(|| now.checked_add(FAR_FUTURE))
}

/// 超时饱和用的“足够远”的时刻：一百年。批量等待的实际上限是会话寿命，远小于它。
const FAR_FUTURE: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 100);

/// 续命占位失败时的固定 `detail`，与判定条件一起构成契约。
///
/// 并发到达的续命无论在哪一步被拒（结果层占位，还是恢复层的前置校验），拿到的都是这一句：
/// 调用方据此知道“不是这次续命写错了什么，而是同一个子代理已经在跑”。
pub(crate) const ALREADY_RUNNING_DETAIL: &str = "the subagent is already running";

/// 记录 → 任务投影（列表与登记共用同一份字段翻译）。
fn task_projection(record: &DispatchRecord) -> SubagentTask {
    SubagentTask {
        submission_id: record.submission_id.clone(),
        agent_id: record.plan.agent_id.clone(),
        parent_agent_id: record.plan.parent_agent_id.clone(),
        parent_session_id: record.plan.parent_session_id.clone(),
        agent_type: record.plan.input.agent_type.clone(),
        description: record.plan.input.description.clone(),
        form: record.plan.form,
        status: record.status,
        created_at: record.created_at,
        updated_at: record.updated_at,
        terminal_at: record.terminal_at,
    }
}

/// 记录 → 结果投影。
///
/// `output_path` 与 `usage` 恒为 `None`，理由见模块文档“没有输出位置”。
fn result_projection(record: &DispatchRecord) -> SubagentResult {
    SubagentResult {
        agent_id: record.plan.agent_id.clone(),
        task_id: record.task_id.clone(),
        status: record.status,
        summary: record.summary.clone(),
        output_path: None,
        terminal_at: record.terminal_at,
        usage: None,
        error_type: record.error_type.clone(),
    }
}

/// 按字符保留尾部，截断时在前面补一个省略号。
///
/// 长度按 `char` 而不是字节算：按字节截会把多字节字符切成无效的 UTF-8。返回值满足
/// `chars().count() <= limit`——省略号计入上限，因此截断后正好是 `limit` 个字符；
/// 未截断时原样返回，连省略号都不加，调用方据此判断“有没有被截过”。`limit` 为 0 时
/// 只能返回空串：连省略号都放不下。
pub fn truncate_tail(text: &str, limit: usize) -> String {
    let length = text.chars().count();
    if length <= limit {
        return text.to_owned();
    }
    if limit == 0 {
        return String::new();
    }
    let tail: String = text.chars().skip(length - (limit - 1)).collect();
    format!("…{tail}")
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/result/tests.rs"]
mod tests;
