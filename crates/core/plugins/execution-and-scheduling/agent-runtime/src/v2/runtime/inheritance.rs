//! 进程内的继承索引：记录代理的父链接与显示名，按需自根向下建树。
//!
//! 与 `DispatchGate` 同口径：只活在进程内，不持久化、不跨代次恢复；插件代次退出时
//! 随 `AgentRuntimeController` 一起整体释放。索引不做裁剪——代理标识在进程内唯一，
//! 重启后整棵树本来就从空开始，因此「重启后为空」不是再补一道强制闸的理由。

use super::*;
use core_contracts::AgentId as ContractAgentId;
use std::collections::{HashMap, HashSet};

/// `AgentRuntimeController` 持有的继承索引句柄；实例与受理点共享同一份台账。
pub(super) type InheritanceIndexHandle = Arc<Mutex<InheritanceIndex>>;

/// 代理标识到父链接与显示名的进程内台账。
#[derive(Default)]
pub(super) struct InheritanceIndex {
    /// 父指针；`None` 表示登记时未声明父代理（该代理本身就是根）。
    parents: HashMap<ContractAgentId, Option<ContractAgentId>>,
    /// 显示名；树结构不携带名字，保留在这里供诊断与将来的策略读取。
    names: HashMap<ContractAgentId, String>,
}

impl InheritanceIndex {
    /// 登记一次受理：`parent_agent_id` 来自受理请求的 `AgentOptions`。
    ///
    /// 同一代理重复受理时用最新声明覆盖；准入合并保证父链接不会被后续输入改写。
    pub(super) fn record(
        &mut self,
        agent_id: AgentId,
        parent_agent_id: Option<AgentId>,
        display_name: impl Into<String>,
    ) {
        let agent_id = contract_agent_id(&agent_id);
        let parent_agent_id = parent_agent_id.as_ref().map(contract_agent_id);
        self.names.insert(agent_id.clone(), display_name.into());
        self.parents.insert(agent_id, parent_agent_id);
    }

    /// 为指定代理构造继承树；代理从未登记时返回 `None`。
    ///
    /// 先从目标节点沿父指针走到根（父节点未登记时目标节点即根），再自根向下展开
    /// 索引里所有可达的已登记节点，并把目标节点标成唯一 `is_current`。循环父链接
    /// 用已访问集合截断，保证建树必然终止。
    ///
    /// 复杂度：一次 O(n) 扫描把父指针投影成子邻接表，建树只沿邻接表下行；兄弟节点
    /// 按标识排序后总代价 O(n log n)。不再在每个节点重扫整表，因此与进程年龄相关的
    /// 二次代价消失。
    pub(super) fn tree_for(&self, agent_id: &AgentId) -> Option<InheritanceTree> {
        let agent_id = contract_agent_id(agent_id);
        if !self.parents.contains_key(&agent_id) {
            return None;
        }
        let mut children_by_parent: HashMap<&ContractAgentId, Vec<&ContractAgentId>> =
            HashMap::new();
        for (child, parent) in &self.parents {
            if let Some(parent) = parent {
                children_by_parent.entry(parent).or_default().push(child);
            }
        }
        for children in children_by_parent.values_mut() {
            children.sort();
        }
        let root = self.root_of(&agent_id);
        Some(self.build(
            &root,
            &agent_id,
            &children_by_parent,
            &mut HashSet::new(),
        ))
    }

    /// 读取登记过的显示名；树结构不携带名字。
    ///
    /// 显示名按设计要求登记，本任务没有消费者；保留读取入口供诊断与后续策略使用。
    #[allow(dead_code)]
    pub(super) fn display_name(&self, agent_id: &AgentId) -> Option<&str> {
        self.names
            .get(&contract_agent_id(agent_id))
            .map(String::as_str)
    }

    /// 沿父指针向上到根；父节点未登记或链接成环时停在当前节点。
    fn root_of(&self, agent_id: &ContractAgentId) -> ContractAgentId {
        let mut root = agent_id.clone();
        let mut visited = HashSet::from([root.clone()]);
        while let Some(Some(parent)) = self.parents.get(&root) {
            if !self.parents.contains_key(parent) || !visited.insert(parent.clone()) {
                break;
            }
            root = parent.clone();
        }
        root
    }

    /// 自根向下展开一个节点：顺着子邻接表下行，已访问的节点不再重复展开，
    /// 避免环状父链接无限递归。
    fn build(
        &self,
        agent_id: &ContractAgentId,
        current: &ContractAgentId,
        children_by_parent: &HashMap<&ContractAgentId, Vec<&ContractAgentId>>,
        visited: &mut HashSet<ContractAgentId>,
    ) -> InheritanceTree {
        visited.insert(agent_id.clone());
        let children = children_by_parent
            .get(agent_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut built = Vec::with_capacity(children.len());
        for child in children {
            if visited.contains(*child) {
                continue;
            }
            built.push(self.build(*child, current, children_by_parent, visited));
        }
        InheritanceTree {
            agent_id: core_contracts::AgentId::from(agent_id.as_str()),
            children: built,
            is_current: agent_id == current,
        }
    }
}

fn contract_agent_id(agent_id: &AgentId) -> ContractAgentId {
    ContractAgentId::new(agent_id.as_str().to_owned())
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/runtime/inheritance.rs"]
mod tests;
