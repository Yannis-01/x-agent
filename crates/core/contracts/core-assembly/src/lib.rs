//! 装配计划的数据层：计划条目、校验与挂载顺序计算。
//!
//! 本 crate 只描述“装配什么、谁依赖谁”，不依赖 Cordis，也不包含插件工厂或
//! 业务逻辑。宿主在挂载前构造 [`AssemblyPlan`]，先 [`AssemblyPlan::validate`]，
//! 再按 [`AssemblyPlan::order`] 的结果挂载，保证提供方先于消费方。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use core_contracts::PluginId;

/// 计划条目的装配分组。批次只用于组织与审阅，不替代 `provides`/`requires` 的顺序规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Batch {
    /// 批次 A：基础设施。
    Infrastructure,
    /// 批次 B：领域能力。
    Domain,
    /// 批次 C：编排与接入。
    Orchestration,
}

/// 装配计划中的一个插件位置。
#[derive(Debug, Clone)]
pub struct PlanEntry {
    /// 逻辑插件 ID，在一个产品内唯一。
    pub plugin_id: PluginId,
    /// 该插件发布的服务名。
    pub provides: Vec<String>,
    /// 该插件必需依赖的服务名。
    pub requires: Vec<String>,
    /// 该插件可选依赖的服务名。计划里没有提供方时不构成错误；
    /// 有提供方时提供方仍排在它之前，避免依赖晚发布导致重启。
    pub optional: Vec<String>,
    /// 装配分组。
    pub batch: Batch,
}

impl PlanEntry {
    /// 创建一个不发布也不依赖任何服务的计划条目。
    pub fn new(plugin_id: impl Into<PluginId>, batch: Batch) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            provides: Vec::new(),
            requires: Vec::new(),
            optional: Vec::new(),
            batch,
        }
    }

    /// 追加一个发布的服务名，返回自身以便链式调用。
    pub fn provides(mut self, service: impl Into<String>) -> Self {
        self.provides.push(service.into());
        self
    }

    /// 追加一个必需依赖的服务名，返回自身以便链式调用。
    pub fn requires(mut self, service: impl Into<String>) -> Self {
        self.requires.push(service.into());
        self
    }

    /// 追加一个可选依赖的服务名，返回自身以便链式调用。
    pub fn optional(mut self, service: impl Into<String>) -> Self {
        self.optional.push(service.into());
        self
    }
}

/// 一份可校验、可排序的装配计划。
#[derive(Debug, Clone, Default)]
pub struct AssemblyPlan {
    entries: Vec<PlanEntry>,
}

impl AssemblyPlan {
    /// 追加一个计划条目。
    pub fn push(&mut self, entry: PlanEntry) {
        self.entries.push(entry);
    }

    /// 按输入顺序返回全部计划条目。
    pub fn entries(&self) -> &[PlanEntry] {
        &self.entries
    }

    /// 消费计划并返回全部条目。
    pub fn into_entries(self) -> Vec<PlanEntry> {
        self.entries
    }

    /// 校验插件 ID 非空且唯一，并确认每个必需依赖都有提供方。
    pub fn validate(&self) -> Result<(), PlanError> {
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.plugin_id.is_empty() {
                return Err(PlanError::EmptyPluginId { index });
            }
        }

        let mut seen: HashMap<&str, usize> = HashMap::with_capacity(self.entries.len());
        for (index, entry) in self.entries.iter().enumerate() {
            let plugin_id = entry.plugin_id.as_str();
            match seen.get(plugin_id) {
                Some(&first_index) => {
                    return Err(PlanError::DuplicatePluginId {
                        plugin_id: entry.plugin_id.clone(),
                        first_index,
                        second_index: index,
                    });
                }
                None => {
                    seen.insert(plugin_id, index);
                }
            }
        }

        let provided: HashSet<&str> = self
            .entries
            .iter()
            .flat_map(|entry| entry.provides.iter().map(String::as_str))
            .collect();
        for entry in &self.entries {
            for service in &entry.requires {
                if !provided.contains(service.as_str()) {
                    return Err(PlanError::MissingProvider {
                        plugin_id: entry.plugin_id.clone(),
                        service: service.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    /// 计算挂载顺序：提供方先于消费方，并在满足依赖的前提下保持输入顺序。
    ///
    /// 每当多个条目同时就绪时，先取输入顺序靠前的条目。输入顺序本身已经满足
    /// 全部依赖时，结果与输入顺序完全一致。
    pub fn order(&self) -> Result<Vec<PluginId>, PlanError> {
        self.validate()?;

        let entry_count = self.entries.len();
        let mut providers: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            for service in &entry.provides {
                providers.entry(service.as_str()).or_default().push(index);
            }
        }

        // dependencies[consumer] 列出它依赖的全部提供方。可选依赖只在计划内
        // 存在提供方时才形成边。插件自己也是某服务的提供方时不生成自环，
        // 避免把“自给自足”误报成依赖成环。
        let mut dependencies: Vec<Vec<usize>> = vec![Vec::new(); entry_count];
        let mut indegrees = vec![0usize; entry_count];
        for (index, entry) in self.entries.iter().enumerate() {
            let mut required: HashSet<&str> = HashSet::new();
            for service in entry.requires.iter().chain(&entry.optional) {
                if !required.insert(service.as_str()) {
                    continue;
                }
                if let Some(sources) = providers.get(service.as_str()) {
                    for &source in sources {
                        if source != index && !dependencies[index].contains(&source) {
                            dependencies[index].push(source);
                            indegrees[index] += 1;
                        }
                    }
                }
            }
        }

        if let Some(cycle) = find_cycle(&dependencies) {
            return Err(PlanError::DependencyCycle {
                plugin_ids: cycle
                    .into_iter()
                    .map(|index| self.entries[index].plugin_id.clone())
                    .collect(),
            });
        }

        let mut consumers: Vec<Vec<usize>> = vec![Vec::new(); entry_count];
        for (consumer, sources) in dependencies.iter().enumerate() {
            for &source in sources {
                consumers[source].push(consumer);
            }
        }

        // Kahn 算法的稳定形式：就绪集合按输入下标有序，每轮取下标最小的条目。
        let mut ready: BTreeSet<usize> = (0..entry_count)
            .filter(|&index| indegrees[index] == 0)
            .collect();
        let mut indices = Vec::with_capacity(entry_count);
        while let Some(&index) = ready.iter().next() {
            ready.remove(&index);
            indices.push(index);
            for &consumer in &consumers[index] {
                indegrees[consumer] -= 1;
                if indegrees[consumer] == 0 {
                    ready.insert(consumer);
                }
            }
        }

        Ok(indices
            .into_iter()
            .map(|index| self.entries[index].plugin_id.clone())
            .collect())
    }
}

/// 装配计划校验或排序失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// 指定位置上的条目使用了空的插件 ID。
    EmptyPluginId {
        /// 条目在计划中的下标。
        index: usize,
    },
    /// 同一插件 ID 在计划中出现了多次。
    DuplicatePluginId {
        /// 重复的插件 ID。
        plugin_id: PluginId,
        /// 第一次出现的下标。
        first_index: usize,
        /// 再次出现的下标。
        second_index: usize,
    },
    /// 必需依赖在计划内没有任何提供方。
    MissingProvider {
        /// 声明该依赖的插件 ID。
        plugin_id: PluginId,
        /// 找不到提供方的服务名。
        service: String,
    },
    /// 计划中的必需依赖形成了环。
    DependencyCycle {
        /// 环上的插件 ID，按依赖方向排列。
        plugin_ids: Vec<PluginId>,
    },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPluginId { index } => {
                write!(f, "plan entry at index {index} has an empty plugin ID")
            }
            Self::DuplicatePluginId {
                plugin_id,
                first_index,
                second_index,
            } => write!(
                f,
                "plugin ID `{plugin_id}` is declared at indices {first_index} and {second_index}"
            ),
            Self::MissingProvider { plugin_id, service } => write!(
                f,
                "plugin `{plugin_id}` requires service `{service}`, which no plan entry provides"
            ),
            Self::DependencyCycle { plugin_ids } => {
                f.write_str("assembly plan contains a dependency cycle: ")?;
                for (position, plugin_id) in plugin_ids.iter().enumerate() {
                    if position > 0 {
                        f.write_str(" -> ")?;
                    }
                    write!(f, "`{plugin_id}`")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// 在依赖图中寻找一个环，返回环上的节点下标；无环时返回 `None`。
fn find_cycle(dependencies: &[Vec<usize>]) -> Option<Vec<usize>> {
    const WHITE: u8 = 0;
    const GRAY: u8 = 1;
    const BLACK: u8 = 2;

    let mut colors = vec![WHITE; dependencies.len()];
    let mut path: Vec<usize> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();

    for start in 0..dependencies.len() {
        if colors[start] != WHITE {
            continue;
        }
        colors[start] = GRAY;
        path.push(start);
        stack.push((start, 0));

        while let Some(&(node, next)) = stack.last() {
            if next == dependencies[node].len() {
                colors[node] = BLACK;
                path.pop();
                stack.pop();
                continue;
            }
            stack.last_mut().expect("stack is not empty").1 += 1;
            let dependency = dependencies[node][next];
            match colors[dependency] {
                GRAY => {
                    let position = path
                        .iter()
                        .position(|&visited| visited == dependency)
                        .expect("a gray node is on the current path");
                    return Some(path[position..].to_vec());
                }
                WHITE => {
                    colors[dependency] = GRAY;
                    path.push(dependency);
                    stack.push((dependency, 0));
                }
                _ => {}
            }
        }
    }

    None
}
