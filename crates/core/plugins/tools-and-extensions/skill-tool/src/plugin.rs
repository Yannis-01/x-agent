//! `Skill` 工具的 Cordis 适配器：把它注册进 Tool Runtime。
//!
//! `ToolRuntimeService` 是硬依赖：没有运行时就没有注册目标，fiber 停在
//! `Pending` 直到运行时发布。两个目录是可选依赖：挂了哪个就服务哪个来源。
//!
//! 注册需要由宿主签发的权限 scope（`ScopeKey`），它通过 [`SkillToolConfig`]
//! 由组合根传入；本插件不自行构造权限域。
//!
//! 注册句柄归一个与 fiber 同寿命的任务所有；fiber 释放时任务被取消，
//! 句柄随之 drop，工具即被注销——与 skill-management 持有斜杠命令注册的
//! 方式相同。

use crate::{SkillSearchTool, SkillTool, Sources};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use std::{convert::Infallible, io, sync::Arc};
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

/// Skill 工具插件：把 Skill 工具，以及开启技能搜索时的 `skill_search`
/// 工具，登记到工具运行时。
pub struct SkillToolPlugin;

impl cordis_plugin_sdk::Plugin for SkillToolPlugin {
    type Config = SkillToolConfig;
    type Input = SkillToolConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.skill.tool"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<codeagent_plugin_tool_runtime::ToolSessionDiscoveryService>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
            // 注册表决定同名时加载技能还是命令，与上下文里的列表保持一致。
            .optional::<skill_command_contracts::SlashCommandRegistryService>()
    }

    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), io::Error> {
        // `require` 保证 apply 运行时两个服务都已发布。
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(io::Error::other)?;
        let discovery = context
            .service_snapshot::<codeagent_plugin_tool_runtime::ToolSessionDiscoveryService>()
            .map_err(io::Error::other)?;
        let sources = Sources {
            skills: context
                .service_snapshot::<SkillCatalogService>()
                .ok()
                .map(|arc| (*arc).clone()),
            commands: context
                .service_snapshot::<CommandCatalogService>()
                .ok()
                .map(|arc| (*arc).clone()),
            registry: context
                .service_snapshot::<skill_command_contracts::SlashCommandRegistryService>()
                .ok()
                .map(|arc| (*arc).clone()),
        };

        // The inline commands of a loaded asset run before its body reaches the
        // model. The shell service may be mounted after this plugin, so the tool
        // only keeps a way to find it.
        let inline = skill_command_contracts::InlineShell::new(
            skill_command_contracts::lookup_shell_service(&context.context().clone()),
        );
        // 运行级规则服务在工具执行时按代次读取，发布它无需重挂工具。
        let registrations = register_with_inline(
            &runtime,
            &discovery,
            config,
            sources,
            Some(inline),
            Some(context.context().clone()),
        )?;

        // 句柄归与 fiber 同寿命的任务所有；取消时 drop 即注销。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                drop(registrations);
            })
            .map_err(io::Error::other)?;
        Ok(())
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

/// [`register`] with a way to run the inline commands of a loaded asset.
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

mod factory;
pub use factory::{Activation, Factory};
