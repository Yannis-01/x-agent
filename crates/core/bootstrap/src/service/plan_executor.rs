//! 默认装配声明的分段执行器。
//!
//! 这是把默认装配从命令式挂载迁移为“声明数据 + 挂载动作表”的第一段。当前只
//! 接管 `runtime_plugins::mount_context` 尾部的上下文提示与压缩段：
//! `default_plan.rs` 提供这一段的条目与顺序，调用点提供按插件 ID 索引的动作表，
//! 执行器按声明顺序逐项挂载并确认到达 Active。
//!
//! 后续段落按同样的方式接入：保持 `default_plan.rs` 中的条目声明，在调用点为该段
//! 构造动作表，再把这一段的连续条目交给 [`execute`]。动作表不携带顺序，顺序只来自
//! 声明；随着更多段落迁移，命令式挂载逐步收缩为动作表。
//!
//! 执行器只负责执行与失败回收，不包含具体业务。任一动作失败、插件未到达 Active
//! 或声明缺少动作时，按逆序退役本段已挂载条目并返回原始错误；之前挂载的条目仍由
//! 启动失败路径统一收回。

use super::builtin_runtime::BuiltinRuntime;
use cordis_rs::FiberState;
use core_assembly::PlanEntry;
use core_contracts::PluginId;
use std::{collections::HashMap, future::Future, io, pin::Pin};

type MountFuture<'a> = Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>;

/// 一次挂载动作。动作按插件 ID 登记在表中，调用时才借用运行时。
pub(crate) type MountAction<R> = Box<dyn for<'a> FnOnce(&'a mut R) -> MountFuture<'a> + Send>;

/// 按插件 ID 索引的挂载动作表；表中不包含顺序信息。
pub(crate) type MountActions<R> = HashMap<PluginId, MountAction<R>>;

/// 把闭包包装成 [`MountAction`]。
pub(crate) fn action<R, F>(mount: F) -> MountAction<R>
where
    F: for<'a> FnOnce(&'a mut R) -> MountFuture<'a> + Send + 'static,
{
    Box::new(mount)
}

/// 执行器需要的运行时能力：读取插件稳定状态并退役插件。
pub(crate) trait SegmentRuntime {
    /// 返回插件稳定后的状态；插件不在册时返回 `None`。
    async fn settled_state(&self, id: &PluginId) -> io::Result<Option<FiberState>>;

    /// 退役插件；插件不在册时返回 `false`。
    async fn unmount(&mut self, id: &PluginId) -> io::Result<bool>;
}

impl SegmentRuntime for BuiltinRuntime {
    async fn settled_state(&self, id: &PluginId) -> io::Result<Option<FiberState>> {
        BuiltinRuntime::settled_state(self, id).await
    }

    async fn unmount(&mut self, id: &PluginId) -> io::Result<bool> {
        BuiltinRuntime::unmount(self, id).await
    }
}

/// Select all overrides before invoking any factory in the segment.
pub(super) fn select_actions<R>(
    entries: &[PlanEntry],
    actions: &mut MountActions<R>,
    mut replacement: impl FnMut(&PluginId) -> io::Result<Option<MountAction<R>>>,
) -> io::Result<()> {
    for entry in entries {
        if let Some(action) = replacement(&entry.plugin_id)? {
            actions.insert(entry.plugin_id.clone(), action);
        }
    }
    Ok(())
}

/// 按声明顺序执行一段默认装配。
///
/// `entries` 是声明中的一个连续片段，其顺序就是挂载顺序；`actions` 按插件 ID
/// 索引。执行前先确认每个条目都有动作，随后逐项执行并确认插件到达 Active。
/// 任一失败都按逆序退役本段已挂载条目，再返回原始错误。
pub(crate) async fn execute<R: SegmentRuntime>(
    runtime: &mut R,
    entries: &[PlanEntry],
    actions: &mut MountActions<R>,
) -> io::Result<()> {
    for entry in entries {
        if !actions.contains_key(&entry.plugin_id) {
            return Err(missing_action(&entry.plugin_id));
        }
    }

    let mut mounted = Vec::with_capacity(entries.len());
    for entry in entries {
        let action = actions
            .remove(&entry.plugin_id)
            .expect("every declared entry has an action");
        if let Err(error) = action(runtime).await {
            retire(runtime, &mounted).await;
            return Err(error);
        }
        mounted.push(entry.plugin_id.clone());
        match runtime.settled_state(&entry.plugin_id).await {
            Ok(Some(FiberState::Active)) => {}
            Ok(state) => {
                retire(runtime, &mounted).await;
                return Err(io::Error::other(format!(
                    "planned plugin `{}` did not become active: {state:?}",
                    entry.plugin_id
                )));
            }
            Err(error) => {
                retire(runtime, &mounted).await;
                return Err(error);
            }
        }
    }
    Ok(())
}

fn missing_action(plugin_id: &PluginId) -> io::Error {
    io::Error::other(format!("no mount action for planned plugin `{plugin_id}`"))
}

/// 逆序退役本段已挂载条目。退役失败只记录，不覆盖导致退役的原始错误。
async fn retire<R: SegmentRuntime>(runtime: &mut R, mounted: &[PluginId]) {
    for id in mounted.iter().rev() {
        if let Err(error) = runtime.unmount(id).await {
            tracing::warn!(
                plugin = id.as_str(),
                error_kind = ?error.kind(),
                "planned segment retirement failed"
            );
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/plan_executor/tests.rs"]
mod tests;
