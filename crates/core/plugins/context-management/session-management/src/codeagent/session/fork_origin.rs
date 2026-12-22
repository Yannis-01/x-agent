//! 分叉会话 `session/created` 附带参数的键名与解析。
//!
//! `SessionCreatedPayload.params` 是「创建请求原样转交、订阅方按需取用」的参数袋。分叉没有对应的
//! 创建请求，这组参数由 `fork_session` 替新会话合成：键名集中在本模块，发布方用
//! [`ForkOrigin::into_create_params`] 组装，订阅方（例如 session-meta）用
//! [`ForkOrigin::from_create_params`] 判定，两侧不各自拼字符串。
//!
//! | 键 | 含义 |
//! | --- | --- |
//! | [`FORK_FLAG`] | 显式分叉标记，也是唯一的判定依据 |
//! | [`FORK_SOURCE`] | 来源会话 ID |
//! | [`FORK_MODE`] | 内容形态 `clone` / `branch`；缺失或无法识别按 `clone` |
//! | [`FORK_PARENT_TYPE`] | `root` / `fork_root` / `parent`；缺失时按有无 `agentId` 推导 |
//! | [`FORK_AGENT_ID`] | 子代理形态的标识，只在给出时出现 |
//! | [`FORK_TITLE`] | 分叉请求给出的自定义标题，只在给出时出现 |
//! | [`DISABLE_PERSISTENCE_PARAM`] | 新会话不落盘时为真；与创建请求的同名字段一致 |
//! | [`FORK_PERMISSION_MODE`] | 分叉继承的权限模式，只在能确定时出现；与创建请求的同名参数一致 |

use std::collections::BTreeMap;

use context_management_contracts::session::ParentType;
use context_management_contracts::session::session::ForkMode;
use core_contracts::SessionId;
use serde_json::Value;

/// 显式分叉标记的键。
pub const FORK_FLAG: &str = "isFork";
/// 来源会话 ID 的键。
pub const FORK_SOURCE: &str = "parentSessionId";
/// 内容形态的键。
pub const FORK_MODE: &str = "forkMode";
/// 父类型的键。
pub const FORK_PARENT_TYPE: &str = "parentType";
/// 子代理标识的键。
pub const FORK_AGENT_ID: &str = "agentId";
/// 自定义标题的键，与创建请求的 `title` 同名，标题插件按同一条路径处理。
pub const FORK_TITLE: &str = "title";
/// 不落盘标记的键，与创建请求的 `disablePersistence` 同名：这类会话没有转录，也就没有元数据事实。
pub const DISABLE_PERSISTENCE_PARAM: &str = "disablePersistence";
/// 权限模式的键，与创建请求的 `permission_mode` 同名：权限插件据此初始化新会话的模式。
pub const FORK_PERMISSION_MODE: &str = "permission_mode";

/// 分叉会话的来源：`session/created` 附带参数的类型化形态。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForkOrigin {
    /// 来源会话。
    pub source_session_id: SessionId,
    /// 内容形态。
    pub mode: ForkMode,
    /// 子代理形态的标识；主会话分叉为 `None`。
    pub agent_id: Option<String>,
    /// 新会话的父类型：子代理形态为 [`ParentType::Parent`]，主会话分叉为 [`ParentType::ForkRoot`]。
    pub parent_type: ParentType,
}

/// 分叉会话 `created` 参数里由分叉请求决定、与来源无关的附带项。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ForkRequestParams<'a> {
    /// 分叉请求给出的自定义标题；空白视为未给出。
    pub title: Option<&'a str>,
    /// 新会话是否不落盘。
    pub disable_persistence: bool,
    /// 来源会话当前生效的权限模式；空白视为未给出。
    pub permission_mode: Option<&'a str>,
}

impl ForkOrigin {
    /// 按形态推导父类型：给出 `agent_id` 即子代理形态。
    pub fn new(source_session_id: SessionId, mode: ForkMode, agent_id: Option<String>) -> Self {
        let parent_type = match agent_id {
            Some(_) => ParentType::Parent,
            None => ParentType::ForkRoot,
        };
        Self {
            source_session_id,
            mode,
            agent_id,
            parent_type,
        }
    }

    /// 组装 `session/created` 的附带参数。
    pub fn into_create_params(self, request: ForkRequestParams<'_>) -> BTreeMap<String, Value> {
        let mut params = BTreeMap::new();
        params.insert(FORK_FLAG.to_owned(), Value::Bool(true));
        params.insert(
            FORK_SOURCE.to_owned(),
            Value::String(self.source_session_id.as_str().to_owned()),
        );
        params.insert(
            FORK_MODE.to_owned(),
            Value::String(mode_name(self.mode).to_owned()),
        );
        params.insert(
            FORK_PARENT_TYPE.to_owned(),
            Value::String(parent_type_name(self.parent_type).to_owned()),
        );
        if let Some(agent_id) = self.agent_id {
            params.insert(FORK_AGENT_ID.to_owned(), Value::String(agent_id));
        }
        if let Some(title) = request
            .title
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            params.insert(FORK_TITLE.to_owned(), Value::String(title.to_owned()));
        }
        if request.disable_persistence {
            params.insert(DISABLE_PERSISTENCE_PARAM.to_owned(), Value::Bool(true));
        }
        if let Some(permission_mode) = request
            .permission_mode
            .map(str::trim)
            .filter(|mode| !mode.is_empty())
        {
            params.insert(
                FORK_PERMISSION_MODE.to_owned(),
                Value::String(permission_mode.to_owned()),
            );
        }
        params
    }

    /// 从 `session/created` 的附带参数识别分叉：标记为真且来源会话非空才是分叉。
    ///
    /// 内容形态与父类型无法识别时按 [`Self::new`] 的缺省推导，不因取值陌生而丢掉分叉事实。
    pub fn from_create_params(params: &BTreeMap<String, Value>) -> Option<Self> {
        if !is_fork(params) {
            return None;
        }
        let source = params.get(FORK_SOURCE)?.as_str()?.trim();
        if source.is_empty() {
            return None;
        }
        let agent_id = params
            .get(FORK_AGENT_ID)
            .and_then(Value::as_str)
            .filter(|agent_id| !agent_id.trim().is_empty())
            .map(str::to_owned);
        let mode = params
            .get(FORK_MODE)
            .and_then(Value::as_str)
            .and_then(parse_mode)
            .unwrap_or_default();
        let mut origin = Self::new(SessionId::from(source), mode, agent_id);
        if let Some(parent_type) = params
            .get(FORK_PARENT_TYPE)
            .and_then(Value::as_str)
            .and_then(parse_parent_type)
        {
            origin.parent_type = parent_type;
        }
        Some(origin)
    }
}

/// `created` 的附带参数是否声明新会话不落盘（没有转录，也就没有元数据事实）。
pub fn is_persistence_disabled(params: &BTreeMap<String, Value>) -> bool {
    params.get(DISABLE_PERSISTENCE_PARAM) == Some(&Value::Bool(true))
}

fn is_fork(params: &BTreeMap<String, Value>) -> bool {
    params.get(FORK_FLAG) == Some(&Value::Bool(true))
}

fn mode_name(mode: ForkMode) -> &'static str {
    match mode {
        ForkMode::Clone => "clone",
        ForkMode::Branch => "branch",
    }
}

fn parse_mode(name: &str) -> Option<ForkMode> {
    match name {
        "clone" => Some(ForkMode::Clone),
        "branch" => Some(ForkMode::Branch),
        _ => None,
    }
}

fn parent_type_name(parent_type: ParentType) -> &'static str {
    match parent_type {
        ParentType::Root => "root",
        ParentType::ForkRoot => "fork_root",
        ParentType::Parent => "parent",
    }
}

fn parse_parent_type(name: &str) -> Option<ParentType> {
    match name {
        "root" => Some(ParentType::Root),
        "fork_root" => Some(ParentType::ForkRoot),
        "parent" => Some(ParentType::Parent),
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/fork_origin/tests.rs"]
mod tests;
