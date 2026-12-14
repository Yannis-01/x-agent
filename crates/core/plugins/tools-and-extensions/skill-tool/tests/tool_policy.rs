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
use cordis_plugin_sdk::{CallbackError, PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::{RequestId, SessionId, TurnId};
use model_access_contracts::inference::ToolSchema;
use skill_command_contracts::SkillCatalogService;
use std::path::Path;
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
