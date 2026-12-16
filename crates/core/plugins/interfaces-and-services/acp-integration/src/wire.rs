//! Full-duplex JSON-RPC. Keep reading while a prompt waits for an IDE decision.
use crate::agent::Agent;
use core_runtime_services::acp::AcpCancellation as Cancellation;
use core_runtime_services::acp::{AcpKernel, AcpTransport};
use futures_util::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::mpsc,
};

const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) async fn serve(
    transport: AcpTransport,
    kernel: Arc<dyn AcpKernel>,
    version: &str,
    retirement: &Cancellation,
) -> io::Result<()> {
    if retirement.is_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "ACP provider retired",
        ));
    }
    let (tx, mut outgoing) = mpsc::channel::<Value>(64);
    let channel_enabled = crate::env_access::ENVIRONMENT
        .var("CODEAGENT3_ACP_SUBAGENT_CHANNEL")
        .as_deref()
        == Ok("true");
    let subagent_stream = channel_enabled.then(|| kernel.subagents()).flatten();
    let project_child_events = channel_enabled && subagent_stream.is_none();
    let agent = Agent::new(
        kernel.clone(),
        subagent_stream.is_some(),
        version,
        tx.clone(),
    );
    let subscription = tokio::select! {
        _ = retirement.cancelled() => return Ok(()),
        _ = transport.cancellation.cancelled() => return Ok(()),
        result = tokio::time::timeout(SUBSCRIBE_TIMEOUT, kernel.subscribe_events()) => result??,
    };
    let mut input = BufReader::new(transport.input).lines();
    let mut output = transport.output;
    let (drain, mut drained) = tokio::sync::oneshot::channel::<()>();
    let writer = async move {
        let mut closing = false;
        loop {
            let frame = tokio::select! {
                _ = &mut drained, if !closing => { outgoing.close(); closing = true; continue; }
                frame = outgoing.recv() => match frame { Some(frame) => frame, None => break },
            };
            let mut bytes = serde_json::to_vec(&frame)?;
            bytes.push(b'\n');
            output.write_all(&bytes).await?;
            output.flush().await?;
        }
        Ok::<(), io::Error>(())
    };
    let reader = async {
        let mut pending = FuturesUnordered::<BoxFuture<'_, ()>>::new();
        loop {
            tokio::select! {
                Some(())=pending.next(), if !pending.is_empty()=>{},
                line=input.next_line()=>{
                    let Some(line)=line? else{
                        // Give accepted requests and the writer a shared, bounded drain window.
                        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                        let _ = tokio::time::timeout_at(deadline, async {
                            agent.end_input().await;
                            while pending.next().await.is_some() {}
                        }).await;
                        let _ = drain.send(());
                        tokio::time::sleep_until(deadline).await;
                        return Ok(());
                    };
                    let frame:Value=match serde_json::from_str(&line){Ok(val)=>val,Err(_)=>{
                        tx.send(error(Value::Null,-32700,"Parse error")).await.map_err(io::Error::other)?;
                        continue;
                    }};
                    if frame.get("method").is_none() && frame.get("id").is_some() && (frame.get("result").is_some() || frame.get("error").is_some()) {
                        let a=&agent;pending.push(Box::pin(async move{a.reply(&frame).await;}));continue;
                    }
                    // ACP 生态实践不要求 jsonrpc 字段：只按 method 分发（对齐 TS 基准）。
                    let Some(method) = frame["method"].as_str() else {
                        tx.send(error(frame["id"].clone(),-32600,"Invalid Request")).await.map_err(io::Error::other)?;continue;
                    };
                    pending.push(Box::pin(dispatch(&agent,method.to_owned(),frame,tx.clone())));
                }
            }
        }
    };
    let events = async {
        let mut stream = subscription;
        loop {
            let error = loop {
                match stream.next().await {
                    Some(Ok(event)) => {
                        if project_child_events && agent.project_child_event(&event).await {
                            continue;
                        }
                        agent.event(event).await;
                    }
                    Some(Err(error)) => break error,
                    None => {
                        break io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Core event stream closed",
                        );
                    }
                }
            };
            agent.events_disconnected(error);
            drop(stream);
            let mut delay = Duration::from_millis(250);
            stream = loop {
                tokio::time::sleep(delay).await;
                if let Ok(Ok(next)) =
                    tokio::time::timeout(SUBSCRIBE_TIMEOUT, kernel.subscribe_events()).await
                {
                    break next;
                }
                delay = (delay * 2).min(Duration::from_secs(5));
            };
            agent.events_reconnected();
        }
    };
    let has_subagents = subagent_stream.is_some();
    let subagents = async {
        if let Some(stream) = subagent_stream {
            agent.forward_subagents(stream).await;
        }
        std::future::pending::<()>().await;
    };
    let result = tokio::select! {
        biased;
        _=retirement.cancelled()=>Ok(()),
        _=transport.cancellation.cancelled()=>Ok(()),
        result=writer=>match result {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            other => other,
        },
        result=reader=>result,
        ()=events=>Ok(()),
        ()=subagents, if has_subagents=>Ok(()),
    };
    agent.close().await;
    result
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

async fn dispatch(agent: &Agent, method: String, frame: Value, output: mpsc::Sender<Value>) {
    let p = &frame["params"];
    let result = if matches!(
        method.as_str(),
        "session/new" | "session/load" | "session/resume" | "session/fork"
    ) {
        agent
            .open(&method, p)
            .await
            .map(|(result, refresh)| (result, Some(refresh)))
    } else {
        agent.request(&method, p).await.map(|result| (result, None))
    };
    let Some(id) = frame.get("id") else { return };
    let (response, refresh) = match result {
        Ok((r, refresh)) => (json!({"jsonrpc":"2.0","id":id,"result":r}), refresh),
        Err(e) => {
            let code = match e.kind() {
                io::ErrorKind::Unsupported => -32601,
                io::ErrorKind::InvalidInput => -32602,
                _ => -32603,
            };
            (error(id.clone(), code, &e.to_string()), None)
        }
    };
    if output.send(response).await.is_ok()
        && let Some(refresh) = refresh
    {
        agent.refresh_commands(refresh).await;
    }
}
