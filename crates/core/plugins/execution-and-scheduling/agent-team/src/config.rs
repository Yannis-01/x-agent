//! `agent_team` 插件的配置。

use std::{io, path::PathBuf, sync::Arc};

/// `agent_team` 插件的配置。
///
/// 工具授权与团队目录由宿主提供：插件不铸造授权，也不猜工作目录，因此两者都是必填字段，而不是
/// 可从环境推断的缺省值。
pub struct AgentTeamConfig {
    /// 宿主铸造的工具授权；插件据此派生 ScopeKey 与 TrustedCaller，不得自造。
    pub tool_authority: Arc<tool_execution_contracts::ToolAuthority>,
    /// 团队档案与消息箱根目录（`{config_home}/teams`）；必须是绝对路径。
    pub teams_root: PathBuf,
}

impl AgentTeamConfig {
    /// 校验配置能否支撑一次装配。
    ///
    /// 只拒绝无法继续工作的输入：相对路径的团队目录（会随进程工作目录漂移，档案最终落到不确定的
    /// 位置）。错误种类恒为 [`io::ErrorKind::InvalidInput`]，文案不含本机路径。
    pub fn validate(&self) -> Result<(), io::Error> {
        if !self.teams_root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the teams root must be an absolute path",
            ));
        }
        Ok(())
    }
}
