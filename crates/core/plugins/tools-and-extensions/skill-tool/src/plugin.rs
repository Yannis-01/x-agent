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

use crate::{SkillTool, Sources};
use skill_command_contracts::{CommandCatalogService, SkillCatalogService};
use tool_execution_contracts::{
    ScopeKey, ToolAuthority, ToolBodyOutput, ToolCatalog, ToolDefinition, ToolEffect,
    ToolExecution, ToolExecutionMode, ToolName, ToolOutputDescriptor, ToolRawOutput,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolRuntimeError,
    ToolRuntimeFuture, ToolRuntimeService, ToolSourceId,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use std::{convert::Infallible, io, sync::Arc};

/// `Skill` 工具在注册表中的来源标签。
const TOOL_SOURCE: &str = "skill-tool";

/// 注册所需的宿主侧输入。
///
/// `scope` 是工具挂入的权限 scope，由持有 `ToolAuthority` 的组合根签发；
/// `authority` 用于派生注册归属。两者都不能由插件自行伪造。
#[derive(Clone)]
pub struct SkillToolConfig {
    pub scope: ScopeKey,
    pub owner: ToolRegistrationOwner,
}

impl SkillToolConfig {
    /// 从宿主的权限签发者派生：注册到根 scope，归属一个新的 owner。
    pub fn from_authority(authority: &ToolAuthority) -> Self {
        Self {
            scope: authority.root_scope(),
            owner: ToolRegistrationOwner::new(),
        }
    }
}

pub struct SkillToolPlugin;

impl Plugin for SkillToolPlugin {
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

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .optional::<SkillCatalogService>()
            .optional::<CommandCatalogService>()
    }

    async fn apply(&self, context: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        // `require` 保证 apply 运行时运行时已发布。
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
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
        };

        let registration = register(&runtime, config, sources)?;

        // 句柄归与 fiber 同寿命的任务所有；取消时 drop 即注销。
        let cancellation = context.cancellation();
        context
            .spawn_task(async move {
                cancellation.cancelled().await;
                drop(registration);
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 构造并注册工具定义。独立出来以便测试用同一条代码路径驱动。
pub fn register(
    runtime: &ToolRuntimeService,
    config: &SkillToolConfig,
    sources: Sources,
) -> Result<tool_execution_contracts::ToolRegistration, io::Error> {
    let tool = Arc::new(SkillTool::new(sources));
    let (name, description, schema) = tool.schema();
    let definition = build_definition_for_test(name, description, schema, tool)?;
    let source = ToolSourceId::new(TOOL_SOURCE).map_err(io::Error::other)?;
    let options = ToolRegistrationOptions::new(config.owner.clone(), source);
    runtime
        .register(&config.scope, definition, options)
        .map_err(io::Error::other)
}

type DefinitionResult = Result<ToolDefinition, ToolRuntimeError>;

pub fn build_definition_for_test(
    name: String,
    description: String,
    schema: serde_json::Value,
    tool: Arc<SkillTool>,
) -> DefinitionResult {
    let captured = tool.clone();
    // 执行器只产出原始输出；如何变成最终结果由下方同属一次注册的描述符决定。
    let executor: tool_execution_contracts::ToolExecutor = Arc::new(move |execution: ToolExecution| {
        let tool = captured.clone();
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
    // 原始输出 -> 模型看到的文本结果。
    let output_descriptor: ToolOutputDescriptor = Arc::new(|raw: &ToolRawOutput| {
        let content = raw
            .value()
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(ToolResult::text(content))
    });
    let definition = ToolDefinition::new(
        ToolName::new(name)?,
        description,
        schema,
        Vec::new(),
        // 加载提示词是无副作用的读取，可与其它工具并行。
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        executor,
        output_descriptor,
    )?
    .with_effect(ToolEffect::ReadOnly);
    Ok(definition)
}

/// 为测试保留的 Future 类型别名，避免在测试模块里重复长路径。
pub type SkillToolFuture<'a> = ToolRuntimeFuture<'a, ToolBodyOutput>;
