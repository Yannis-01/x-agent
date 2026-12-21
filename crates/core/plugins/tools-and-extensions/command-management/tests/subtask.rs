//! 文件头写了 `context: fork` 的命令：用户调用时，正文交给子代理执行，而不是
//! 提交到当前会话。
//!
//! 派发模块用替身代替，它只记录收到的任务。

use codeagent_plugin_command_management::{CommandCatalog, CommandConfig, CommandSlashSync};
use core_contracts::CancellationToken;
use skill_command_contracts::subtask::{Handover, Subtask, SubtaskError, SubtaskRunner};
use skill_command_contracts::{
    CommandCatalogService, SlashCommandContext, SlashCommandRegistryService, SlashCommandResult,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;

/// 命令使用记录写进用户主目录下的全局状态文件。测试把主目录指向一个临时
/// 目录，不改动真实的文件。
fn isolate_usage_dir() {
    static DIRECTORY: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    let directory = DIRECTORY.get_or_init(|| tempfile::tempdir().unwrap());
    // SAFETY: these tests all set the same value.
    unsafe {
        std::env::set_var("USERPROFILE", directory.path());
        std::env::set_var("HOME", directory.path());
    }
}

/// 派发模块的替身：记下收到的任务，返回预设的结果。
struct FakeRunner {
    result: Mutex<Result<Handover, SubtaskError>>,
    calls: Mutex<Vec<(String, Subtask)>>,
}

impl SubtaskRunner for FakeRunner {
    fn run<'a>(
        &'a self,
        session_id: &'a str,
        task: Subtask,
    ) -> Pin<Box<dyn Future<Output = Result<Handover, SubtaskError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((session_id.to_owned(), task));
            self.result.lock().unwrap().clone()
        })
    }
}

struct Mounted {
    registry: Arc<SlashCommandRegistryService>,
    runner: Arc<FakeRunner>,
    // The directories must outlive the test: dropping them deletes the files.
    _directories: (TempDir, TempDir),
    // Dropping the synchroniser unregisters the command.
    _sync: CommandSlashSync,
}

async fn mount(frontmatter: &str, result: Result<Handover, SubtaskError>) -> Mounted {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    std::fs::write(
        user.path().join("release.md"),
        format!("---\ndescription: release description\n{frontmatter}---\nShip it.\n"),
    )
    .unwrap();
    let registry = Arc::new(SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    ));
    let catalog = Arc::new(CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap(),
    ));
    let runner = Arc::new(FakeRunner {
        result: Mutex::new(result),
        calls: Mutex::new(Vec::new()),
    });
    let sync = CommandSlashSync::new().with_subtasks(runner.clone());
    let commands = CommandSlashSync::snapshot(catalog.clone())
        .await
        .expect("the catalogue is readable");
    sync.sync(&registry, &catalog, commands);
    Mounted {
        registry,
        runner,
        _directories: (user, project),
        _sync: sync,
    }
}

fn context(session: Option<&'static str>) -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: session,
        cancellation: CancellationToken::default(),
    }
}

#[tokio::test]
async fn a_forked_command_hands_its_rendered_body_to_a_subagent() {
    let mounted = mount(
        "context: fork\nagent: code-reviewer\nmodel: model-x\n",
        Ok(Handover::Started {
            agent_id: "agent-1".to_owned(),
        }),
    )
    .await;
    let result = mounted
        .registry
        .dispatch_line("/release", &context(Some("forked-command")))
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Text(
            "“release”已交给子代理在后台执行，完成后结果会回到这个会话。".to_owned()
        )
    );
    let calls = mounted.runner.calls.lock().unwrap();
    assert_eq!(
        calls.as_slice(),
        [(
            "forked-command".to_owned(),
            Subtask {
                name: "release".to_owned(),
                description: "release description".to_owned(),
                prompt: "Ship it.".to_owned(),
                agent_type: Some("code-reviewer".to_owned()),
                model: Some("model-x".to_owned()),
            }
        )]
    );
}

#[tokio::test]
async fn without_a_session_a_forked_command_runs_in_the_conversation() {
    let mounted = mount("context: fork\n", Ok(Handover::Finished)).await;
    let result = mounted
        .registry
        .dispatch_line("/release", &context(None))
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Submit(
            "（说明：这个命令设置为由子代理执行，但这次调用没有对应的会话，改为在当前对话中执行。）\n\nShip it.".to_owned()
        )
    );
    assert!(mounted.runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_refusal_is_shown_to_the_user() {
    let mounted = mount(
        "context: fork\n",
        Err(SubtaskError::Rejected(
            "the agent type is unknown".to_owned(),
        )),
    )
    .await;
    let result = mounted
        .registry
        .dispatch_line("/release", &context(Some("refused-command")))
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Text(
            "无法把“release”交给子代理执行：the subagent could not be started: the agent type is unknown。".to_owned()
        )
    );
}

#[tokio::test]
async fn a_command_without_fork_is_submitted_as_before() {
    let mounted = mount(
        "",
        Ok(Handover::Started {
            agent_id: String::new(),
        }),
    )
    .await;
    let result = mounted
        .registry
        .dispatch_line("/release", &context(Some("inline-command")))
        .await
        .unwrap();
    assert_eq!(result, SlashCommandResult::Submit("Ship it.".to_owned()));
    assert!(mounted.runner.calls.lock().unwrap().is_empty());
}
