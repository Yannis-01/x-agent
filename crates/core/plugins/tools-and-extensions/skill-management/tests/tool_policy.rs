//! 技能执行期间的模型工具限制：用户用斜杠命令调用的路径。
//!
//! 技能的文件头写上 `disallowed-tools` 之后，用户输入 `/名称` 时正文作为新的
//! 一次运行提交，那一次运行里发给模型的工具清单不包含这些工具。测试像对话
//! 运行时一样发布“模型请求提交之前”的事件，查看监听方改写后的工具清单。

use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentLifecycle, EventEnvelope, LoopStartedEvent, SOURCE,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLlmOptions, LoopLlmRequestPreArgs, LoopLlmRequestPreOutput, LoopLlmRequestPreWaterfall,
    LoopLlmRequestView,
};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use cordis_plugin_sdk::Event;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    CallbackError, Context, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime,
    ServiceVisibility,
};
use core_contracts::{AgentId, CancellationToken, RequestId, SessionId, TurnId};
use model_access_contracts::inference::ToolSchema;
use permission_contracts::{
    ApplyRunPermissionRules, RunPermissionRules, RunPermissionRulesService, RunRulesError,
    RunRulesReceipt,
};
use skill_command_contracts::tool_policy;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandRegistryService, SlashCommandResult,
};
use std::future::Future;
use std::pin::Pin;
use std::{
    convert::Infallible,
    io,
    path::Path,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// The tools the runtime offers to the model before the listener acts.
const TOOLS: [&str; 3] = ["Bash", "PowerShell", "Read"];

/// 技能使用记录写进用户主目录下的全局状态文件。测试把主目录指向一个临时目录。
fn isolate_usage_dir() {
    static DIRECTORY: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    let directory = DIRECTORY.get_or_init(|| tempfile::tempdir().unwrap());
    // SAFETY: these tests all set the same value.
    unsafe {
        std::env::set_var("USERPROFILE", directory.path());
        std::env::set_var("HOME", directory.path());
    }
}

fn write_skill(root: &Path, name: &str, frontmatter: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: {name} description\n{frontmatter}---\nUse {name} with care.\n"
        ),
    )
    .unwrap();
}

/// 对话运行时插件的替身：它只提供自己的上下文，测试从这一个上下文发布
/// “模型请求提交之前”的事件，与运行时的做法相同。
struct Requester;

impl Plugin for Requester {
    type Config = Arc<Mutex<Option<Context>>>;
    type Input = Arc<Mutex<Option<Context>>>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.model-request"
    }

    fn prepare(&self, slot: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(slot)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, slot: &Self::Input) -> Result<(), io::Error> {
        *slot.lock().unwrap() = Some(context.context().clone());
        Ok(())
    }
}

/// A stand-in for the permission plugin that records the rules it is handed.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<RunPermissionRules>>>);

impl ApplyRunPermissionRules for Recorder {
    fn apply_run_permission_rules<'a>(
        &'a self,
        rules: RunPermissionRules,
    ) -> Pin<Box<dyn Future<Output = Result<RunRulesReceipt, RunRulesError>> + Send + 'a>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(rules);
            Ok(RunRulesReceipt {
                applied: 1,
                skipped: 0,
            })
        })
    }
}

/// A plugin that publishes the stand-in as the permission module's service.
struct Publisher;

impl Plugin for Publisher {
    type Config = Recorder;
    type Input = Recorder;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.run-rules"
    }

    fn prepare(&self, recorder: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(recorder)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        recorder: &Self::Input,
    ) -> Result<(), io::Error> {
        context
            .provide(Arc::new(RunPermissionRulesService::new(Arc::new(
                recorder.clone(),
            ))))
            .map_err(io::Error::other)
            .map(|_| ())
    }
}

async fn publish(runtime: &Runtime, recorder: Recorder) {
    runtime
        .context()
        .spawn(PreparedPlugin::prepare(Publisher, recorder).unwrap())
        .await
        .unwrap();
}

/// The rules recorded so far, after giving the listeners a moment to run.
async fn settled(recorder: &Recorder) -> Vec<RunPermissionRules> {
    for _ in 0..40 {
        if !recorder.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    recorded(recorder)
}

fn recorded(recorder: &Recorder) -> Vec<RunPermissionRules> {
    recorder.0.lock().unwrap().clone()
}

struct Mounted {
    runtime: Runtime,
    slash: Arc<SlashCommandRegistryService>,
    /// The context of the stand-in for the runtime plugin.
    requester: Arc<Mutex<Option<Context>>>,
    // The directories must outlive the test: dropping them deletes the files.
    _directories: (TempDir, TempDir),
}

/// 挂载运行时插件的替身、斜杠命令注册表和技能插件。技能插件监听模型请求
/// 提交之前的事件。
async fn mount() -> Mounted {
    isolate_usage_dir();
    let skills = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(
        skills.path(),
        "careful",
        "disallowed-tools:\n  - Bash\n  - PowerShell\n",
    );
    write_skill(skills.path(), "plain", "");
    write_skill(
        skills.path(),
        "permitted",
        "allowed-tools:\n  - Read\ndisallowed-tools:\n  - Bash\n  - \"Read(secret.txt)\"\n",
    );
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let requester = Arc::new(Mutex::new(None));
    context
        .spawn(PreparedPlugin::prepare(Requester, Arc::clone(&requester)).unwrap())
        .await
        .unwrap();
    context
        .spawn(
            PreparedPlugin::prepare(codeagent_plugin_slash_command::SlashCommandPlugin, ())
                .unwrap(),
        )
        .await
        .unwrap();
    context
        .spawn(
            PreparedPlugin::prepare(SkillPlugin, SkillConfig::new(skills.path(), project.path()))
                .unwrap(),
        )
        .await
        .unwrap();
    let slash = context
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap_or_else(|| panic!("the slash command plugin did not publish its service"));
    Mounted {
        runtime,
        slash,
        requester,
        _directories: (skills, project),
    }
}

fn slash_context(session: &'static str) -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: Some(session),
        cancellation: CancellationToken::default(),
    }
}

/// 像对话运行时一样，从运行时插件的上下文在模型请求提交之前发布事件，
/// 返回最终发给模型的工具。
async fn tools_of_the_request(mounted: &Mounted, session: &str, run: &str) -> Vec<String> {
    let args = LoopLlmRequestPreArgs {
        session_id: SessionId::new(session),
        run_id: RunId::new(run),
        turn_id: TurnId::new("turn-1"),
        request: LoopLlmRequestView {
            request_id: RequestId::new("request-1"),
            query_source: String::new(),
            model: None,
            system_prompt: Vec::new(),
            messages: Vec::new(),
            tools: TOOLS
                .iter()
                .map(|name| ToolSchema {
                    name: (*name).to_owned(),
                    description: None,
                    input_schema: serde_json::json!({}),
                    cache_control: None,
                    allowed_callers: None,
                    defer_loading: None,
                    eager_input_streaming: None,
                    strict: None,
                })
                .collect(),
            options: LoopLlmOptions::default(),
        },
    };
    let runtime_plugin = mounted.requester.lock().unwrap().clone().unwrap();
    let output = runtime_plugin
        .waterfall::<LoopLlmRequestPreWaterfall, _, _>(args, |args| async move {
            Ok::<_, CallbackError>(LoopLlmRequestPreOutput {
                request: Some(args.request),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    output
        .request
        .unwrap()
        .tools
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect()
}

#[tokio::test]
async fn a_skill_invoked_by_the_user_withholds_its_tools_from_the_next_run() {
    let mounted = mount().await;
    let result = mounted
        .slash
        .dispatch_line("/careful", &slash_context("user-path"))
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Submit("Use careful with care.".to_owned())
    );
    assert_eq!(
        tools_of_the_request(&mounted, "user-path", "run-1").await,
        ["Read"]
    );
    // The request keeps its tools when the run is over.
    assert_eq!(
        tools_of_the_request(&mounted, "user-path", "run-2").await,
        TOOLS
    );
    // Another session is not affected.
    assert_eq!(
        tools_of_the_request(&mounted, "bystander", "run-1").await,
        TOOLS
    );
    drop(mounted.runtime);
}

#[tokio::test]
async fn a_skill_without_the_field_withholds_nothing() {
    let mounted = mount().await;
    mounted
        .slash
        .dispatch_line("/plain", &slash_context("plain-path"))
        .await
        .unwrap();
    assert_eq!(
        tools_of_the_request(&mounted, "plain-path", "run-1").await,
        TOOLS
    );
    drop(mounted.runtime);
}

/// The event the runtime publishes when a run starts.
fn run_started(session: &str, run: &str) -> EventEnvelope<AgentLifecycle> {
    let properties = AgentLifecycle {
        identity: AgentIdentity {
            runtime_id: RuntimeId::new("runtime-1"),
            session_id: SessionId::new(session),
            agent_instance_id: AgentInstanceId::new("instance-1"),
            agent_id: AgentId::new("agent-1"),
            agent_name: "agent".to_owned(),
            agent_type: String::new(),
            source: None,
            main_session_id: SessionId::new(session),
            parent_session_id: None,
            main_agent_id: AgentId::new("agent-1"),
            parent_agent_id: None,
        },
        agent_state: AgentState {
            status: VisibilityStatus::Busy,
            loop_status: LoopStatus::Idle,
            agent_status: AgentStatus::Creating,
        },
        run_id: Some(RunId::new(run)),
        agent_kind: None,
    };
    EventEnvelope::new(
        "event-1",
        LoopStartedEvent::NAME,
        "2026-12-14T00:00:00Z",
        properties,
    )
    .with_source(SOURCE)
    .with_session_id(session)
}

#[tokio::test]
async fn a_skill_invoked_by_the_user_queues_its_tool_rules_for_the_next_run() {
    let mounted = mount().await;
    mounted
        .slash
        .dispatch_line("/permitted", &slash_context("rules-path"))
        .await
        .unwrap();
    let (allow, deny) = tool_policy::take_permission_rules("rules-path", "run-1");
    assert_eq!(allow, ["Read"]);
    assert_eq!(deny, ["Read(secret.txt)"]);
    // The bare disallowed name is still removed from the tool list.
    assert!(tool_policy::disallowed_tools("rules-path", "run-1").contains("Bash"));
}

#[tokio::test]
async fn the_run_started_event_hands_queued_rules_to_the_permission_module() {
    let mounted = mount().await;
    let recorder = Recorder::default();
    publish(&mounted.runtime, recorder.clone()).await;
    mounted
        .slash
        .dispatch_line("/permitted", &slash_context("rules-event"))
        .await
        .unwrap();
    assert!(recorded(&recorder).is_empty());
    mounted
        .runtime
        .context()
        .emit::<LoopStartedEvent>(run_started("rules-event", "run-1"))
        .unwrap();
    assert_eq!(
        settled(&recorder).await,
        vec![RunPermissionRules {
            session: "rules-event".to_owned(),
            run: "run-1".to_owned(),
            allow: vec!["Read".to_owned()],
            deny: vec!["Read(secret.txt)".to_owned()],
        }]
    );
    // The rules were handed over once: the next run of the session gets none.
    mounted
        .runtime
        .context()
        .emit::<LoopStartedEvent>(run_started("rules-event", "run-2"))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(recorded(&recorder).len(), 1);
}
