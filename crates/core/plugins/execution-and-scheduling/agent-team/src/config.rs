//! `agent_team` 插件的配置。

use std::{io, path::PathBuf, sync::Arc};

use agent_team_contracts::team::MemberModel;

/// 配置项名：队友默认模型。
///
/// 建队时读一次并快照进团队档案；运行期改配置只影响新建团队。
pub const TEAMMATE_DEFAULT_MODEL_FIELD: &str = "teammateDefaultModel";

/// `teammateDefaultModel` 字符串的三态解析结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TeammateDefaultModelParse {
    /// 空或未配置：不指定，交给运行时默认。
    Unset,
    /// 合法取值。
    Parsed(MemberModel),
    /// 非法取值：调用方按未配置处理并记一次 WARN。
    Invalid,
}

/// 解析 `teammateDefaultModel`：`inherit` 或 `provider/model[@effort]`。
///
/// 大小写不敏感地接受 `inherit`；提供方、模型与推理强度都按去除首尾空白后的值保存。
/// 空串按 [`TeammateDefaultModelParse::Unset`] 处理。缺提供方/模型、重复分隔符或空推理强度
/// 都按 [`TeammateDefaultModelParse::Invalid`] 返回，不猜一个近似值。
pub fn parse_teammate_default_model(raw: Option<&str>) -> TeammateDefaultModelParse {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return TeammateDefaultModelParse::Unset;
    };
    if raw.eq_ignore_ascii_case("inherit") {
        return TeammateDefaultModelParse::Parsed(MemberModel::Inherit);
    }
    let (model_path, reasoning_effort) = match raw.split_once('@') {
        Some((model_path, effort)) => {
            let effort = effort.trim();
            if effort.is_empty() || effort.contains('@') {
                return TeammateDefaultModelParse::Invalid;
            }
            (model_path, Some(effort.to_owned()))
        }
        None => (raw, None),
    };
    let mut parts = model_path.split('/');
    let (Some(provider), Some(model), None) = (parts.next(), parts.next(), parts.next()) else {
        return TeammateDefaultModelParse::Invalid;
    };
    let (provider, model) = (provider.trim(), model.trim());
    if provider.is_empty() || model.is_empty() {
        return TeammateDefaultModelParse::Invalid;
    }
    TeammateDefaultModelParse::Parsed(MemberModel::Specific {
        provider: provider.to_owned(),
        model: model.to_owned(),
        reasoning_effort,
    })
}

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

#[cfg(test)]
#[path = "../tests/unit/config/tests.rs"]
mod tests;
