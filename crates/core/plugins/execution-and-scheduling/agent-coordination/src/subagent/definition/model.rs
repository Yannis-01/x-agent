//! 模型解析：把定义里的 `model` 字符串（或调用方覆盖）翻译成运行期 [`ModelRef`]。
//!
//! 角色别名要按调用方会话解析，因此选模服务只在定义层持有；派发层只拿解析好的运行期模型。
//! 别名的推理强度随模型引用一起下传，否则继承型 fork 拿不到父会话的思考配置。
//!
//! 不认识的取值一律失败，不静默换成别的模型：`provider/model` 有空段是
//! [`AgentCoordinationError::MissingField`]，别名解析不了是
//! [`AgentCoordinationError::ModelAliasUnresolved`]。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::CallerContext;
use agent_runtime_contracts::execution_and_scheduling::ModelRef;
use core_contracts::ModelRole;
use model_selection_contracts::services::ModelSelector;
use subagent_management_contracts::AgentEffort;

/// 模型取值的继承标记：与「未声明」一样交给宿主默认模型。
const INHERIT_MODEL: &str = "inherit";
/// 把定义里的 model 字符串解析成运行期模型引用（[`ModelRef`]）。
///
/// 规则按顺序：
/// 1. `None` → `None`（未声明，沿用宿主默认）；
/// 2. `"inherit"` → `None`（继承父级，等价于不提交模型目标）；
/// 3. 角色别名（`smallModel`/`mainModel`/`deepModel`/`vlModel`）→ 交给模型选择服务按调用方
///    会话解析；选择服务缺席或解析失败时以 [`AgentCoordinationError::ModelAliasUnresolved`]
///    显式失败，不静默换成别的模型；
/// 4. 含 `/` → 只切一次，两段都必须非空，否则
///    [`AgentCoordinationError::MissingField`]（`field` 为 `"model"`）；
/// 5. 其余（裸模型标识）→ 只声明模型名、省略接入标识，由模型接入层在调用作用域内
///    按模型标识解析。
///
/// 推理强度来自定义里的 `effort`：它与模型一起构成运行期请求旋钮，必须随模型引用一起下传，
/// 否则继承型 fork 拿不到父会话的思考配置。单次输出上限（`max_tokens`）不在这里声明，由模型
/// 接入层的默认值决定。
pub fn resolve_model(
    model: Option<&str>,
    effort: Option<AgentEffort>,
    caller: &CallerContext,
    selector: Option<&ModelSelector>,
) -> Result<Option<ModelRef>, AgentCoordinationError> {
    let reasoning_effort = effort.map(|effort| effort.to_string());
    let Some(model) = model else {
        // 未声明模型：不提交模型目标，推理强度因此也没有承载者。
        return Ok(None);
    };
    if model == INHERIT_MODEL {
        return Ok(None);
    }
    if let Some(role) = model_role(model) {
        let selector = selector
            .ok_or_else(|| alias_unresolved(model, "the model selection service is unavailable"))?;
        let routed = selector
            .resolve_role_for_session(caller.session_id.as_str(), role)
            .map_err(|error| alias_unresolved(model, &error.to_string()))?;
        // 选模服务给的是模型域路由标识：接入标识可为空，空串表示只声明模型名。
        return Ok(Some(ModelRef {
            provider: routed.provider_id.unwrap_or_default(),
            model: routed.model_id,
            reasoning_effort,
            max_tokens: None,
        }));
    }
    if let Some((provider, model_id)) = model.split_once('/') {
        if provider.is_empty() || model_id.is_empty() {
            return Err(AgentCoordinationError::MissingField {
                field: "model".to_owned(),
            });
        }
        return Ok(Some(ModelRef {
            provider: provider.to_owned(),
            model: model_id.to_owned(),
            reasoning_effort,
            max_tokens: None,
        }));
    }
    // 裸模型标识：省略接入，由模型接入层按模型标识解析。
    Ok(Some(ModelRef {
        provider: String::new(),
        model: model.to_owned(),
        reasoning_effort,
        max_tokens: None,
    }))
}

/// 把协同层使用的模型别名翻译成内置角色；其余取值由调用方决定失败语义。
fn model_role(alias: &str) -> Option<ModelRole> {
    match alias {
        "mainModel" => Some(ModelRole::Main),
        "smallModel" => Some(ModelRole::Small),
        "deepModel" => Some(ModelRole::Deep),
        "vlModel" => Some(ModelRole::Vl),
        _ => None,
    }
}

/// 别名解析失败的固定错误：别名原文与选模服务给出的原因原样保留。
fn alias_unresolved(alias: &str, detail: &str) -> AgentCoordinationError {
    AgentCoordinationError::ModelAliasUnresolved {
        alias: alias.to_owned(),
        detail: detail.to_owned(),
    }
}
