//! 轨道选择契约：由宿主或其他插件决定 task 工具向模型暴露哪一套轨道。
//!
//! task 工具有两条互斥的轨道：持久化的 Task 四件套和内存的 `TodoWrite`。选择在
//! `tool_task_list` 挂载时读取一次。实现方发布 [`TaskTrackSelectorService`]，返回
//! `None` 表示不表态，由 task 工具继续按自己的环境开关决定。

use cordis_plugin_sdk::Service;

/// task 工具向模型暴露的轨道。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskTrack {
    /// 持久化的 `TaskCreate` / `TaskGet` / `TaskList` / `TaskUpdate`。
    Tasks,
    /// 整体替换一个内存清单的 `TodoWrite`。
    TodoWrite,
}

/// 返回模型应使用的轨道；`None` 表示不由本实现决定。
pub trait TaskTrackSelector: Send + Sync {
    fn select(&self) -> Option<TaskTrack>;
}

/// [`TaskTrackSelector`] 的服务槽，由控制方发布。
pub struct TaskTrackSelectorService(pub std::sync::Arc<dyn TaskTrackSelector>);

impl Service for TaskTrackSelectorService {
    const NAME: &'static str = "codeagent.tasks.track-selector";
}

impl TaskTrackSelectorService {
    pub fn new(selector: std::sync::Arc<dyn TaskTrackSelector>) -> Self {
        Self(selector)
    }
}

impl TaskTrackSelector for TaskTrackSelectorService {
    fn select(&self) -> Option<TaskTrack> {
        self.0.select()
    }
}
