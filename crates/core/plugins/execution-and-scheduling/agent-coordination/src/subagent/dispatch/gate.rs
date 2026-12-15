//! 派发门控：嵌套深度校验与同父会话并发计数。
//!
//! 门控是派发链路上**唯一**的准入判定点：深度超限与并发超限都在这里拒绝，执行层因此
//! 不必再检查一遍。计数随 [`GateSlot`] 存活，槽位释放即归还，派发失败不占槽位。槽位的
//! 释放时机由协调器决定（裁决 48）：同步形态等 `execute` 返回（等于终态），后台/继承型在
//! 受理时立即释放，因此并发上限统计的是在途 `execute` 调用，不是“在跑的子代理”。
//!
//! # 为什么用 `std::sync` 的 `RwLock`
//!
//! 本 crate 不依赖 `parking_lot`，而这里的临界区只有一次哈希查找加一对整数运算，持锁时间
//! 在纳秒级：`std::sync` 已经够快，少一个依赖比少一次常量因子更重要。代价是锁会中毒。
//! 计数器只是一个整数，上一个持有者恐慌也不会让它停在半个状态，因此中毒后统一取回内部
//! 数据继续用，而不是把「别人恐慌过」放大成整场派发失败。
//!
//! # 错误优先级
//!
//! **先深度、后并发**：两项同时超限时报 [`AgentCoordinationError::NestedDepthExceeded`]。
//! 深度是请求本身的性质（重试、换会话都不会通过），并发是当时的负载（等一会儿就可能
//! 通过）；先报哪个决定了调用方该重试还是该改请求，所以顺序是契约，不是实现细节。
//!
//! # 计数器归属
//!
//! 计数器由门控自持（设计 §9 裁决 5）；任务运行时适配器接上后，并发配额由登记册在
//! `start` 内结算，届时这里只保留深度校验。
//!
//! # 台账不逐条过期，但落盘副本有上限（裁决 49）
//!
//! 按父会话的计数与记录、按子代理的深度**都不会被逐条淘汰**：它们活在进程里，随插件代次一起
//! 销毁——装配任务里的 `defer` 在代次退出时回收整份门控，不需要（也不允许）由某条派发路径
//! 顺手删除别的会话的记录。因此这里的“只增不减”是有意的生命周期约定，不是遗漏。
//! 唯一的内存“删除”是结果层在终态落盘成功后的 [`DispatchGate::remove_record_in`]：记录从此由盘上的
//! `{session_data_dir(父会话)}/subagents/agent-<id>.ledger.json` 回答，内存只保留活跃记录；落盘
//! 副本按每个父会话 20 条终态记录淘汰（见 `result::ledger`）。唯一的“改键”是继承型分叉的
//! [`DispatchGate::rekey_record`]：记录与深度从分叉前铸造的计划标识迁到子会话标识，条数不变，
//! 只是换一个键。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use agent_coordination_contracts::AgentCoordinationError;
use core_contracts::{AgentId, SessionId};

use crate::config::GateSettings;
use crate::subagent::types::{DispatchRecord, ParentSessionState};

/// 门控共享的计数容器；`DispatchGate` 与它发出的每个 [`GateSlot`] 各持一个 `Arc`。
///
/// 两把锁互不嵌套：深度台账与父会话计数各自独立，取锁顺序因此不影响正确性。
struct Counters {
    /// 按父会话分组的计数与派发记录。
    sessions: RwLock<HashMap<SessionId, ParentSessionState>>,
    /// 子代理深度台账，供下一次派发计算 `depth + 1`。
    depths: RwLock<HashMap<AgentId, u32>>,
    /// 装配时读到的门控阈值。
    limits: GateSettings,
}

/// 门控：每个父会话的运行计数 + 每个子代理的深度台账；计数随 [`GateSlot`] 释放。
///
/// 句柄本身可克隆：克隆共享同一份计数，因此派发层可以把门控同时放进工具注册与恢复台账，
/// 而不必让某一方持有唯一所有权。
#[derive(Clone)]
pub struct DispatchGate {
    /// 共享计数容器。
    counters: Arc<Counters>,
}

impl DispatchGate {
    /// 用给定的门控阈值构造一份空台账。
    ///
    /// 阈值在构造时取快照，运行期改动环境变量不影响已经建好的门控（与
    /// [`GateSettings`] 的「入口读一次」约定一致）。
    pub fn new(gates: GateSettings) -> Self {
        Self {
            counters: Arc::new(Counters {
                sessions: RwLock::new(HashMap::new()),
                depths: RwLock::new(HashMap::new()),
                limits: gates,
            }),
        }
    }

    /// 先校验深度、再校验并发；两者都通过后占用一个槽位。
    ///
    /// `parent_session` 是计数分组的父会话，`depth` 是本次派发请求的嵌套深度（主会话
    /// 直接派发为 1）。成功返回的槽位由协调器在 `execute` 返回后立即归还：同步形态的返回就是
    /// 子代理终态，后台/继承型的返回只是受理，运行仍在继续（裁决 48，见
    /// [`crate::subagent`] 的模块文档）。提前丢弃等于提前归还并发名额。
    ///
    /// 拒绝时不留任何痕迹：并发满额时先判满、再建条目，因此既没有计数变化，也不为这个父会话
    /// 新建（空的）会话状态。
    ///
    /// 错误优先级固定为先深度后并发，见模块文档。
    pub fn reserve(
        &self,
        parent_session: &SessionId,
        depth: u32,
    ) -> Result<GateSlot, AgentCoordinationError> {
        self.check_depth(depth)?;
        self.take_slot(parent_session)
    }

    /// 当前父会话运行中的子代理数（诊断与测试用）。
    ///
    /// 没有登记过的会话返回 0：门控不为只读查询建条目。
    pub fn running(&self, parent_session: &SessionId) -> u32 {
        read(&self.counters.sessions)
            .get(parent_session)
            .map_or(0, |state| state.running)
    }

    /// 已登记的子代理深度；未登记返回 None。
    ///
    /// 派发层用它把「父代理深度」翻译成「本次派发深度」；未登记意味着父代理不是本进程
    /// 派发的（例如进程重启后恢复），调用方按主会话处理。
    pub fn depth_of(&self, agent_id: &AgentId) -> Option<u32> {
        read(&self.counters.depths).get(agent_id).copied()
    }

    /// 登记子代理深度，供下一次派发计算 `depth + 1`。
    ///
    /// 同一子代理重复登记时以最后一次为准：续命后的深度由新的派发决定，不叠加。
    pub fn record_depth(&self, agent_id: &AgentId, depth: u32) {
        write(&self.counters.depths).insert(agent_id.clone(), depth);
    }

    /// 父会话状态容器（Task 13 的台账要往同一容器里写记录）。
    ///
    /// 视图只暴露读访问器，不暴露锁：持锁跨 `await` 是这类台账最容易踩的坑，视图的每次
    /// 读取各自取一次读锁，调用方因此不可能把守卫带出函数。
    pub fn session_state(&self, parent_session: &SessionId) -> ParentSessionView<'_> {
        ParentSessionView {
            sessions: &self.counters.sessions,
            parent_session: parent_session.clone(),
        }
    }

    /// 登记或替换一条派发记录；由结果层写入。
    ///
    /// `parent_session` 必须与 `record.plan.parent_session_id` 同值：台账按父会话分组索引，
    /// 两者都来自同一个派发计划。同一子代理重复登记时以最后一次为准——重新派发或续命都会
    /// 覆盖旧记录，这与 [`DispatchGate::record_depth`] 的约定一致。
    pub fn upsert_record(&self, parent_session: &SessionId, record: DispatchRecord) {
        debug_assert_eq!(
            record.plan.parent_session_id, *parent_session,
            "a dispatch record must be filed under its plan's parent session"
        );
        write(&self.counters.sessions)
            .entry(parent_session.clone())
            .or_default()
            .records
            .insert(record.plan.agent_id.clone(), record);
    }

    /// 按子代理标识查记录。
    ///
    /// 复杂度与**会话总数**成正比：台账按父会话分组，`AgentId` 不是分组键，因此这里逐个会话
    /// 扫一遍它的记录表。当前进程里同时活跃的会话是几十量级，扫一遍比再维护一张可能失同步的
    /// 反向索引更划算；如果将来会话数上到万级，再补 `AgentId → SessionId` 的索引，而不要
    /// 让调用方自己遍历。
    ///
    /// 子代理标识全局唯一（派发层用 UUID 铸造），所以不同会话下不会各有一份同名记录。
    ///
    /// **这个入口不校验父会话**：它只服务“这次运行还活着、调用方就是收场方”的收场类入口
    /// （见 [`crate::subagent::result`] 模块文档“哪些入口读盘、哪些只读内存”）。按父会话定位的
    /// 读取与状态变更一律用 [`DispatchGate::record_in`] / [`DispatchGate::update_record_in`]：
    /// 全局扫描会命中别的父会话下的记录，把一次越界查询变成跨会话泄露。
    ///
    /// 只需要读几个字段时改用 `DispatchGate::with_record`：本方法会克隆整份记录（含派发计划
    /// 与定义快照），只为读一个状态不值得。
    pub fn record(&self, agent_id: &AgentId) -> Option<DispatchRecord> {
        self.with_record(agent_id, Clone::clone)
    }

    /// 在**同一个读锁**内读取一条记录，把回调的返回值带回；记录不存在时返回 `None`。
    ///
    /// 与 [`DispatchGate::record`] 的区别只有一个：不克隆记录。候选筛选、结果投影这类“读几个
    /// 字段就够”的路径用它，避免为了一个 `status` 复制整份派发计划与定义快照。回调拿不到锁，
    /// 也不能把它带出函数。
    pub(crate) fn with_record<F, R>(&self, agent_id: &AgentId, inspect: F) -> Option<R>
    where
        F: FnOnce(&DispatchRecord) -> R,
    {
        let sessions = read(&self.counters.sessions);
        for state in sessions.values() {
            if let Some(record) = state.records.get(agent_id) {
                return Some(inspect(record));
            }
        }
        None
    }

    /// 在**同一个写锁**内读改写一条记录；记录不存在时返回 `None`，否则带回回调的返回值。
    ///
    /// 结果层与恢复层都要“先看当前状态、再决定写什么”。分两次取锁会留下覆盖窗口：两次终态
    /// 通知同时到达时，后写者会盖掉先写者，于是“首终态生效”只在顺序调用下成立。把判断与
    /// 写入放进同一个写锁后，首终态与续命后的新终态都成为原子事实。
    ///
    /// 回调只拿到记录本身，拿不到锁，因此不可能把守卫带出函数。
    pub(crate) fn update_record<F, R>(&self, agent_id: &AgentId, update: F) -> Option<R>
    where
        F: FnOnce(&mut DispatchRecord) -> R,
    {
        let mut sessions = write(&self.counters.sessions);
        for state in sessions.values_mut() {
            if let Some(record) = state.records.get_mut(agent_id) {
                return Some(update(record));
            }
        }
        None
    }

    /// 按父会话与子代理标识查记录：只在该父会话的分组里找。
    ///
    /// 与 [`DispatchGate::record`] 的区别是**不跨父会话**：同一标识挂在别的父会话下的记录不属于
    /// 这次查询。结果层与恢复层的按父会话入口用它——在那里父会话同时是查询范围与归属，越界的
    /// 读取必须回答“没有这条记录”，而不是把别的会话的记录交出去。
    pub(crate) fn record_in(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
    ) -> Option<DispatchRecord> {
        self.with_record_in(parent_session, agent_id, Clone::clone)
    }

    /// 在**同一个读锁**内按父会话读取一条记录；不存在时返回 `None`。
    ///
    /// 语义同 [`DispatchGate::with_record`]，只是不跨父会话。
    pub(crate) fn with_record_in<F, R>(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
        inspect: F,
    ) -> Option<R>
    where
        F: FnOnce(&DispatchRecord) -> R,
    {
        let sessions = read(&self.counters.sessions);
        sessions
            .get(parent_session)?
            .records
            .get(agent_id)
            .map(inspect)
    }

    /// 在**同一个写锁**内按父会话读改写一条记录；不存在时返回 `None`。
    ///
    /// 语义同 [`DispatchGate::update_record`]，只是不跨父会话：父会话对不上时不会改到别的会话
    /// 下的同名记录。
    pub(crate) fn update_record_in<F, R>(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
        update: F,
    ) -> Option<R>
    where
        F: FnOnce(&mut DispatchRecord) -> R,
    {
        let mut sessions = write(&self.counters.sessions);
        sessions
            .get_mut(parent_session)?
            .records
            .get_mut(agent_id)
            .map(update)
    }

    /// 删除**该父会话下**的一条派发记录及其深度登记；记录不存在返回 `None`。
    ///
    /// 只由结果层在“终态已经落盘、记录可以从内存消失”时调用。父会话条目在**没有在跑的子代理、
    /// 也没有其它记录**时一并删除，避免“不常驻内存”只做了一半：只删记录、留下一个空的
    /// `ParentSessionState`。在跑的子代理不会走到这里，因此不会误删仍被门控占用的条目。
    ///
    /// 只删父会话对得上的那一条：同一标识在别的父会话下的记录是另一份事实，不在本次删除范围。
    ///
    /// 返回被删掉的记录副本，调用方据此拿到终态与父会话标识。
    pub(crate) fn remove_record_in(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
    ) -> Option<DispatchRecord> {
        let removed = {
            let mut sessions = write(&self.counters.sessions);
            let removed = sessions
                .get_mut(parent_session)
                .and_then(|state| state.records.remove(agent_id));
            let empty = sessions
                .get(parent_session)
                .is_some_and(|state| state.running == 0 && state.records.is_empty());
            if empty {
                sessions.remove(parent_session);
            }
            removed
        };
        if removed.is_some() {
            write(&self.counters.depths).remove(agent_id);
        }
        removed
    }

    /// 把一条派发记录与它的深度登记迁到新的子代理标识上。
    ///
    /// 继承型 fork 先由派发层铸造计划标识，分叉之后才知道真正的子会话标识；契约要求派发记录的
    /// 键与深度登记都取**子会话标识**，因此在分叉与父链接校验之后、任何按标识定位记录的步骤
    /// 之前调用本方法。记录本身（父会话分组、计划字段、时间戳）原样保留，只改键与
    /// [`DispatchPlan::agent_id`](crate::subagent::types::DispatchPlan::agent_id)。
    ///
    /// 返回 `false` 表示旧标识没有登记（直接的执行层调用不走协调器的登记步骤）：调用方不必
    /// 把它当成失败，台账里本来就没有可迁移的对象。`from == to` 时什么也不做并返回 `true`。
    ///
    /// 两把锁分开取：记录与深度各自独立，顺序固定为“先记录、后深度”，与其它路径的取锁顺序
    /// 一致（都不嵌套持有）。
    pub fn rekey_record(&self, from: &AgentId, to: AgentId) -> bool {
        if *from == to {
            return true;
        }
        let moved = {
            let mut sessions = write(&self.counters.sessions);
            let mut moved = false;
            for state in sessions.values_mut() {
                if let Some(mut record) = state.records.remove(from) {
                    record.plan.agent_id = to.clone();
                    state.records.insert(to.clone(), record);
                    moved = true;
                    break;
                }
            }
            moved
        };
        if moved {
            let mut depths = write(&self.counters.depths);
            if let Some(depth) = depths.remove(from) {
                depths.insert(to, depth);
            }
        }
        moved
    }

    /// 深度校验；超限即拒绝，不碰任何计数。
    fn check_depth(&self, depth: u32) -> Result<(), AgentCoordinationError> {
        let limit = self.counters.limits.max_nested_depth;
        if depth > limit {
            return Err(AgentCoordinationError::NestedDepthExceeded { depth, limit });
        }
        Ok(())
    }

    /// 并发校验成功即占位；满额时拒绝且不改变计数。
    ///
    /// 先判满、再取条目：满额分支因此**不会**为这个父会话新建一个空的会话状态（"拒绝不留痕迹"
    /// 里的"记录不建"就是这条顺序保证的）。
    fn take_slot(&self, parent_session: &SessionId) -> Result<GateSlot, AgentCoordinationError> {
        let limit = self.counters.limits.max_running_subagents_per_session;
        let mut sessions = write(&self.counters.sessions);
        // 只读探测：满额时直接返回，`entry` 的插入留到下面确认可以占位之后。
        if let Some(state) = sessions.get(parent_session)
            && state.running >= limit
        {
            return Err(AgentCoordinationError::ConcurrencyExceeded {
                running: state.running,
                limit,
            });
        }
        let state = sessions.entry(parent_session.clone()).or_default();
        state.running += 1;
        Ok(GateSlot {
            counters: Arc::clone(&self.counters),
            parent_session: parent_session.clone(),
            released: false,
        })
    }
}

/// 已占用的槽位；[`GateSlot::release`] 或 `Drop` 都会归还一次（幂等）。
///
/// 槽位拥有 `Arc`，因此不借用门控，可以跨函数、跨 `await` 传递；这也意味着忘记释放不会
/// 在编译期报错，只是把并发名额耗到上限。
#[must_use = "a reserved slot returns its concurrency budget when dropped"]
pub struct GateSlot {
    /// 共享计数容器。
    counters: Arc<Counters>,
    /// 本次占位所属的父会话。
    parent_session: SessionId,
    /// 是否已经归还；保证 `release` 与 `Drop` 合计只减一次。
    released: bool,
}

impl GateSlot {
    /// 归还槽位。
    ///
    /// 消耗 `self`，随后 `Drop` 仍会运行一次：`released` 让那次什么也不做。正常路径用它
    /// 表达「这一派发已经结束」，提前返回的路径交给 `Drop` 兜底。
    pub fn release(mut self) {
        self.release_once();
    }

    /// 幂等的归还实现；重复调用不改变计数。
    fn release_once(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let mut sessions = write(&self.counters.sessions);
        if let Some(state) = sessions.get_mut(&self.parent_session) {
            // 计数只会因为归还而减少，`saturating_sub` 只是把「条目被换成更小的数」这类
            // 内部不一致挡在回绕之外，正常路径永远减得到 0。
            state.running = state.running.saturating_sub(1);
        }
    }
}

impl Drop for GateSlot {
    /// 兜底归还：没有显式调用 [`GateSlot::release`] 的路径也把名额还回去。
    fn drop(&mut self) {
        self.release_once();
    }
}

impl std::fmt::Debug for GateSlot {
    /// 只打印归属与是否已归还：整个计数器不适合出现在断言消息或日志里。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GateSlot")
            .field("parent_session", &self.parent_session)
            .field("released", &self.released)
            .finish_non_exhaustive()
    }
}

/// 单个父会话状态的只读视图。
///
/// 每次访问都取一次读锁后立即释放，视野内不出现锁守卫；视图自己持有父会话标识，因此
/// 签名里的借用只来自门控句柄（[`DispatchGate::session_state`]）。
pub struct ParentSessionView<'a> {
    /// 门控的父会话表；视图只借不拥有。
    sessions: &'a RwLock<HashMap<SessionId, ParentSessionState>>,
    /// 视图聚焦的父会话。
    parent_session: SessionId,
}

impl ParentSessionView<'_> {
    /// 该父会话当前运行中的子代理数。
    pub fn running(&self) -> u32 {
        match read(self.sessions).get(&self.parent_session) {
            Some(state) => state.running,
            None => 0,
        }
    }

    /// 该父会话名下所有派发记录的副本，按子代理标识排序。
    ///
    /// 返回副本而不是引用：记录表在写锁之后才能安全借用，把守卫交给调用方等于把
    /// 「持锁跨 `await`」的风险一起交出去。代价是复制整段派发历史——记录随会话累计而不是随
    /// 并发峰值，所以成本按这个会话派发过多少子代理算，不按当前并发数算。
    pub fn records(&self) -> BTreeMap<AgentId, DispatchRecord> {
        match read(self.sessions).get(&self.parent_session) {
            Some(state) => state.records.clone(),
            None => BTreeMap::new(),
        }
    }
}

/// 取读锁；中毒后沿用内部数据，理由见模块文档。
fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 取写锁；中毒后沿用内部数据，理由见模块文档。
fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/dispatch/gate/tests.rs"]
mod tests;
