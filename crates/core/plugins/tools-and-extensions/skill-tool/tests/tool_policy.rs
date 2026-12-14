//! 技能执行期间的模型工具限制：模型通过 Skill 工具加载的路径。
//!
//! 模型加载一个声明了 `disallowed-tools` 的技能之后，这一次运行余下的请求
//! 里，发给模型的工具清单不包含这些工具。测试像对话运行时一样发布“模型请求
//! 提交之前”的事件，查看监听方改写后的工具清单。

use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLlmOptions, LoopLlmRequestPreArgs, LoopLlmRequestPreOutput, LoopLlmRequestPreWaterfall,
    LoopLlmRequestView,
};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use codeagent_plugin_skill_tool::{SkillTool, Sources};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, ServiceVisibility,
};
use core_contracts::{RequestId, SessionId, TurnId};
use model_access_contracts::inference::ToolSchema;
use permission_contracts::{
    ApplyRunPermissionRules, RunPermissionRules, RunPermissionRulesService, RunRulesError,
    RunRulesReceipt,
};
use skill_command_contracts::SkillCatalogService;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// The tools the runtime offers to the model before the listener acts.
const TOOLS: [&str; 3] = ["Bash", "PowerShell", "Read"];

fn write_skill(root: &Path, name: &str, frontmatter: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n{frontmatter}---\nUse {name} with care.\n"),
    )
    .unwrap();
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

fn recorded(recorder: &Recorder) -> Vec<RunPermissionRules> {
    recorder.0.lock().unwrap().clone()
}

struct Mounted {
    runtime: Runtime,
    skills: SkillCatalogService,
    // The directory must outlive the test: dropping it deletes the files.
    _directories: (TempDir, TempDir),
}

/// 挂载技能插件。技能插件监听模型请求提交之前的事件。
async fn mount() -> Mounted {
    let skills = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(
        skills.path(),
        "careful",
        "disallowed-tools:\n  - Bash\n  - PowerShell\n",
    );
    write_skill(
        skills.path(),
        "permitted",
        "allowed-tools:\n  - Read\n  - \"Bash(git status)\"\ndisallowed-tools:\n  - Bash\n  - \"Read(secret.txt)\"\n",
    );
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    context
        .spawn(
            PreparedPlugin::prepare(SkillPlugin, SkillConfig::new(skills.path(), project.path()))
                .unwrap(),
        )
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap_or_else(|| panic!("the skill plugin did not publish its service"));
    Mounted {
        runtime,
        skills: catalog.as_ref().clone(),
        _directories: (skills, project),
    }
}

/// 像对话运行时一样，在模型请求提交之前发布事件，返回最终发给模型的工具。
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
    let output = mounted
        .runtime
        .context()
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
async fn a_skill_loaded_by_the_model_withholds_its_tools_for_the_rest_of_the_run() {
    let mounted = mount().await;
    let tool = SkillTool::new(Sources {
        skills: Some(mounted.skills.clone()),
        commands: None,
        registry: None,
    });
    // The run makes a request and then loads the skill.
    assert_eq!(
        tools_of_the_request(&mounted, "model-path", "run-1").await,
        TOOLS
    );
    let loaded = tool
        .load(
            &serde_json::json!({ "name": "careful" }),
            Some("model-path"),
        )
        .unwrap();
    assert_eq!(loaded.disallowed_tools, ["Bash", "PowerShell"]);
    assert_eq!(
        tools_of_the_request(&mounted, "model-path", "run-1").await,
        ["Read"]
    );
    // The next run is not following the skill any more.
    assert_eq!(
        tools_of_the_request(&mounted, "model-path", "run-2").await,
        TOOLS
    );
    drop(mounted.runtime);
}

#[tokio::test]
async fn loading_without_a_session_withholds_nothing() {
    let mounted = mount().await;
    let tool = SkillTool::new(Sources {
        skills: Some(mounted.skills.clone()),
        commands: None,
        registry: None,
    });
    tool.load(&serde_json::json!({ "name": "careful" }), None)
        .unwrap();
    assert_eq!(
        tools_of_the_request(&mounted, "no-session", "run-1").await,
        TOOLS
    );
    drop(mounted.runtime);
}

#[tokio::test]
async fn loading_by_the_model_registers_the_tool_rules_on_the_current_run() {
    let mounted = mount().await;
    let recorder = Recorder::default();
    publish(&mounted.runtime, recorder.clone()).await;
    let tool = SkillTool::new(Sources {
        skills: Some(mounted.skills.clone()),
        commands: None,
        registry: None,
    })
    .with_run_rules(Some(mounted.runtime.context()));
    let loaded = tool
        .load(
            &serde_json::json!({ "name": "permitted" }),
            Some("model-rules"),
        )
        .unwrap();
    tool.register_run_rules(&loaded, Some("model-rules"), Some("run-1"))
        .await;
    // Everything allowed is handed over; of the disallowed entries only the one
    // with an argument condition is, because the bare name left the tool list.
    assert_eq!(
        recorded(&recorder),
        vec![RunPermissionRules {
            session: "model-rules".to_owned(),
            run: "run-1".to_owned(),
            allow: vec!["Read".to_owned(), "Bash(git status)".to_owned()],
            deny: vec!["Read(secret.txt)".to_owned()],
        }]
    );
}

#[tokio::test]
async fn nothing_is_registered_without_a_session_or_a_run() {
    let mounted = mount().await;
    let recorder = Recorder::default();
    publish(&mounted.runtime, recorder.clone()).await;
    let tool = SkillTool::new(Sources {
        skills: Some(mounted.skills.clone()),
        commands: None,
        registry: None,
    })
    .with_run_rules(Some(mounted.runtime.context()));
    let arguments = serde_json::json!({ "name": "permitted" });
    let loaded = tool.load(&arguments, None).unwrap();
    tool.register_run_rules(&loaded, None, Some("run-1")).await;
    let loaded = tool.load(&arguments, Some("model-rules")).unwrap();
    tool.register_run_rules(&loaded, Some("model-rules"), None)
        .await;
    assert!(recorded(&recorder).is_empty());
}
