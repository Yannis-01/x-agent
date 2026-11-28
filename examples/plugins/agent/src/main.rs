use codeagent_tutorial_agent::{
    Agent, AgentPlugin, Interaction, InteractionPlugin, Message, Model, Publish, RemoteModel,
    Session, SkillCatalog, ToolsPlugin, TurnResult, Workspace,
};
use cordis_rs::{FiberState, PreparedPlugin, Runtime};
use std::io::{self, Write};
use tokio::runtime::Handle;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1).peekable();
    let usage = "usage: codeagent-tutorial-agent [--token <TOKEN> | --mock] [--interactive] [--allow-host-bash] [-p <PROMPT> | --check-model]";
    let mut token = None;
    let mut prompt = None;
    let mut mock = false;
    let mut check = false;
    let mut interactive = false;
    let mut host_bash = false;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--token" if token.is_none() => {
                token = Some(
                    args.next_if(|value| !value.starts_with('-') && !value.trim().is_empty())
                        .ok_or("--token requires a token")?,
                );
            }
            "-p" | "--prompt" if prompt.is_none() => {
                prompt = Some(
                    args.next_if(|value| {
                        !matches!(
                            value.as_str(),
                            "--token"
                                | "--mock"
                                | "--check-model"
                                | "--allow-host-bash"
                                | "--interactive"
                                | "-i"
                                | "-p"
                                | "--prompt"
                        ) && !value.trim().is_empty()
                    })
                    .ok_or("-p requires a non-empty prompt")?,
                );
            }
            "--allow-host-bash" if !host_bash => host_bash = true,
            "--interactive" | "-i" if !interactive => interactive = true,
            "--mock" if !mock => mock = true,
            "--check-model" if !check => check = true,
            _ => return Err(usage.into()),
        }
    }
    if (mock && (check || token.is_some()))
        || (check && (prompt.is_some() || interactive || host_bash))
    {
        return Err(usage.into());
    }
    let model = if mock {
        Model::mock()
    } else {
        let remote = match token {
            Some(token) => RemoteModel::with_token(&token)?,
            None => RemoteModel::from_env()?,
        };
        if check {
            remote.check().await?;
            println!("Model check passed (Responses API without tools).");
            return Ok(());
        }
        Model::remote(remote)
    };
    let task = prompt.as_deref().unwrap_or(
        "Find the TODO marker in notes.txt, edit it to DONE, and read the file again to verify.",
    );
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let agent = ctx.spawn(PreparedPlugin::prepare(AgentPlugin, ())?).await?;
    assert_eq!(agent.ready().await?.state, FiberState::Pending);

    let demo = Workspace::demo()?;
    let demo = if host_bash {
        eprintln!("Warning: host Bash is enabled without a sandbox.");
        demo.with_host_bash()
    } else {
        demo
    };
    let workspace = ctx
        .spawn(PreparedPlugin::prepare(Publish::default(), demo)?)
        .await?;
    let skills = ctx
        .spawn(PreparedPlugin::prepare(
            Publish::default(),
            SkillCatalog::demo(),
        )?)
        .await?;
    let model = ctx
        .spawn(PreparedPlugin::prepare(Publish::default(), model)?)
        .await?;
    let tools = ctx.spawn(PreparedPlugin::prepare(ToolsPlugin, ())?).await?;
    assert_eq!(agent.ready().await?.state, FiberState::Active);

    let (outcome, interaction) = if interactive {
        let plugin = ctx
            .spawn(PreparedPlugin::prepare(InteractionPlugin, ())?)
            .await?;
        assert_eq!(plugin.ready().await?.state, FiberState::Active);
        let mut session = ctx.lookup_service::<Interaction>()?.session();
        (chat(&mut session, prompt.as_deref()).await, Some(plugin))
    } else {
        (
            ctx.lookup_service::<Agent>()?
                .run(task, 8)
                .await
                .map(print_turn),
            None,
        )
    };
    if let Some(plugin) = interaction {
        plugin.dispose().await?;
    }
    for fiber in [agent, tools, model, skills, workspace] {
        fiber.dispose().await?;
    }
    Ok(outcome?)
}

async fn chat(session: &mut Session, first: Option<&str>) -> io::Result<()> {
    println!("Interactive mode. /reset clears history; /exit or EOF exits.");
    if let Some(first) = first {
        send(session, first).await;
    }
    loop {
        print!("you> ");
        io::stdout().flush()?;
        let (count, line) = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            io::stdin().read_line(&mut line).map(|count| (count, line))
        })
        .await
        .map_err(io::Error::other)??;
        if count == 0 {
            println!();
            return Ok(());
        }
        match line.trim() {
            "/exit" => return Ok(()),
            "/reset" => {
                session.reset();
                println!("Conversation history cleared.");
            }
            "" => {}
            task => send(session, task).await,
        }
    }
}

async fn send(session: &mut Session, task: &str) {
    match session.send(task).await {
        Ok(turn) => print_turn(turn),
        Err(error) => eprintln!("error: {error}"),
    }
}

fn print_turn(turn: TurnResult) {
    for message in turn.messages {
        match message {
            Message::Skill { name, .. } => println!("skill: {name}"),
            Message::Call { id, tool } => println!("call {id}: {tool:?}"),
            Message::Result { id, outcome } => println!("result {id}: {outcome:?}"),
            _ => {}
        }
    }
    println!("final: {}", turn.answer);
}
