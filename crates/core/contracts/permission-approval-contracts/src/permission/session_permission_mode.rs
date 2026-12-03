use super::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// 会话当前绑定的权限模式，以及该模式私有状态的数据格式。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModeBinding {
    /// 当前选择的权限模式 ID。
    pub mode_id: String,
    /// 已保存的模式状态格式，用于检查当前实现能否读取这些状态。
    pub state_schema: String,
}

/// 会话路径信息：权限插件向会话模块查询后得到的缓存。
/// 不提供设置方法；缓存不存在或会话模块通知变化时重新查询。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionPaths {
    /// 会话的工作目录。
    pub working_directory: Option<PathBuf>,
    /// 会话的原始工作目录。
    pub original_working_directory: Option<PathBuf>,
}

/// 某个会话的权限状态快照：模式绑定、权限数据版本、模式私有状态和会话路径。
/// 这份结构只保存权限模块需要的数据。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// 所属主体、工作区和会话；scope.session 就是用于查找的 sessionId。
    pub scope: EvaluationScope,
    /// 权限状态的业务版本，用于发现并发切换模式的冲突。
    pub revision: u64,
    /// 当前权限模式的绑定信息。
    pub binding: ModeBinding,
    /// 当前模式自己维护的业务状态。
    pub state: Value,
    /// 进入 plan 之前使用的模式；没有记录时为 None。
    pub pre_plan_mode: Option<ModeBinding>,
    /// 向会话模块查询后缓存的会话路径。
    pub session_paths: SessionPaths,
}

/// Stable receipt for a versioned selection command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeSelectionReceipt {
    /// Accepted command.
    pub command_key: String,
    /// Resulting version.
    pub revision: u64,
    /// Accepted target.
    pub mode_id: String,
}

/// 会话权限模式的内存管理接口（Rust trait），实现是权限插件中的 SessionPermissionMode。
/// 记录按可信 scope 隔离，其中 scope.session 就是 sessionId。所有操作只修改内存，不读写配置文件。
pub trait ManageSessionPermissionMode: Send + Sync {
    /// 新增或修改会话权限状态，并返回提交后的完整状态。
    /// 传入 Some(模式 ID) 时以它为目标：没有记录就直接建立，有记录就切换过去。
    /// 传入 None 时：有记录则原样返回；没有记录则读取配置里的默认模式建立记录，未配置或读取失败时使用 default。
    fn set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        mode: Option<String>,
    ) -> PermissionFuture<'_, SessionSnapshot>;
    /// 查询会话权限状态；没有记录时按未传模式的规则建立记录。
    fn get_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot>;
    /// 退出 plan 并恢复进入前的模式；没有记录时使用 default。
    fn restore_session_permission_mode(
        &self,
        scope: EvaluationScope,
    ) -> PermissionFuture<'_, SessionSnapshot>;
    /// 清理该会话在权限模块中的状态；没有记录时也返回成功。
    fn remove_session_permission_mode(&self, scope: EvaluationScope) -> PermissionFuture<'_, ()>;
    /// 检查权限状态版本后切换模式，并保存可重放的命令回执。要求记录已经存在。
    fn compare_and_set_session_permission_mode(
        &self,
        scope: EvaluationScope,
        expected_revision: u64,
        mode: String,
        command_key: String,
    ) -> PermissionFuture<'_, ModeSelectionReceipt>;

    /// SDK 接口 query_session_permission_mode：只按会话 ID 查询当前生效的权限模式。
    /// 默认实现用会话 ID 建立一个范围再查询；实现方可以覆盖它，以便找到调用方已经建立的会话记录。
    fn query_session_permission_mode(&self, session_id: &str) -> PermissionFuture<'_, String> {
        // 先复制会话 ID，异步块不借用入参。
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let scope = EvaluationScope {
                subject: "*".into(),
                workspace: None,
                session: session_id.to_owned(),
            };
            Ok(self
                .get_session_permission_mode(scope)
                .await?
                .binding
                .mode_id)
        })
    }
    /// SDK 接口 switch_session_permission_mode：按会话 ID 切换权限模式，返回实际生效的模式。
    /// 门控不通过时返回原来的模式，不返回错误。
    fn switch_session_permission_mode<'a>(
        &'a self,
        session_id: &'a str,
        new_mode: &'a str,
    ) -> PermissionFuture<'a, String> {
        Box::pin(async move {
            let scope = EvaluationScope {
                subject: "*".into(),
                workspace: None,
                session: session_id.to_owned(),
            };
            match self
                .set_session_permission_mode(scope.clone(), Some(new_mode.to_owned()))
                .await
            {
                Ok(snapshot) => Ok(snapshot.binding.mode_id),
                Err(PermissionError::ModeUnavailable(_)) => Ok(self
                    .get_session_permission_mode(scope)
                    .await?
                    .binding
                    .mode_id),
                Err(error) => Err(error),
            }
        })
    }
}
