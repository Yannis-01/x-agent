//! 模型服务查询：窗口能力与会话当前模型。
//!
//! 都用 cordis 的**根访问视图**（`Context::root()`，`access == None`）在调用时解析：
//! 根视图不校验声明与 apply 代次，因此可以长期持有、跨 apply 代次复用；
//! 而 `PluginRunContext` 绑定单次 apply 代次，重启后解析会返回 `InactiveContext`。
//!
//! 服务未发布或模型未登记时统一返回 `None`，由调用方回退（窗口回退模型族规则表等）。

use cordis_plugin_sdk::Context;
use core_contracts::{ModelCapabilities, ModelRef};
use model_access_contracts::ModelSelectionBackend;
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;

use agent_runtime_contracts::TurnAdmissionScope;

/// 该模型声明的能力（窗口、输入/输出上限）；目录未发布或未声明时返回 `None`。
pub(crate) fn capabilities(root: &Context, model: &ModelRef) -> Option<ModelCapabilities> {
    let catalog = root.get::<LlmRuntime>().ok()?;
    catalog
        .call(|catalog, _| catalog.model_capabilities_for(None, model))
        .ok()
        .flatten()
}

/// 会话当前使用的模型；选择器未发布、会话无绑定或查询失败时返回 `None`。
pub(crate) fn session_model(root: &Context, session_id: &str) -> Option<ModelRef> {
    let selector = root.get::<ModelSelector>().ok()?;
    selector
        .call(|selector, _| selector.current(session_id, TurnAdmissionScope::Launcher))
        .ok()?
        .ok()
        .map(|choice| choice.model)
}
