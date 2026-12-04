//! CodeAgent 的逐行终端客户端。

mod command;
mod inbox_poll;
mod maintenance;
#[cfg(test)]
#[path = "../tests/unit/tests/notification.rs"]
mod notification_tests;
mod product_update;
#[cfg(test)]
#[path = "../tests/unit/tests/product_update.rs"]
mod product_update_tests;
mod screen;
mod status;
mod stream;

use command::{Command, Startup};
use core_contracts::SessionId;
use core_sdk::{Client, ClientError};
use product_update::{POLL_INTERVAL, Updates, background_check_with_admission};
use screen::Screen;
use std::{
    env,
    error::Error,
    io::{self, BufRead, Write},
    net::SocketAddr,
    process::ExitCode,
};
use stream::{Follower, Update};
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, MissedTickBehavior, interval_at},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const INPUT_HELP: &str = "输入文字以提交。/status 查看状态，/cancel <Turn ID> 取消，\n\
/resume <Turn ID> 恢复，/message <消息 ID> 读取答复，/quit 退出。\n\
/archive 归档当前会话，/restore 恢复已归档会话。\n\
/approval 查看审批详情，/approval yes|deny|cancel 提交所显示审批的决定。\n\
/notifications [next] 查看通知，/notification-read <通知 ID> 确认已读。\n\
/update 确认更新，/update check 查新，/update prepare 暂存更新，\n\
/update --force 或 /update apply 直接安装可选更新。\n\
/artifacts [next] 查看当前会话产物标识和摘要。\n\
以 // 开头可提交以 / 开头的文字。";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match run(&args).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{}", screen::safe_line(&error.to_string()));
            ExitCode::FAILURE
        }
    }
}

async fn run(args: &[String]) -> Result<ExitCode> {
    let startup = match Startup::parse(args)? {
        Startup::Interactive => match welcome()? {
            Some(startup) => startup,
            None => return Ok(ExitCode::SUCCESS),
        },
        startup => startup,
    };
    if matches!(startup, Startup::Help) {
        println!(
            "codeagent-tui\n\
             codeagent-tui new <工作区> <配置> <标题>\n\
             codeagent-tui open <会话 ID>\n\
             codeagent-tui maintenance\n\n{INPUT_HELP}\n\n\
             CODEAGENT_ADDRESS 默认 127.0.0.1:8765。\n\
             普通令牌由启动器传入 CODEAGENT_BEARER_TOKEN，或从系统凭据库读取。\n\
             维护入口使用系统凭据库中的短期维护凭据。"
        );
        return Ok(ExitCode::SUCCESS);
    }
    let address: SocketAddr = env::var("CODEAGENT_ADDRESS")
        .unwrap_or_else(|_| "127.0.0.1:8765".into())
        .parse()?;
    if matches!(startup, Startup::Maintenance) {
        maintenance::interact(&mut read_input(), &mut io::stdout(), || {
            maintenance::connect(address)
        })
        .await?;
        return Ok(ExitCode::SUCCESS);
    }
    let client = stream::connect_ordinary(address).await?;
    let mut input = read_input();
    let mut terminal = io::stdout();
    let mut product_updates = Updates::default();
    if let Some(code) = product_updates
        .enter(&client, &mut terminal, &mut input)
        .await?
    {
        return Ok(code);
    }
    let follower = Follower::new(client.clone())?;
    let session: SessionId = match startup {
        Startup::New(input) => client.create_session(&input).await?.session_id.into(),
        Startup::Open(session) => session,
        Startup::Interactive | Startup::Help | Startup::Maintenance => unreachable!(),
    };
    let mut screen = Screen::new(session.clone(), terminal);
    screen.line(&format!("会话 {}", screen::safe_line(session.as_str())))?;
    let resumed = match follower.open(&session).await {
        Ok(Some(resumed)) => resumed,
        Ok(None) => {
            screen.session_recovery_required()?;
            return Ok(ExitCode::SUCCESS);
        }
        Err(error) if stream::is_session_recovery_required(&error) => {
            screen.session_recovery_required()?;
            return Ok(ExitCode::SUCCESS);
        }
        Err(error) => return Err(error.into()),
    };
    screen.line(INPUT_HELP)?;
    screen.flush()?;
    screen.restore(&client, &resumed.snapshot).await?;
    screen.line("已订阅。")?;
    screen.flush()?;

    let (updates, mut events) = mpsc::channel(32);
    let watcher = tokio::spawn(follower.follow(
        session,
        resumed.subscription,
        updates,
        move || stream::connect_ordinary(address),
    ));
    let result = interact(
        client,
        &mut screen,
        &mut input,
        &mut events,
        product_updates,
    )
    .await;
    watcher.abort();
    result
}

fn welcome() -> Result<Option<Startup>> {
    let mut output = io::stdout().lock();
    let mut input = io::stdin().lock();
    let mut line = String::new();
    writeln!(output, "CodeAgent")?;
    loop {
        writeln!(output, "按 Enter 新建会话，输入 /quit 退出。")?;
        output.flush()?;
        line.clear();
        if input.read_line(&mut line)? == 0 || line.trim() == "/quit" {
            return Ok(None);
        }
        if line.trim().is_empty() {
            return Startup::new_session("workspace-local", "config-default", "终端会话").map(Some);
        }
    }
}

async fn interact(
    client: Client,
    screen: &mut Screen<impl Write>,
    input: &mut mpsc::Receiver<io::Result<String>>,
    events: &mut mpsc::Receiver<Update>,
    mut product_updates: Updates,
) -> Result<ExitCode> {
    let mut notifications = start_inbox(&client);
    let mut update_check = None::<std::pin::Pin<Box<_>>>;
    let mut admission_pending = false;
    let mut admission_ready = None::<std::sync::Arc<Notify>>;
    let mut version_poll = interval_at(Instant::now() + POLL_INTERVAL, POLL_INTERVAL);
    version_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut client = Some(client);
    loop {
        tokio::select! {
            _ = version_poll.tick(), if update_check.is_none() && !product_updates.has_dialog() && client.is_some() => {
                update_check = client.as_ref().and_then(|client| background_check_with_admission(client, false, None)).map(Box::pin);
            }
            check = async {
                match &mut update_check {
                    Some(check) => check.await,
                    None => std::future::pending().await,
                }
            } => {
                update_check = None;
                if let Some(exit) = product_updates.observe(check, screen.output_mut())? {
                    return Ok(exit);
                }
            }
            _ = async {
                match &mut admission_ready {
                    Some(ready) => ready.notified().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                admission_pending = false;
                admission_ready = None;
            }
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
                let Some(line) = line else { return Ok(product_updates.exit_code()) };
                // 状态和输入同时可读时，先处理已经到达的状态，避免派发缓存命令。
                if let Some(update) = notifications.as_mut().and_then(|inbox| inbox.try_recv().ok()) {
                    observe_inbox_update(screen, update)?;
                }
                if !screen.in_maintenance() {
                    let line: String = line?;
                    if admission_pending
                        && !matches!(line.trim(), "/quit" | "2" | "n" | "N" | "\u{1b}")
                    {
                        screen.line("正在检查版本准入，请稍后重试。")?;
                        screen.flush()?;
                        continue;
                    }
                    if product_updates.has_dialog() {
                        if let Some(code) = product_updates.respond(client.as_ref(), screen.output_mut(), &line, input).await? {
                            return Ok(code);
                        }
                        continue;
                    }
                    match Command::parse(&line) {
                        Ok(Command::Quit) => return Ok(ExitCode::SUCCESS),
                        Ok(Command::Help) => screen.line(INPUT_HELP)?,
                        Ok(command) => {
                            let Some(client) = client.as_ref() else {
                                screen.line("正在重新认证。请在重新订阅后重试命令。")?;
                                screen.flush()?;
                                continue;
                            };
                            if admission_pending {
                                screen.line("正在检查版本准入，请稍后重试。")?;
                                screen.flush()?;
                                continue;
                            }
                            let show_staged = matches!(&command, Command::Status);
                            let result = match command {
                                Command::Update(action) => {
                                    update_check = None;
                                    version_poll.reset();
                                    product_updates.execute(action, client, screen.output_mut(), input).await
                                }
                                command => command.execute(client, screen).await.map(|()| None),
                            };
                            match result {
                                Ok(Some(code)) => {
                                    screen.flush()?;
                                    return Ok(code);
                                }
                                Ok(None) if show_staged => product_updates.show_staged(screen.output_mut())?,
                                Ok(None) => {}
                                Err(error) => {
                                    if error.downcast_ref::<ClientError>().is_some_and(stream::is_session_recovery_required) {
                                        screen.session_recovery_required()?;
                                        return Ok(ExitCode::SUCCESS);
                                    }
                                    screen.line(&format!("命令失败。{}", screen::safe_line(&error.to_string())))?;
                                }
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
                    update_check = None;
                    admission_pending = false;
                    admission_ready = None;
                    product_updates.disconnected();
                    screen.clear_connection_pins();
                    screen.clear_live()?;
                    screen.line("事件连接中断，正在重连。")?;
                }
                Some(Update::RecoveryRequired) => {
                    screen.session_recovery_required()?;
                    return Ok(ExitCode::SUCCESS);
                },
                Some(Update::Reconnected { client: refreshed, snapshot, reset_projection }) => {
                    version_poll.reset();
                    if reset_projection {
                        screen.restore(&refreshed, &snapshot).await?;
                    } else {
                        // 已验证的会话版本先于旧游标的回放生效。
                        screen.observe_session_snapshot(&snapshot);
                    }
                    notifications = start_inbox(&refreshed);
                    let ready = std::sync::Arc::new(Notify::new());
                    let reconnect_check =
                        background_check_with_admission(&refreshed, true, Some(ready.clone()));
                    client = Some(*refreshed);
                    screen.line("已重新订阅。")?;
                    if let Some(check) = reconnect_check {
                        admission_pending = true;
                        admission_ready = Some(ready);
                        update_check = Some(Box::pin(check));
                    }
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
            return Ok(ExitCode::SUCCESS);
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
