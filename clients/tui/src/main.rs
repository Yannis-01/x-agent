//! CodeAgent 的逐行终端客户端。

mod command;
mod inbox_poll;
mod maintenance;
#[cfg(test)]
#[path = "../tests/unit/tests/notification.rs"]
mod notification_tests;
mod screen;
mod status;
mod stream;

use command::{Command, Startup};
use core_contracts::SessionId;
use core_sdk::{
    Client, ClientError,
    feature_flags::{ClientFeatureFlags, ClientType},
};
use screen::Screen;
use std::{
    env,
    error::Error,
    io::{self, BufRead, Write},
    net::SocketAddr,
    process::ExitCode,
};
use stream::{Follower, Update};
use tokio::sync::mpsc;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const INPUT_HELP: &str = "输入文字以提交。/status 查看状态，/cancel <Turn ID> 取消，\n\
/resume <Turn ID> 恢复，/message <消息 ID> 读取答复，/quit 退出。\n\
/archive 归档当前会话，/restore 恢复已归档会话。\n\
/approval 查看审批详情，/approval yes|deny|cancel 提交所显示审批的决定。\n\
/notifications [next] 查看通知，/notification-read <通知 ID> 确认已读。\n\
/artifacts [next] 查看当前会话产物标识和摘要。\n\
以 // 开头可提交以 / 开头的文字。";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", screen::safe_line(&error.to_string()));
            ExitCode::FAILURE
        }
    }
}

async fn run(args: &[String]) -> Result<()> {
    let startup = Startup::parse(args)?;
    if matches!(startup, Startup::Help) {
        println!(
            "codeagent-tui new <工作区> <配置> <标题>\n\
             codeagent-tui open <会话 ID>\n\
             codeagent-tui maintenance\n\n{INPUT_HELP}\n\n\
             CODEAGENT_ADDRESS 默认 127.0.0.1:8765。\n\
             普通令牌由启动器传入 CODEAGENT_BEARER_TOKEN，或从系统凭据库读取。\n\
             维护入口使用系统凭据库中的短期维护凭据。"
        );
        return Ok(());
    }
    let address: SocketAddr = env::var("CODEAGENT_ADDRESS")
        .unwrap_or_else(|_| "127.0.0.1:8765".into())
        .parse()?;
    if matches!(startup, Startup::Maintenance) {
        return maintenance::interact(&mut read_input(), &mut io::stdout(), || {
            maintenance::connect(address)
        })
        .await;
    }
    let client = stream::connect_ordinary(address).await?;
    let flags = ClientFeatureFlags::start(ClientType::Cli, env!("CARGO_PKG_VERSION"));
    let result = run_session(startup, address, client, &flags).await;
    flags.shutdown().await;
    result
}

async fn run_session(
    startup: Startup,
    address: SocketAddr,
    client: Client,
    flags: &ClientFeatureFlags,
) -> Result<()> {
    let follower = Follower::new(client.clone())?;
    let session: SessionId = match startup {
        Startup::New(input) => client.create_session(&input).await?.session_id.into(),
        Startup::Open(session) => session,
        Startup::Help | Startup::Maintenance => unreachable!(),
    };
    flags.set_session(&session);
    let mut screen = Screen::new(session.clone(), io::stdout());
    screen.line(&format!("会话 {}", screen::safe_line(session.as_str())))?;
    let resumed = match follower.open(&session).await {
        Ok(Some(resumed)) => resumed,
        Ok(None) => return Ok(screen.session_recovery_required()?),
        Err(error) if stream::is_session_recovery_required(&error) => {
            return Ok(screen.session_recovery_required()?);
        }
        Err(error) => return Err(error.into()),
    };
    screen.line(INPUT_HELP)?;
    screen.flush()?;
    screen.restore(&client, &resumed.snapshot).await?;
    screen.line("已订阅。")?;
    screen.flush()?;

    let mut input = read_input();
    let (updates, mut events) = mpsc::channel(32);
    let watcher = tokio::spawn(follower.follow(
        session,
        resumed.subscription,
        updates,
        move || stream::connect_ordinary(address),
    ));
    let result = interact(client, &mut screen, &mut input, &mut events).await;
    watcher.abort();
    result
}

async fn interact(
    client: Client,
    screen: &mut Screen<impl Write>,
    input: &mut mpsc::Receiver<io::Result<String>>,
    events: &mut mpsc::Receiver<Update>,
) -> Result<()> {
    let mut notifications = start_inbox(&client);
    let mut client = Some(client);
    loop {
        tokio::select! {
            update = async {
                match &mut notifications {
                    Some(receiver) => receiver.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match update {
                    Some(update) => observe_inbox_update(screen, update)?,
                    None => notifications = None,
                }
            },
            line = input.recv() => {
                let Some(line) = line else { return Ok(()) };
                // 状态和输入同时可读时，先处理已经到达的状态，避免派发缓存命令。
                if let Some(update) = notifications.as_mut().and_then(|inbox| inbox.try_recv().ok()) {
                    observe_inbox_update(screen, update)?;
                }
                if !screen.in_maintenance() {
                    match Command::parse(&line?) {
                        Ok(Command::Quit) => return Ok(()),
                        Ok(Command::Help) => screen.line(INPUT_HELP)?,
                        Ok(command) => {
                            let Some(client) = client.as_ref() else {
                                screen.line("正在重新认证。请在重新订阅后重试命令。")?;
                                screen.flush()?;
                                continue;
                            };
                            if let Err(error) = command.execute(client, screen).await {
                                if error.downcast_ref::<ClientError>().is_some_and(stream::is_session_recovery_required) {
                                    return Ok(screen.session_recovery_required()?);
                                }
                                screen.line(&format!("命令失败。{}", screen::safe_line(&error.to_string())))?;
                            }
                        }
                        Err(error) => screen.line(error)?,
                    }
                }
            }
            update = events.recv() => match update {
                Some(Update::Event(event)) => {
                    if let Some(client) = client.as_ref() {
                        screen.event(client, event).await?;
                    }
                }
                Some(Update::Retry) => {
                    // 命令与通知停止使用旧凭据。用户重新查看后才可确认缓存相关操作。
                    client = None;
                    notifications = None;
                    screen.clear_connection_pins();
                    screen.clear_live()?;
                    screen.line("事件连接中断，正在重连。")?;
                }
                Some(Update::RecoveryRequired) => return Ok(screen.session_recovery_required()?),
                Some(Update::Reconnected { client: refreshed, snapshot, reset_projection }) => {
                    if reset_projection {
                        screen.restore(&refreshed, &snapshot).await?;
                    } else {
                        // 已验证的会话版本先于旧游标的回放生效。
                        screen.observe_session_snapshot(&snapshot);
                    }
                    notifications = start_inbox(&refreshed);
                    client = Some(*refreshed);
                    screen.line("已重新订阅。")?;
                }
                Some(Update::Failed(error)) => {
                    screen.clear_live()?;
                    screen.flush()?;
                    return Err(error.into());
                }
                None => {
                    screen.clear_live()?;
                    screen.flush()?;
                    return Err("事件订阅已停止。".into());
                }
            },
        }
        if screen.in_maintenance() {
            // 退出普通会话，随后释放事件订阅及业务缓存。维护入口独立认证。
            screen.clear_live()?;
            screen.line("会话连接已结束。使用 codeagent-tui maintenance 查看维护告警。")?;
            screen.flush()?;
            return Ok(());
        }
        screen.flush()?;
    }
}

fn start_inbox(client: &Client) -> Option<mpsc::Receiver<inbox_poll::Update>> {
    client
        .capabilities()
        .features
        .iter()
        .any(|feature| feature == "notification_inbox")
        .then(|| inbox_poll::start(client.clone()))
}

fn observe_inbox_update(
    screen: &mut Screen<impl Write>,
    update: inbox_poll::Update,
) -> io::Result<()> {
    if let Some(status) = update.status {
        screen.observe_service_status(status)?;
    }
    if !screen.in_maintenance()
        && let Some(notices) = update.notices
    {
        screen.observe_notifications(notices)?;
    }
    Ok(())
}

fn read_input() -> mpsc::Receiver<io::Result<String>> {
    let (send, receive) = mpsc::channel(8);
    // 普通终端使用系统行编辑。独立线程允许退出时停止等待下一行。
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let failed = line.is_err();
            if send.blocking_send(line).is_err() || failed {
                break;
            }
        }
    });
    receive
}
