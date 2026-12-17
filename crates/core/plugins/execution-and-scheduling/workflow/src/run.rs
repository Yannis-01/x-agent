//! 运行与代理的状态机：只做状态迁移，不碰 IO。
//!
//! 一次运行从 `Running` 开始，只能收敛到 `Completed`、`Failed` 或 `Stopped`
//! 三个终态；代理从 `Queued` 开始，经历 `Running` 后收敛，失败可以重试回到
//! `Queued`。非法迁移返回 [`TransitionError`]，由调用方决定拒绝而不是静默改写。

use serde::{Deserialize, Serialize};

/// 一次运行的状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// 进行中：已受理，脚本尚未收敛。
    Running,
    /// 完成：脚本正常返回。
    Completed,
    /// 失败：解析、执行或致命代理错误。
    Failed,
    /// 已中止：用户取消或宿主关闭。
    Stopped,
}

impl RunStatus {
    /// 是否为终态。
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Stopped)
    }

    /// 对外的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

/// 单个代理的状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// 排队：已登记，尚未取得并发许可。
    Queued,
    /// 运行中：已取得许可并派发。
    Running,
    /// 完成：子代理正常结束。
    Completed,
    /// 失败：抛错、超时或 `schema` 违约。
    Failed,
    /// 已跳过：被用户跳过或父级取消；`agent()` 得到 `null`。
    Skipped,
}

impl AgentStatus {
    /// 是否为终态。
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Skipped)
    }

    /// 对外的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

/// 一次非法状态迁移。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransitionError {
    /// 迁移前的状态。
    pub from: &'static str,
    /// 尝试的动作。
    pub action: &'static str,
}

impl std::fmt::Display for TransitionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "cannot {} from {}", self.action, self.from)
    }
}

impl std::error::Error for TransitionError {}

/// 参与一次运行的单个代理。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentState {
    /// 代理标识：派发时由运行器分配，跨重试保持不变。
    pub agent_id: String,
    /// 脚本里的稳定标识；续跑与重试按它匹配。
    pub key: Option<String>,
    /// 展示名。
    pub label: String,
    /// 当前状态。
    pub status: AgentStatus,
    /// 已尝试次数；重试时加一。
    pub attempts: u32,
    /// 失败原因；只在失败态有值。
    pub error: Option<String>,
}

/// 一次运行中的一个阶段。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PhaseState {
    /// 阶段标题，来自脚本 `meta.phases`。
    pub title: String,
    /// 是否已进入。
    pub entered: bool,
    /// 是否已完成。
    pub completed: bool,
}

impl PhaseState {
    /// 用标题构造一个尚未进入的阶段。
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            entered: false,
            completed: false,
        }
    }
}

/// 一次运行的完整内存状态；可以整体序列化为运行快照。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunState {
    /// 运行标识，一次运行一个。
    pub run_id: String,
    /// 工作流名称。
    pub name: String,
    /// 运行状态。
    pub status: RunStatus,
    /// 运行任务的标识；尚未登记任务时为 `None`。
    #[serde(default)]
    pub task_id: Option<String>,
    /// 代理列表，按登记顺序追加。
    pub agents: Vec<AgentState>,
    /// 阶段列表，来自脚本 `meta.phases`，按声明顺序。
    #[serde(default)]
    pub phases: Vec<PhaseState>,
    /// 受理时刻（Unix 毫秒）。
    pub started_at_ms: u64,
    /// 终态时刻（Unix 毫秒）；进行中为 `None`。
    pub ended_at_ms: Option<u64>,
    /// 失败原因；只在失败态有值。
    pub error: Option<String>,
}

impl RunState {
    /// 新建一次进行中的运行。
    pub fn new(run_id: impl Into<String>, name: impl Into<String>, started_at_ms: u64) -> Self {
        Self {
            run_id: run_id.into(),
            name: name.into(),
            status: RunStatus::Running,
            task_id: None,
            agents: Vec::new(),
            phases: Vec::new(),
            started_at_ms,
            ended_at_ms: None,
            error: None,
        }
    }

    /// 登记一个排队中的代理，返回分配到的代理标识。
    pub fn enqueue_agent(&mut self, key: Option<String>, label: impl Into<String>) -> String {
        let agent_id = uuid::Uuid::new_v4().to_string();
        self.agents.push(AgentState {
            agent_id: agent_id.clone(),
            key,
            label: label.into(),
            status: AgentStatus::Queued,
            attempts: 0,
            error: None,
        });
        agent_id
    }

    /// 按标识查代理。
    pub fn agent(&self, agent_id: &str) -> Option<&AgentState> {
        self.agents.iter().find(|agent| agent.agent_id == agent_id)
    }

    /// 可变地按标识查代理。
    fn agent_mut(&mut self, agent_id: &str) -> Result<&mut AgentState, TransitionError> {
        self.agents
            .iter_mut()
            .find(|agent| agent.agent_id == agent_id)
            .ok_or(TransitionError {
                from: "unknown",
                action: "update",
            })
    }

    /// 代理取得许可，进入运行中。
    pub fn start_agent(&mut self, agent_id: &str) -> Result<(), TransitionError> {
        let agent = self.agent_mut(agent_id)?;
        if agent.status != AgentStatus::Queued {
            return Err(TransitionError {
                from: agent.status.as_str(),
                action: "start",
            });
        }
        agent.status = AgentStatus::Running;
        Ok(())
    }

    /// 代理正常结束。
    pub fn complete_agent(&mut self, agent_id: &str) -> Result<(), TransitionError> {
        let agent = self.agent_mut(agent_id)?;
        if agent.status != AgentStatus::Running {
            return Err(TransitionError {
                from: agent.status.as_str(),
                action: "complete",
            });
        }
        agent.status = AgentStatus::Completed;
        Ok(())
    }

    /// 代理失败；原因只保留固定说明，不落提示词或输出。
    pub fn fail_agent(
        &mut self,
        agent_id: &str,
        error: impl Into<String>,
    ) -> Result<(), TransitionError> {
        let agent = self.agent_mut(agent_id)?;
        if agent.status != AgentStatus::Running {
            return Err(TransitionError {
                from: agent.status.as_str(),
                action: "fail",
            });
        }
        agent.status = AgentStatus::Failed;
        agent.error = Some(error.into());
        Ok(())
    }

    /// 跳过代理：排队中与运行中都可以跳过。
    pub fn skip_agent(&mut self, agent_id: &str) -> Result<(), TransitionError> {
        let agent = self.agent_mut(agent_id)?;
        if !matches!(agent.status, AgentStatus::Queued | AgentStatus::Running) {
            return Err(TransitionError {
                from: agent.status.as_str(),
                action: "skip",
            });
        }
        agent.status = AgentStatus::Skipped;
        Ok(())
    }

    /// 重试失败的代理：回到排队并累加尝试次数。
    pub fn retry_agent(&mut self, agent_id: &str) -> Result<(), TransitionError> {
        let agent = self.agent_mut(agent_id)?;
        if agent.status != AgentStatus::Failed {
            return Err(TransitionError {
                from: agent.status.as_str(),
                action: "retry",
            });
        }
        agent.status = AgentStatus::Queued;
        agent.error = None;
        agent.attempts += 1;
        Ok(())
    }

    /// 进入一个阶段；未知阶段或重复进入报错。
    pub fn enter_phase(&mut self, title: &str) -> Result<(), TransitionError> {
        let phase = self
            .phases
            .iter_mut()
            .find(|phase| phase.title == title)
            .ok_or(TransitionError {
                from: "unknown_phase",
                action: "enter",
            })?;
        if phase.entered {
            return Err(TransitionError {
                from: "entered",
                action: "enter",
            });
        }
        phase.entered = true;
        Ok(())
    }

    /// 完成一个阶段；必须先进入且尚未完成。
    pub fn complete_phase(&mut self, title: &str) -> Result<(), TransitionError> {
        let phase = self
            .phases
            .iter_mut()
            .find(|phase| phase.title == title)
            .ok_or(TransitionError {
                from: "unknown_phase",
                action: "complete",
            })?;
        if !phase.entered || phase.completed {
            return Err(TransitionError {
                from: "not_running",
                action: "complete",
            });
        }
        phase.completed = true;
        Ok(())
    }

    /// 运行收敛到终态；只有进行中的运行可以收敛。
    pub fn finish(
        &mut self,
        status: RunStatus,
        ended_at_ms: u64,
        error: Option<String>,
    ) -> Result<(), TransitionError> {
        if self.status != RunStatus::Running {
            return Err(TransitionError {
                from: self.status.as_str(),
                action: "finish",
            });
        }
        if status == RunStatus::Running {
            return Err(TransitionError {
                from: self.status.as_str(),
                action: "finish",
            });
        }
        self.status = status;
        self.ended_at_ms = Some(ended_at_ms);
        self.error = error;
        Ok(())
    }

    /// 中止运行：等价于收敛到 `Stopped`。
    pub fn abort(&mut self, ended_at_ms: u64) -> Result<(), TransitionError> {
        self.finish(RunStatus::Stopped, ended_at_ms, None)
    }
}
