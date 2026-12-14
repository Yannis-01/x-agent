//! 技能执行期间的模型工具限制：用户用斜杠命令调用的路径。
//!
//! 技能的文件头写上 `disallowed-tools` 之后，用户输入 `/名称` 时正文作为新的
//! 一次运行提交，那一次运行里发给模型的工具清单不包含这些工具。测试像对话
//! 运行时一样发布“模型请求提交之前”的事件，查看监听方改写后的工具清单。

use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLlmOptions, LoopLlmRequestPreArgs, LoopLlmRequestPreOutput, LoopLlmRequestPreWaterfall,
    LoopLlmRequestView,
};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    CallbackError, Context, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime,
    ServiceVisibility,
};
use core_contracts::{CancellationToken, RequestId, SessionId, TurnId};
use model_access_contracts::inference::ToolSchema;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandRegistryService, SlashCommandResult,
};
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
