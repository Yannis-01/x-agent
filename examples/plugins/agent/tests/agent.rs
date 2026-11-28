use codeagent_tutorial_agent::{
    Agent, AgentPlugin, FileTools, Message, Model, Publish, SkillCatalog, ToolCall, ToolsPlugin,
    Workspace,
};
use cordis_rs::{Context, FiberState, PreparedPlugin, Runtime, Service};
use std::{fs, io};
use tokio::runtime::Handle;

async fn publish<T: Service>(ctx: &Context, value: T) -> cordis_rs::FiberHandle {
    ctx.spawn(PreparedPlugin::prepare(Publish::default(), value).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn mock_turn_loads_skill_edits_and_verifies_with_paired_results() {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let agent = ctx
        .spawn(PreparedPlugin::prepare(AgentPlugin, ()).unwrap())
        .await
        .unwrap();
    let tools = ctx
        .spawn(PreparedPlugin::prepare(ToolsPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(agent.ready().await.unwrap().state, FiberState::Pending);
    assert_eq!(tools.ready().await.unwrap().state, FiberState::Pending);
    let workspace = publish(&ctx, Workspace::demo().unwrap()).await;
    let skills = publish(&ctx, SkillCatalog::demo()).await;
    let model = publish(&ctx, Model::mock()).await;
    assert_eq!(agent.ready().await.unwrap().state, FiberState::Active);
    let service = ctx.lookup_service::<Agent>().unwrap();
    assert!(
        service
            .run("edit", 0)
            .await
            .unwrap_err()
            .to_string()
            .contains("budget")
    );
    let inspection = service.run("inspect the note", 8).await.unwrap();
    assert!(!inspection.messages.iter().any(|message| matches!(
        message,
        Message::Skill { .. }
            | Message::Call {
                tool: ToolCall::Edit { .. },
                ..
            }
    )));

    let result = service.run("Find TODO and edit the note", 8).await.unwrap();
    assert!(matches!(result.messages[0], Message::System(_)));
    assert!(matches!(
        result.messages[1],
        Message::Skill {
            name: "safe-edit",
            ..
        }
    ));
    assert!(matches!(result.messages[2], Message::User(_)));
    for (i, pair) in result.messages[3..11].as_chunks::<2>().0.iter().enumerate() {
        assert!(matches!(&pair[0], Message::Call { id, .. } if id == &format!("call-{}", i + 1)));
        assert!(
            matches!(&pair[1], Message::Result { id, outcome: Ok(_) } if id == &format!("call-{}", i + 1))
        );
    }
    assert!(
        matches!(&result.messages[10], Message::Result { outcome: Ok(text), .. } if text == "DONE: review this note.\n")
    );
    assert!(result.answer.contains("verified"));

    workspace.dispose().await.unwrap();
    assert_eq!(agent.ready().await.unwrap().state, FiberState::Pending);
    assert!(ctx.lookup_service::<Agent>().is_err());
    assert_eq!(
        service.run("edit", 8).await.unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    for fiber in [agent, tools, skills, model] {
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn rejects_escaping_paths_missing_matches_and_writes_outside_the_demo() {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let tools = ctx
        .spawn(PreparedPlugin::prepare(ToolsPlugin, ()).unwrap())
        .await
        .unwrap();
    let demo = publish(&ctx, Workspace::demo().unwrap()).await;
    assert_eq!(tools.ready().await.unwrap().state, FiberState::Active);
    let service = ctx.lookup_service::<FileTools>().unwrap();
    let edit = |old: &str| ToolCall::Edit {
        path: "notes.txt".into(),
        old: old.into(),
        new: "DONE".into(),
    };
    assert!(
        service
            .invoke(&ToolCall::Read {
                path: "../notes.txt".into()
            })
            .is_err()
    );
    assert!(service.invoke(&edit("missing")).is_err());
    let bash = |command: &str| ToolCall::Bash {
        command: command.into(),
    };
    assert_eq!(
        service.invoke(&bash("ls; pwd")).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    match service.invoke(&bash("ls")) {
        Ok(output) => assert_eq!(output.trim(), "notes.txt"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => panic!("bash failed: {error}"),
    }
    demo.dispose().await.unwrap();
    assert_eq!(tools.ready().await.unwrap().state, FiberState::Pending);
    assert_eq!(
        service.invoke(&edit("TODO")).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    fs::write(&file, "TODO").unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    fs::write(dir.path().join("nested/item.txt"), "child").unwrap();
    fs::write(dir.path().join(".hidden"), "secret").unwrap();
    let workspace = publish(&ctx, Workspace::read_only(dir.path()).unwrap()).await;
    assert_eq!(tools.ready().await.unwrap().state, FiberState::Active);
    let service = ctx.lookup_service::<FileTools>().unwrap();
    assert_eq!(
        service.invoke(&edit("TODO")).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        service.invoke(&bash("ls")).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(fs::read_to_string(file).unwrap(), "TODO");
    assert_eq!(
        service.invoke(&ToolCall::ListTree).unwrap(),
        ".\n  nested/\n    item.txt\n  notes.txt\n"
    );
    let before = std::time::SystemTime::now();
    let text = service.invoke(&ToolCall::SystemTime).unwrap();
    let stamp = chrono::DateTime::parse_from_rfc3339(&text).unwrap();
    assert!(text.ends_with('Z'));
    assert!(stamp.timestamp() >= chrono::DateTime::<chrono::Utc>::from(before).timestamp());
    assert!(
        stamp.timestamp()
            <= chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp()
    );
    tools.dispose().await.unwrap();
    workspace.dispose().await.unwrap();
}

#[tokio::test]
async fn interaction_waits_for_agent_and_keeps_workspace_across_turns() {
    use codeagent_tutorial_agent::{Interaction, InteractionPlugin};
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let interaction = ctx
        .spawn(PreparedPlugin::prepare(InteractionPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        interaction.ready().await.unwrap().state,
        FiberState::Pending
    );
    let workspace = publish(&ctx, Workspace::demo().unwrap()).await;
    let skills = publish(&ctx, SkillCatalog::demo()).await;
    let model = publish(&ctx, Model::mock()).await;
    let tools = ctx
        .spawn(PreparedPlugin::prepare(ToolsPlugin, ()).unwrap())
        .await
        .unwrap();
    let agent = ctx
        .spawn(PreparedPlugin::prepare(AgentPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(interaction.ready().await.unwrap().state, FiberState::Active);
    let mut session = ctx.lookup_service::<Interaction>().unwrap().session();
    let first = session.send("edit the note").await.unwrap();
    assert!(first.answer.contains("verified"));
    let second = session.send("check the note again").await.unwrap();
    assert_eq!(
        second
            .messages
            .iter()
            .filter(|message| matches!(message, Message::User(_)))
            .count(),
        1
    );
    assert!(second.messages.iter().any(
        |message| matches!(message, Message::Result { outcome: Ok(text), .. } if text.is_empty())
    ));
    session.reset();
    agent.dispose().await.unwrap();
    assert_eq!(
        interaction.ready().await.unwrap().state,
        FiberState::Pending
    );
    assert_eq!(
        session.send("another turn").await.unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    for fiber in [interaction, tools, model, skills, workspace] {
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn host_bash_executes_argv_only_after_opt_in() {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let tools = ctx
        .spawn(PreparedPlugin::prepare(ToolsPlugin, ()).unwrap())
        .await
        .unwrap();
    let call = ToolCall::BashExec {
        command: "printf".into(),
        args: vec!["%s".into(), "literal; echo no".into()],
    };
    let workspace = publish(&ctx, Workspace::demo().unwrap()).await;
    assert_eq!(tools.ready().await.unwrap().state, FiberState::Active);
    assert_eq!(
        ctx.lookup_service::<FileTools>()
            .unwrap()
            .invoke(&call)
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    workspace.dispose().await.unwrap();
    let workspace = publish(&ctx, Workspace::demo().unwrap().with_host_bash()).await;
    assert_eq!(tools.ready().await.unwrap().state, FiberState::Active);
    match ctx.lookup_service::<FileTools>().unwrap().invoke(&call) {
        Ok(output) => assert_eq!(output.lines().last(), Some("literal; echo no")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => panic!("bash failed: {error}"),
    }
    tools.dispose().await.unwrap();
    workspace.dispose().await.unwrap();
}
