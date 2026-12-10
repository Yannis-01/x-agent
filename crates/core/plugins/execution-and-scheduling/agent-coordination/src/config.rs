//! 插件配置：宿主铸造的工具授权、团队档案根目录与门控阈值。
//!
//! 门控阈值有三个兼容环境变量（`CODEAGENT_MAX_NESTED_AGENT_DEPTH`、
//! `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION`、`CODEAGENT3_DISABLE_BACKGROUND_TASKS`），
//! 变量名与语义属于兼容契约：只能追加，不得改名或改变语义。非法值回退默认并记一次 WARN，
//! 不拒绝启动——环境变量是运维输入，不是插件装配的正确性条件。
//!
//! 第四个兼容变量 `CODEAGENT_MAX_PARALLEL_TOOL_CALLS`（单次并行工具调用上限，默认 10）**故意
//! 不在这里读取**：批次内的并行度由 `ToolRuntimeService::execution_mode` 与宿主调度决定，本插件
//! 读到它也无处生效，只会多出第二个真相源（设计 §9 裁决 6）。它仍是兼容契约的一部分，保留在
//! 变量清单与文档里；本模块只读三个变量，是有意的取舍，不是遗漏。

use std::{io, path::PathBuf, sync::Arc};

/// 兼容环境变量：嵌套子代理的最大深度。
const MAX_NESTED_DEPTH_VARIABLE: &str = "CODEAGENT_MAX_NESTED_AGENT_DEPTH";
/// 兼容环境变量：同一父会话下并发运行的子代理上限。
const MAX_RUNNING_SUBAGENTS_VARIABLE: &str = "CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION";
/// 兼容环境变量：整体禁用后台执行、强制同步。
const DISABLE_BACKGROUND_TASKS_VARIABLE: &str = "CODEAGENT3_DISABLE_BACKGROUND_TASKS";
/// 嵌套深度的默认上限。
const DEFAULT_MAX_NESTED_DEPTH: u32 = 5;
/// 同会话并发子代理的默认上限。
const DEFAULT_MAX_RUNNING_SUBAGENTS_PER_SESSION: u32 = 10;
/// 同步派发提示转后台的阈值，固定 2000ms，不读环境变量。
const SYNC_BACKGROUND_HINT_MS: u64 = 2_000;

/// `agent_coordination` 插件的配置。
///
/// 工具授权、团队目录与会话数据目录由宿主提供：插件不铸造授权，也不猜工作目录，因此三者都是
/// 必填字段，而不是可从环境推断的缺省值。
pub struct AgentCoordinationConfig {
    /// 宿主铸造的工具授权；插件据此派生 ScopeKey 与 TrustedCaller，不得自造。
    pub tool_authority: Arc<tool_execution_contracts::ToolAuthority>,
    /// 团队档案与消息箱根目录（`{config_home}/teams`）；必须是绝对路径。
    pub teams_root: PathBuf,
    /// 会话数据目录根（`{config_home}/projects`）：其下每个子目录是一个会话，子代理元数据落在
    /// `{session_data_root}/{父会话}/subagents/`。必须是绝对路径。
    ///
    /// 这个字段本身就是临时的：契约已经提供 `SessionApi::get_session_data_dir`，但本仓的
    /// `CodeAgentContracts` 版本还没跟上（见 `subagent/metadata_store.rs` 的
    /// `TODO(session-data-dir)`）；接入之后由那个接口回答，本字段与之一起删除。
    pub session_data_root: PathBuf,
    /// 门控阈值与兼容开关。
    pub gates: GateSettings,
}

impl AgentCoordinationConfig {
    /// 校验配置能否支撑一次装配。
    ///
    /// 只拒绝无法继续工作的输入：相对路径的团队目录或会话数据目录（会随进程工作目录漂移，档案
    /// 最终落到不确定的位置）与零深度/零并发（会让派发永远被门控拒绝）。错误种类恒为
    /// [`io::ErrorKind::InvalidInput`]，文案不含本机路径。
    pub fn validate(&self) -> Result<(), io::Error> {
        if !self.teams_root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the teams root must be an absolute path",
            ));
        }
        if !self.session_data_root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the session data root must be an absolute path",
            ));
        }
        if self.gates.max_nested_depth == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the nested agent depth limit must be greater than zero",
            ));
        }
        if self.gates.max_running_subagents_per_session == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the subagent concurrency limit must be greater than zero",
            ));
        }
        Ok(())
    }
}

/// 门控阈值与兼容开关。
///
/// 阈值只在派发入口读取快照；运行期改动不影响已经开始的派发。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GateSettings {
    /// 嵌套子代理的最大深度；主会话为 0，每派发一层加一。
    pub max_nested_depth: u32,
    /// 同一父会话下并发运行的子代理上限。
    pub max_running_subagents_per_session: u32,
    /// 置位后后台执行一律不可用，派发只能同步。
    pub background_tasks_disabled: bool,
    /// 同步派发提示可转后台的阈值（毫秒）；当前恒为 2000，不读环境变量。
    pub sync_background_hint_ms: u64,
}

impl Default for GateSettings {
    /// 设计文档记录的门控默认值：深度 5、并发 10、后台可用、提示阈值 2000ms。
    fn default() -> Self {
        Self {
            max_nested_depth: DEFAULT_MAX_NESTED_DEPTH,
            max_running_subagents_per_session: DEFAULT_MAX_RUNNING_SUBAGENTS_PER_SESSION,
            background_tasks_disabled: false,
            sync_background_hint_ms: SYNC_BACKGROUND_HINT_MS,
        }
    }
}

impl GateSettings {
    /// 从 `(name, value)` 对解析门控设置。
    ///
    /// 未出现的设置保留默认值；非法值回退该项的默认值并记一次 WARN；未知名字被忽略，
    /// 因此调用方可以把整份环境变量扔进来。非零正整数是深度与并发的唯一合法取值，
    /// 与 [`AgentCoordinationConfig::validate`] 的拒绝条件一致。
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        let mut gates = Self::default();
        for (name, value) in pairs {
            match *name {
                MAX_NESTED_DEPTH_VARIABLE => {
                    gates.max_nested_depth =
                        or_default(parse_positive(value), DEFAULT_MAX_NESTED_DEPTH, name, value)
                }
                MAX_RUNNING_SUBAGENTS_VARIABLE => {
                    gates.max_running_subagents_per_session = or_default(
                        parse_positive(value),
                        DEFAULT_MAX_RUNNING_SUBAGENTS_PER_SESSION,
                        name,
                        value,
                    );
                }
                DISABLE_BACKGROUND_TASKS_VARIABLE => {
                    gates.background_tasks_disabled = parse_flag(value).unwrap_or_else(|| {
                        warn_invalid(name, value);
                        GateSettings::default().background_tasks_disabled
                    });
                }
                _ => {}
            }
        }
        gates
    }

    /// 读取三个兼容环境变量后走 [`GateSettings::from_pairs`]；未设置的变量不参与。
    pub fn from_env() -> Self {
        let mut values = Vec::new();
        for variable in [
            MAX_NESTED_DEPTH_VARIABLE,
            MAX_RUNNING_SUBAGENTS_VARIABLE,
            DISABLE_BACKGROUND_TASKS_VARIABLE,
        ] {
            if let Ok(value) = std::env::var(variable) {
                values.push((variable, value));
            }
        }
        let pairs: Vec<(&str, &str)> = values
            .iter()
            .map(|(variable, value)| (*variable, value.as_str()))
            .collect();
        Self::from_pairs(&pairs)
    }
}

/// 解析非零正整数；`None` 表示非法。
fn parse_positive(value: &str) -> Option<u32> {
    value
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|parsed| *parsed > 0)
}

/// 解析布尔开关；`None` 表示非法。`1`/`true`/`yes`/`on` 为真，`0`/`false`/`no`/`off` 为假。
fn parse_flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// 取解析结果，缺失时回退默认值并记一次 WARN。
fn or_default(parsed: Option<u32>, default: u32, name: &str, value: &str) -> u32 {
    parsed.unwrap_or_else(|| {
        warn_invalid(name, value);
        default
    })
}

/// 记一次门控设置回退告警；正文固定，变化的值只进属性。
fn warn_invalid(name: &str, value: &str) {
    tracing::warn!(
        setting = name,
        value,
        "the gate setting is not a valid value; falling back to the default"
    );
}
