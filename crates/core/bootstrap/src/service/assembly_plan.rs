//! 把宿主条目合并进默认装配计划，并计算挂载顺序。
//!
//! 三个锚点只标记既有启动阶段的边界，不代表新的插件：
//!
//! - `bootstrap.core_services`：默认装配之前已经就绪的核心服务，发布 `bootstrap.core`。
//! - `bootstrap.default_plugins`：默认运行插件、声明式 Hooks 与设备凭据，依赖
//!   `bootstrap.core` 并发布 `bootstrap.default`。
//! - `bootstrap.edge`：`EdgeService`，依赖 `bootstrap.default`。
//!
//! 追加条目按注册顺序插在 `bootstrap.default_plugins` 之前。稳定拓扑排序因此把
//! 仅依赖 `bootstrap.core` 的条目排在默认装配之前，把依赖 `bootstrap.default`
//! 的条目排在默认装配之后、边缘服务之前。替换条目同样依赖 `bootstrap.default`，
//! 但先于其余宿主条目进入计划，因此紧随默认装配执行，后置钩子看到的是替代实现。

use core_assembly::{AssemblyPlan, Batch, PlanEntry, PlanError};
use core_contracts::PluginId;
use std::collections::HashMap;

use super::host_assembly::{HostMount, HostMountEntry};

/// 默认装配之前已完成的核心服务阶段。
pub(super) const CORE_SERVICES_ID: &str = "bootstrap.core_services";
/// 默认运行插件、声明式 Hooks 与设备凭据。
pub(super) const DEFAULT_PLUGINS_ID: &str = "bootstrap.default_plugins";
/// 边缘服务阶段。
pub(super) const EDGE_ID: &str = "bootstrap.edge";
/// 核心服务阶段发布的服务名。
pub(super) const CORE_SERVICE: &str = "bootstrap.core";
/// 默认装配阶段发布的服务名。
pub(super) const DEFAULT_SERVICE: &str = "bootstrap.default";

/// 排序后的一个计划条目；锚点与宿主条目共用同一执行循环。
pub(super) struct ScheduledEntry {
    pub(super) plugin_id: PluginId,
    pub(super) mount: Option<Box<dyn HostMount>>,
    /// 替换条目要卸载的默认插件 ID。
    pub(super) replacement: Option<PluginId>,
}

/// Remove the selected host factory so it runs at the corresponding default slot.
pub(super) fn take_replacement(
    schedule: &mut Vec<ScheduledEntry>,
    slot: &str,
) -> Option<Box<dyn HostMount>> {
    let index = schedule.iter().position(|entry| {
        entry
            .replacement
            .as_ref()
            .is_some_and(|id| id.as_str() == slot)
    })?;
    schedule.remove(index).mount
}

fn core_services_entry() -> PlanEntry {
    PlanEntry::new(CORE_SERVICES_ID, Batch::Infrastructure).provides(CORE_SERVICE)
}

fn default_plugins_entry() -> PlanEntry {
    PlanEntry::new(DEFAULT_PLUGINS_ID, Batch::Domain)
        .requires(CORE_SERVICE)
        .provides(DEFAULT_SERVICE)
}

fn edge_entry() -> PlanEntry {
    PlanEntry::new(EDGE_ID, Batch::Orchestration).requires(DEFAULT_SERVICE)
}

/// 该 ID 是否属于默认装配计划；服务阶段才挂载的条目也包含在内。
pub(super) fn is_default_plugin(plugin_id: &PluginId) -> bool {
    super::default_plan::plan()
        .entries()
        .iter()
        .any(|entry| &entry.plugin_id == plugin_id)
}

/// A host plan rejected before any instance resource is acquired.
#[derive(Debug, thiserror::Error)]
pub enum AssemblyPlanError {
    #[error(transparent)]
    Invalid(#[from] PlanError),
    #[error("cannot replace plugin `{0}`: no mounted plugin has that ID in the default plan")]
    UnknownReplacement(PluginId),
}

/// 合并锚点与宿主条目，返回校验并排序后的执行顺序。
pub(super) fn schedule(
    host_entries: Vec<HostMountEntry>,
) -> Result<Vec<ScheduledEntry>, AssemblyPlanError> {
    let mut plan = AssemblyPlan::default();
    plan.push(core_services_entry());

    let mut replacements = Vec::new();
    let mut additions = Vec::new();
    for entry in host_entries {
        if entry.replacement.is_some() {
            replacements.push(entry);
        } else {
            additions.push(entry);
        }
    }

    // 同一默认 ID 只能替换一次；替换目标也不能与宿主追加条目重名。
    let mut replaced: HashMap<&PluginId, usize> = HashMap::new();
    for (index, entry) in replacements.iter().enumerate() {
        let default_id = entry.replacement.as_ref().expect("replacement entry");
        if !is_default_plugin(default_id) {
            return Err(AssemblyPlanError::UnknownReplacement(default_id.clone()));
        }
        if let Some(first_index) = replaced.insert(default_id, index) {
            return Err(PlanError::DuplicatePluginId {
                plugin_id: default_id.clone(),
                first_index,
                second_index: index,
            }
            .into());
        }
        if let Some((second_index, _)) = additions
            .iter()
            .enumerate()
            .find(|(_, addition)| addition.entry.plugin_id == *default_id)
        {
            return Err(PlanError::DuplicatePluginId {
                plugin_id: default_id.clone(),
                first_index: index,
                second_index,
            }
            .into());
        }
    }

    // 替换条目先进入计划：与后置钩子同属 bootstrap.default 层级时，
    // 稳定拓扑排序会让替换先执行，避免后置钩子读到被替换前的服务。
    let mut mounts = HashMap::with_capacity(replacements.len() + additions.len());
    for entry in replacements.into_iter().chain(additions) {
        if entry.replacement.is_none() && is_default_plugin(&entry.entry.plugin_id) {
            let defaults = super::default_plan::plan();
            let first_index = defaults
                .entries()
                .iter()
                .position(|default| default.plugin_id == entry.entry.plugin_id)
                .expect("known default ID");
            return Err(PlanError::DuplicatePluginId {
                plugin_id: entry.entry.plugin_id,
                first_index,
                second_index: defaults.entries().len() + plan.entries().len(),
            }
            .into());
        }
        // 自动生成的条目 ID 与显式 ID 冲突时，在合并进计划前报错。
        if let Some(first_index) = plan
            .entries()
            .iter()
            .position(|existing| existing.plugin_id == entry.entry.plugin_id)
        {
            return Err(PlanError::DuplicatePluginId {
                plugin_id: entry.entry.plugin_id,
                first_index,
                second_index: plan.entries().len(),
            }
            .into());
        }
        let plugin_id = entry.entry.plugin_id.clone();
        let replacement = entry.replacement;
        plan.push(entry.entry);
        mounts.insert(plugin_id, (entry.mount, replacement));
    }

    plan.push(default_plugins_entry());
    plan.push(edge_entry());

    plan.validate()?;
    let ordered = plan.order()?;
    Ok(ordered
        .into_iter()
        .map(|plugin_id| {
            let (mount, replacement) = mounts
                .remove(&plugin_id)
                .map(|(mount, replacement)| (Some(mount), replacement))
                .unwrap_or_default();
            ScheduledEntry {
                plugin_id,
                mount,
                replacement,
            }
        })
        .collect())
}
