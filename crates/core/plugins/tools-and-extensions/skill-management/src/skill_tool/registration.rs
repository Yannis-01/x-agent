//! 把 `Skill` 工具和 `skill_search` 工具登记到工具运行时。
//!
//! 登记需要由宿主签发的权限 scope（`ScopeKey`），它通过 [`SkillToolConfig`]
//! 由组合根传入；技能插件不自行构造权限域。技能插件在配置带有这份输入、
//! 并且工具运行时已经发布时调用 [`register_with_inline`]。
//!
//! 登记句柄归一个与 fiber 同寿命的任务所有，fiber 释放时随任务一起释放。
//! 登记本身留在工具运行时的代次里，随工具运行时退役而消失。

use crate::skill_tool::{SkillSearchTool, SkillTool, Sources};
use std::{io, sync::Arc};
use tool_execution_contracts::{
    ScopeKey, ToolBodyOutput, ToolCatalog, ToolDefinition, ToolEffect, ToolExecution,
    ToolExecutionMode, ToolName, ToolOutputDescriptor, ToolRawOutput, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolResult, ToolRuntimeError, ToolRuntimeService, ToolSourceId,
};

/// `Skill` 工具在注册表中的来源标签。
const TOOL_SOURCE: &str = "skill-tool";

/// `skill_search` 工具在注册表中的来源标签。
const SEARCH_TOOL_SOURCE: &str = "skill-search";

/// 注册所需的宿主侧输入。
///
/// `scope` 是工具挂入的权限 scope，由持有 `ToolAuthority` 的组合根签发；
/// `owner` 是注册归属。两者都不能由插件自行伪造。
#[derive(Clone)]
pub struct SkillToolConfig {
    /// 工具登记所在的作用域。
    pub scope: ScopeKey,
    /// 工具的登记者，决定谁可以更新或撤销这项登记。
    pub owner: ToolRegistrationOwner,
}

impl SkillToolConfig {
    /// 从宿主的权限签发者派生：注册到根 scope，归属一个新的 owner。
    pub fn from_authority(authority: &tool_execution_contracts::ToolAuthority) -> Self {
        Self {
            scope: authority.root_scope(),
            owner: ToolRegistrationOwner::new(),
        }
    }
}

// The scope and the owner are opaque control receipts without a `Debug` impl.
impl std::fmt::Debug for SkillToolConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillToolConfig").finish_non_exhaustive()
    }
}

/// 构造并注册工具定义。独立出来以便测试用同一条代码路径驱动。
pub fn register(
    runtime: &ToolRuntimeService,
    discovery: &codeagent_plugin_tool_runtime::ToolSessionDiscoveryService,
    config: &SkillToolConfig,
    sources: Sources,
) -> Result<Vec<tool_execution_contracts::ToolRegistration>, io::Error> {
    register_with_inline(runtime, discovery, config, sources, None, None)
}

/// [`register`] with a way to run the inline commands of a loaded asset, and
/// with the context the run-level rules of the asset are looked up in.
pub fn register_with_inline(
    runtime: &ToolRuntimeService,
    discovery: &codeagent_plugin_tool_runtime::ToolSessionDiscoveryService,
    config: &SkillToolConfig,
    sources: Sources,
    inline: Option<skill_command_contracts::InlineShell>,
    context: Option<cordis_plugin_sdk::Context>,
) -> Result<Vec<tool_execution_contracts::ToolRegistration>, io::Error> {
    let mut registrations = Vec::new();
    let mut tool = SkillTool::new(sources.clone()).with_run_rules(context);
    if let Some(inline) = inline {
        tool = tool.with_inline(inline);
    }
    let tool = Arc::new(tool);
    let (name, description, schema) = tool.schema();
    let definition = build_definition(name, description, schema, tool).map_err(io::Error::other)?;
    // `Skill` 可延迟：开启延迟加载后，模型先经 `ToolSearch` 发现它再调用。
    registrations.push(register_deferred(
        discovery,
        config,
        TOOL_SOURCE,
        definition,
        "load a skill or command by name",
    )?);
    // 技能搜索启用时再注册 `skill_search`。上下文里只有常驻的扩展，模型通过
    // 这个工具找到其余的。它有自己的来源标签：工具运行时不允许同一个来源
    // 注册两个工具。
    if sources
        .skills
        .as_ref()
        .is_some_and(|skills| skills.skill_search_enabled())
    {
        let tool = Arc::new(SkillSearchTool::new(sources));
        let (name, description, schema) = tool.schema();
        let definition =
            build_search_definition(name, description, schema, tool).map_err(io::Error::other)?;
        // `skill_search` 是技能懒加载的发现入口，必须常驻，因此走普通注册。
        registrations.push(register_definition(
            runtime,
            config,
            SEARCH_TOOL_SOURCE,
            definition,
        )?);
    }
    Ok(registrations)
}

/// 常驻工具：走工具运行时的普通注册，不声明延迟。
fn register_definition(
    runtime: &ToolRuntimeService,
    config: &SkillToolConfig,
    source: &str,
    definition: ToolDefinition,
) -> Result<tool_execution_contracts::ToolRegistration, io::Error> {
    let source = ToolSourceId::new(source).map_err(io::Error::other)?;
    let options = ToolRegistrationOptions::new(config.owner.clone(), source);
    runtime
        .register(&config.scope, definition, options)
        .map_err(io::Error::other)
}

/// 可延迟工具：声明为可延迟，经工具运行时的发现入口登记。
fn register_deferred(
    discovery: &codeagent_plugin_tool_runtime::ToolSessionDiscoveryService,
    config: &SkillToolConfig,
    source: &str,
    definition: ToolDefinition,
    search_hint: &str,
) -> Result<tool_execution_contracts::ToolRegistration, io::Error> {
    let source = ToolSourceId::new(source).map_err(io::Error::other)?;
    let options = ToolRegistrationOptions::new(config.owner.clone(), source);
    discovery
        .register(
            &config.scope,
            definition,
            options,
            codeagent_plugin_tool_runtime::ToolPresentation {
                search_hint: Some(search_hint.to_owned()),
                defer_loading: true,
            },
        )
        .map_err(io::Error::other)
}

/// 把执行器的原始输出转成模型看到的文本结果。
///
/// 与执行器同属一次注册：执行器只产出 `{"content": …}`，最终结果由这里决定。
pub fn output_descriptor() -> ToolOutputDescriptor {
    Arc::new(|raw: &ToolRawOutput| {
        let content = raw
            .value()
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(ToolResult::text(content))
    })
}

/// 由名称、描述和参数格式拼出一个工具的定义。
pub fn build_definition(
    name: String,
    description: String,
    schema: serde_json::Value,
    tool: Arc<SkillTool>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    // 执行器只产出原始输出；如何变成最终结果由同属一次注册的描述符决定。
    let executor: tool_execution_contracts::ToolExecutor =
        Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            Box::pin(async move {
                let prepared = execution.prepared();
                // The hooks in the frontmatter of the loaded asset are registered
                // on the session that made this call.
                let session_id = prepared
                    .context()
                    .request()
                    .session_id
                    .as_ref()
                    .map(|id| id.to_string());
                let loaded = tool.load(prepared.effective_arguments(), session_id.as_deref());
                let run_id = prepared.context().request().run_id.clone();
                if let Ok(loaded) = &loaded {
                    tool.register_run_rules(loaded, session_id.as_deref(), run_id.as_deref())
                        .await;
                }
                let expanded = match loaded {
                    Ok(loaded) => tool.expand(loaded, session_id.as_deref()).await,
                    Err(error) => Err(error),
                };
                match expanded {
                    Ok(body) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                        serde_json::json!({ "content": body }),
                    ))),
                    Err(error) => Err(error),
                }
            })
        });
    finish_definition(name, description, schema, executor)
}

/// 为 `skill_search` 构造工具定义，与 `Skill` 走同样的输出和执行方式。
pub fn build_search_definition(
    name: String,
    description: String,
    schema: serde_json::Value,
    tool: Arc<SkillSearchTool>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let executor: tool_execution_contracts::ToolExecutor =
        Arc::new(move |execution: ToolExecution| {
            let tool = tool.clone();
            Box::pin(async move {
                let arguments = execution.prepared().effective_arguments();
                match tool.execute(arguments) {
                    Ok(body) => Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                        serde_json::json!({ "content": body }),
                    ))),
                    Err(error) => Err(error),
                }
            })
        });
    finish_definition(name, description, schema, executor)
}

/// 把执行器、输出描述符和“只读”的副作用声明组装成工具定义。
fn finish_definition(
    name: String,
    description: String,
    schema: serde_json::Value,
    executor: tool_execution_contracts::ToolExecutor,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let definition = ToolDefinition::new(
        ToolName::new(name)?,
        description,
        schema,
        Vec::new(),
        // 加载提示词是无副作用的读取，可与其它工具并行。
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        executor,
        output_descriptor(),
    )?
    .with_effect(ToolEffect::ReadOnly);
    Ok(definition)
}
