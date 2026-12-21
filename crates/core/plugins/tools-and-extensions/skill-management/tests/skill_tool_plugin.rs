//! `Skill` 工具注册的行为。
//!
//! 前一部分只驱动 [`codeagent_plugin_skill_management::register`]：它把工具登记到
//! 一个经提供方插件挂载的真实工具运行时。断言读取运行时对外的查询结果，
//! 不触及执行；执行由 Tool Runtime 自己负责。
//!
//! 后一部分通过技能插件本身挂载：配置带有工具的登记输入时两个工具被登记，
//! 不带时不登记；工具运行时没有挂载时目录照常发布；技能插件自己发布命令
//! 目录时两个工具直接使用它；命令配置为空而别的插件晚于技能插件发布命令
//! 目录时，工具在调用时查找它。

use codeagent_plugin_skill_management::{
    CommandCatalog, CommandConfig, SKILL_SEARCH_TOOL_NAME, SKILL_TOOL_NAME, SkillConfig,
    SkillPlugin, SkillTool, SkillToolConfig, Sources,
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeProviderPlugin, ToolSessionDiscoveryService,
};
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_contracts::CallContext;
use skill_command_contracts::{CommandCatalogService, SkillCatalogService, SkillSettings};
use std::{num::NonZeroUsize, sync::OnceLock, time::Duration};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolCatalog, ToolEffect,
    ToolGateway, ToolInfo, ToolName, ToolOutcome, ToolPreparation, ToolRawOutput,
    ToolRuntimeService, ToolSchemaQuery,
};

/// 技能使用记录写进用户主目录下的全局状态文件。测试把主目录指向一个临时
/// 目录，不改动真实的文件。
fn isolate_usage_dir() {
    static DIRECTORY: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let directory = DIRECTORY.get_or_init(|| tempfile::tempdir().unwrap());
    // SAFETY: these tests all set the same value.
    unsafe {
        std::env::set_var("USERPROFILE", directory.path());
        std::env::set_var("HOME", directory.path());
    }
}

/// A limit profile sized for a single-tool test runtime.
fn limits() -> codeagent_plugin_tool_runtime::ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    codeagent_plugin_tool_runtime::ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

/// One bounded process-lifetime recorder shared by the tests in this file.
fn test_recorder() -> observability_service_contracts::OperationRecorder {
    static HOST: OnceLock<codeagent_plugin_observability_service::OperationRecordsHost> =
        OnceLock::new();
    HOST.get_or_init(|| {
        let n = |v| NonZeroUsize::new(v).unwrap();
        codeagent_plugin_observability_service::OperationRecordsHost::new(
            codeagent_plugin_observability_service::OperationRecordLimits {
                max_operations: n(256),
                max_active: n(128),
                max_marks: n(32),
                max_query: n(256),
                max_storage_bytes: n(4 * 1024 * 1024),
            },
        )
        .unwrap()
    })
    .recorder()
}

/// A real Tool Runtime plus the access policy of one session.
struct Mounted {
    /// Keeps the runtime alive for as long as the tools are used.
    _runtime: Runtime,
    runtime: std::sync::Arc<ToolRuntimeService>,
    discovery: std::sync::Arc<ToolSessionDiscoveryService>,
    authority: std::sync::Arc<ToolAuthority>,
    access: ToolAccessPolicy,
}

/// Mount the real Tool Runtime through its provider plugin.
async fn mount() -> Mounted {
    let authority = std::sync::Arc::new(ToolAuthority::new());
    let host = std::sync::Arc::new(
        ToolRuntimeHost::new(
            std::sync::Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            test_recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let discovery = root
        .reflect()
        .get::<ToolSessionDiscoveryService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let caller = authority
        .caller("agent".into(), "session".into(), Vec::new())
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, Default::default()).unwrap();
    Mounted {
        _runtime: runtime,
        runtime: service,
        discovery,
        authority,
        access,
    }
}

/// What the runtime reports about one registered tool.
fn lookup(mounted: &Mounted, name: &str) -> ToolInfo {
    mounted
        .runtime
        .lookup(&ToolName::new(name).unwrap(), &mounted.access)
        .unwrap()
        .expect("the tool is registered")
}

/// Names of the tools one session is shown before it discovers anything.
fn listed_names(mounted: &Mounted) -> Vec<String> {
    let mut query = ToolSchemaQuery::new(mounted.access.clone());
    query.defer_loading = true;
    mounted
        .runtime
        .schemas(&query)
        .unwrap()
        .into_infos()
        .into_iter()
        .map(|info| info.schema.name.to_string())
        .collect()
}

/// Names of the deferrable tools one session can discover, in stable order.
fn deferrable_names(mounted: &Mounted) -> Vec<String> {
    mounted
        .discovery
        .deferred(&mounted.access)
        .unwrap()
        .into_iter()
        .map(|tool| tool.info.schema.name.to_string())
        .collect()
}

#[tokio::test]
async fn registers_a_deferrable_read_only_skill_tool_named_skill() {
    isolate_usage_dir();
    let mounted = mount().await;
    let config =
        codeagent_plugin_skill_management::SkillToolConfig::from_authority(&mounted.authority);
    let _registrations = codeagent_plugin_skill_management::register(
        &mounted.runtime,
        &mounted.discovery,
        &config,
        Sources::default(),
    )
    .unwrap();

    let skill = lookup(&mounted, SKILL_TOOL_NAME);
    // The tool is registered on the host-issued root scope, not one the plugin made up.
    assert_eq!(skill.scope, mounted.authority.root_scope());
    assert_eq!(skill.schema.name.as_str(), SKILL_TOOL_NAME);
    assert_eq!(skill.effect, ToolEffect::ReadOnly);
    assert!(skill.aliases.is_empty());
    assert_eq!(skill.schema.input_schema["type"], "object");
    assert_eq!(
        skill.schema.input_schema["required"],
        serde_json::json!(["name"])
    );
    assert!(
        skill
            .schema
            .description
            .contains("Load a skill or prompt command by name")
    );
    // The Skill tool is deferrable: a session that has discovered nothing is not
    // shown it, and it is offered to discovery.
    assert!(!listed_names(&mounted).contains(&SKILL_TOOL_NAME.to_owned()));
    assert_eq!(deferrable_names(&mounted), [SKILL_TOOL_NAME]);
}

#[tokio::test]
async fn the_description_does_not_depend_on_the_catalogues() {
    isolate_usage_dir();
    // Registered with full catalogues, the description is the same fixed text
    // as with none: nothing in it can go stale when the catalogues change.
    let mounted = mount().await;
    let user = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(user.path().join("review")).unwrap();
    std::fs::write(
        user.path().join("review/SKILL.md"),
        "---\nname: review\ndescription: Review a change\n---\nBody.\n",
    )
    .unwrap();
    let skills = SkillCatalogService::new(
        codeagent_plugin_skill_management::SkillCatalog::load(
            &codeagent_plugin_skill_management::SkillConfig::new(user.path(), project.path()),
        )
        .unwrap(),
    );
    assert_eq!(skills.list().unwrap().len(), 1, "the fixture has a skill");
    let commands = CommandCatalogService::new(CommandCatalog::new());
    let config =
        codeagent_plugin_skill_management::SkillToolConfig::from_authority(&mounted.authority);
    let _registrations = codeagent_plugin_skill_management::register(
        &mounted.runtime,
        &mounted.discovery,
        &config,
        Sources::new(Some(skills), Some(commands), None),
    )
    .unwrap();
    let description = lookup(&mounted, SKILL_TOOL_NAME).schema.description;
    assert_eq!(description, codeagent_plugin_skill_management::describe());
    assert!(
        !description.contains("review") && !description.contains("Review a change"),
        "the description must not list assets: {description}"
    );
}

#[tokio::test]
async fn the_search_tool_is_registered_under_its_own_source_when_search_is_on() {
    isolate_usage_dir();
    let mounted = mount().await;
    // Skill search is on by default.
    let skills =
        SkillCatalogService::new(codeagent_plugin_skill_management::SkillCatalog::new(None));
    let config =
        codeagent_plugin_skill_management::SkillToolConfig::from_authority(&mounted.authority);
    let sources = Sources::new(Some(skills.clone()), None, None);
    let _registrations = codeagent_plugin_skill_management::register(
        &mounted.runtime,
        &mounted.discovery,
        &config,
        sources.clone(),
    )
    .unwrap();

    let skill = lookup(&mounted, SKILL_TOOL_NAME);
    let search = lookup(&mounted, SKILL_SEARCH_TOOL_NAME);
    // The tool runtime refuses a second registration under the same source,
    // so each tool has its own.
    assert_ne!(skill.source, search.source);
    assert_eq!(search.effect, ToolEffect::ReadOnly);
    assert_eq!(
        search.schema.input_schema["required"],
        serde_json::json!(["query"])
    );
    // `skill_search` is the entry point of skill deferral, so it stays listed;
    // only the Skill tool is deferrable.
    assert_eq!(listed_names(&mounted), [SKILL_SEARCH_TOOL_NAME]);
    assert_eq!(deferrable_names(&mounted), [SKILL_TOOL_NAME]);

    // With search turned off only the Skill tool is registered.
    skills
        .apply_settings(&SkillSettings {
            search_enabled: false,
            ..SkillSettings::default()
        })
        .unwrap();
    let second = mount().await;
    // Each runtime only accepts a scope it issued itself.
    let config =
        codeagent_plugin_skill_management::SkillToolConfig::from_authority(&second.authority);
    let _registrations = codeagent_plugin_skill_management::register(
        &second.runtime,
        &second.discovery,
        &config,
        sources,
    )
    .unwrap();
    assert!(
        second
            .runtime
            .lookup(
                &ToolName::new(SKILL_SEARCH_TOOL_NAME).unwrap(),
                &second.access
            )
            .unwrap()
            .is_none(),
        "the search tool is not registered"
    );
    assert_eq!(deferrable_names(&second), [SKILL_TOOL_NAME]);
}

#[test]
fn the_output_descriptor_turns_raw_output_into_a_text_result() {
    isolate_usage_dir();
    let tool = std::sync::Arc::new(SkillTool::new(Sources::default()));
    let (_, description, schema) = tool.schema();
    let definition = codeagent_plugin_skill_management::build_definition(
        SKILL_TOOL_NAME.to_owned(),
        description,
        schema,
        tool,
    )
    .unwrap();
    assert_eq!(
        definition.schema().name,
        ToolName::new(SKILL_TOOL_NAME).unwrap()
    );
    let descriptor = codeagent_plugin_skill_management::output_descriptor();
    let raw = ToolRawOutput::new(serde_json::json!({ "content": "hello" }));
    let result = descriptor(&raw).unwrap();
    assert_eq!(result.content, "hello");
    assert!(!result.is_error);
}

/// 在运行时上挂载技能插件。`tool` 给出时配置带上工具的登记输入，否则只提供
/// 目录；`commands` 给出时插件同时提供命令目录。返回的两个目录必须比测试活得
/// 久：丢弃它们会删除文件。
async fn spawn_skill_plugin(
    runtime: &Runtime,
    tool: Option<SkillToolConfig>,
    commands: Option<&std::path::Path>,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    cordis_plugin_sdk::FiberHandle,
) {
    let user = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    let mut config = SkillConfig::new(user.path(), project.path());
    if let Some(tool) = tool {
        config = config.with_tool(tool);
    }
    if let Some(commands) = commands {
        config = config.with_commands(CommandConfig::new(commands, project.path()));
    }
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(SkillPlugin, config).unwrap())
        .await
        .unwrap();
    (user, project, fiber)
}

/// 像对话运行时那样经工具运行时调用一个已登记的工具，返回模型看到的文本。
async fn call_tool(mounted: &Mounted, name: &str, arguments: serde_json::Value) -> String {
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(3),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    let context = ToolCallContext::new(request, mounted.access.clone()).unwrap();
    let call = ToolCall {
        call_id: "call".into(),
        name: ToolName::new(name).unwrap(),
        arguments,
    };
    let result = match mounted.runtime.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => mounted.runtime.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    };
    match result.outcome() {
        Ok(ToolOutcome::Completed(result)) => result.content.clone(),
        other => panic!("{name} did not complete: {other:?}"),
    }
}

#[tokio::test]
async fn the_plugin_registers_both_tools_when_its_config_carries_a_tool_config() {
    isolate_usage_dir();
    let mounted = mount().await;
    let (_user, _project, _fiber) = spawn_skill_plugin(
        &mounted._runtime,
        Some(SkillToolConfig::from_authority(&mounted.authority)),
        None,
    )
    .await;

    // 与直接驱动 `register` 得到的登记一致：登记在宿主签发的根 scope 上，各有
    // 自己的来源标签，`Skill` 可延迟而 `skill_search` 常驻。
    let skill = lookup(&mounted, SKILL_TOOL_NAME);
    let search = lookup(&mounted, SKILL_SEARCH_TOOL_NAME);
    assert_eq!(skill.scope, mounted.authority.root_scope());
    assert_eq!(search.scope, mounted.authority.root_scope());
    assert_eq!(skill.source.as_str(), "skill-tool");
    assert_eq!(search.source.as_str(), "skill-search");
    assert_eq!(skill.effect, ToolEffect::ReadOnly);
    assert_eq!(search.effect, ToolEffect::ReadOnly);
    assert_eq!(
        skill.schema.description,
        codeagent_plugin_skill_management::describe()
    );
    assert_eq!(
        search.schema.input_schema["required"],
        serde_json::json!(["query"])
    );
    assert_eq!(listed_names(&mounted), [SKILL_SEARCH_TOOL_NAME.to_owned()]);
    assert_eq!(deferrable_names(&mounted), [SKILL_TOOL_NAME.to_owned()]);
}

#[tokio::test]
async fn without_a_tool_config_the_plugin_registers_no_tool() {
    isolate_usage_dir();
    let mounted = mount().await;
    let (_user, _project, _fiber) = spawn_skill_plugin(&mounted._runtime, None, None).await;
    for name in [SKILL_TOOL_NAME, SKILL_SEARCH_TOOL_NAME] {
        assert!(
            mounted
                .runtime
                .lookup(&ToolName::new(name).unwrap(), &mounted.access)
                .unwrap()
                .is_none(),
            "{name} must not be registered"
        );
    }
    assert!(listed_names(&mounted).is_empty());
}

#[tokio::test]
async fn without_a_tool_runtime_the_plugin_still_publishes_its_catalog() {
    isolate_usage_dir();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    // 配置要求登记工具，但这个进程没有挂载工具运行时。
    let (_user, _project, fiber) = spawn_skill_plugin(
        &runtime,
        Some(SkillToolConfig::from_authority(&ToolAuthority::new())),
        None,
    )
    .await;
    assert!(
        runtime
            .context()
            .reflect()
            .get::<SkillCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .is_some(),
        "the catalogue is published all the same"
    );
    fiber.dispose().await.unwrap();
}

/// 写入一个命令文件。
fn write_command(root: &std::path::Path, name: &str, description: &str, body: &str) {
    std::fs::write(
        root.join(format!("{name}.md")),
        format!("---\ndescription: {description}\n---\n{body}\n"),
    )
    .unwrap();
}

/// 让会话发现 `Skill` 工具。`Skill` 可延迟：会话先发现它才能调用，模型经
/// `ToolSearch` 做的也是这一步。
fn discover_skill_tool(mounted: &Mounted) {
    mounted
        .discovery
        .discover_for_session(
            &core_contracts::SessionId::new("session"),
            &std::collections::BTreeSet::from([ToolName::new(SKILL_TOOL_NAME).unwrap()]),
            &mounted.access,
        )
        .unwrap();
}

/// 稍后挂载、只发布一个命令目录的插件。合并前命令插件晚于技能插件挂载；现在
/// 命令目录默认由技能插件自己发布，这里用它代替，验证命令配置为空的技能插件
/// 上，两个工具在调用时查找别的插件发布的命令目录。
struct LateCommandCatalog;

impl Plugin for LateCommandCatalog {
    type Config = CommandCatalogService;
    type Input = CommandCatalogService;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.late-command-catalog"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(std::sync::Arc::new(config.clone()))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn the_registered_tools_use_the_command_catalog_the_plugin_publishes() {
    isolate_usage_dir();
    let mounted = mount().await;
    let commands = tempfile::TempDir::new().unwrap();
    write_command(commands.path(), "own", "An own command", "OWN COMMAND");
    let (_user, _project, _fiber) = spawn_skill_plugin(
        &mounted._runtime,
        Some(SkillToolConfig::from_authority(&mounted.authority)),
        Some(commands.path()),
    )
    .await;

    // 命令目录与技能目录由同一个插件发布：两个工具直接拿到它，搜得到也加载得了。
    let found = call_tool(
        &mounted,
        SKILL_SEARCH_TOOL_NAME,
        serde_json::json!({ "query": "select:own" }),
    )
    .await;
    assert!(found.contains("- own: An own command"), "{found}");
    discover_skill_tool(&mounted);
    assert_eq!(
        call_tool(
            &mounted,
            SKILL_TOOL_NAME,
            serde_json::json!({ "name": "own" })
        )
        .await,
        "OWN COMMAND"
    );
}

#[tokio::test]
async fn the_registered_tools_serve_a_command_catalog_published_after_the_plugin() {
    isolate_usage_dir();
    let mounted = mount().await;
    let (_user, project, _fiber) = spawn_skill_plugin(
        &mounted._runtime,
        Some(SkillToolConfig::from_authority(&mounted.authority)),
        None,
    )
    .await;
    // 命令目录晚于技能插件挂载，在那之前搜不到任何命令。
    let query = serde_json::json!({ "query": "select:late" });
    assert_eq!(
        call_tool(&mounted, SKILL_SEARCH_TOOL_NAME, query.clone()).await,
        "No matching skills found."
    );

    let commands = tempfile::TempDir::new().unwrap();
    write_command(commands.path(), "late", "A late command", "LATE COMMAND");
    let catalog = CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(commands.path(), project.path())).unwrap(),
    );
    mounted
        ._runtime
        .context()
        .spawn(PreparedPlugin::prepare(LateCommandCatalog, catalog).unwrap())
        .await
        .unwrap();

    // 两个工具在调用时查找命令目录：它发布之后，不用重新登记就能搜到并加载它。
    let found = call_tool(&mounted, SKILL_SEARCH_TOOL_NAME, query).await;
    assert!(found.contains("- late: A late command"), "{found}");
    discover_skill_tool(&mounted);
    assert_eq!(
        call_tool(
            &mounted,
            SKILL_TOOL_NAME,
            serde_json::json!({ "name": "late" })
        )
        .await,
        "LATE COMMAND"
    );
}
