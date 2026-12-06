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
    /// 所属会话；就是用于查找的 sessionId。
    pub session_id: String,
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

/// 带版本检查的切换条件。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeSelectionGuard {
    /// 调用方上次看到的版本号；记录的当前版本与它不同时拒绝切换。
    pub expected_revision: u64,
    /// 这条切换命令的唯一标识；同一标识重复提交时返回第一次切换后的状态。
    pub command_key: String,
}

/// 一次切换会话权限模式的命令。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeSelection {
    /// 目标会话的 ID。
    pub session_id: String,
    /// 目标模式 ID。
    pub mode: String,
    /// 版本检查；为 None 时直接切换。
    pub guard: Option<ModeSelectionGuard>,
}

impl ModeSelection {
    /// 直接切换：有记录就切换，没有记录就以目标模式建立记录。
    pub fn new(session_id: impl Into<String>, mode: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            mode: mode.into(),
            guard: None,
        }
    }

    /// 带版本检查的切换：记录必须已经存在且版本一致，同一命令重复提交返回第一次的结果。
    pub fn guarded(
        session_id: impl Into<String>,
        mode: impl Into<String>,
        expected_revision: u64,
        command_key: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            mode: mode.into(),
            guard: Some(ModeSelectionGuard {
                expected_revision,
                command_key: command_key.into(),
            }),
        }
    }
}

/// 会话权限模式的内存管理接口（Rust trait），实现是权限插件中的 SessionPermissionMode。
/// 记录只按 sessionId 区分：一个会话只有一个权限模式，与发起调用的主体无关。
/// 所有操作只修改内存，不读写配置文件；模式切换后会同步写入会话元数据。
pub trait ManageSessionPermissionMode: Send + Sync {
    /// 按 sessionId 查询会话权限状态；没有记录时读取已保存的模式，没有保存值时使用默认模式，并建立记录。
    fn get_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot>;

    /// 按 `ModeSelection` 切换会话权限模式，返回切换后的完整状态。
    fn set_session_permission_mode(
        &self,
        command: ModeSelection,
    ) -> PermissionFuture<'_, SessionSnapshot>;

    /// 按 sessionId 退出 plan 并恢复进入前的模式；没有记录时使用 default。
    fn restore_session_permission_mode(
        &self,
        session_id: String,
    ) -> PermissionFuture<'_, SessionSnapshot>;

    /// 会话结束时删除该会话的全部权限记录；没有记录时也返回成功。
    fn remove_session_permission_modes(&self, session_id: String) -> PermissionFuture<'_, ()>;
}
