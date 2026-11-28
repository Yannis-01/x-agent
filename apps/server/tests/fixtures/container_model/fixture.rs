//! 无外部依赖的模型夹具，可静态链接进 scratch 镜像。

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    time::Duration,
};

const TOKEN: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"container fixture output\"},\"finish_reason\":null}]}\n\n";
const FINISH: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
    "data: [DONE]\n\n",
);
const MAX_REQUEST: u64 = 64 * 1024;

fn main() -> io::Result<()> {
    let mut arguments = std::env::args().skip(1);
    let complete = match arguments.next().as_deref() {
        Some("complete") => true,
        Some("interrupted") => false,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fixture mode",
            ));
        }
    };
    let address = arguments.next().unwrap_or_else(|| "0.0.0.0:8080".into());
    let listener = TcpListener::bind(address)?;
    println!("model fixture listening {}", listener.local_addr()?);
    for socket in listener.incoming() {
        if let Err(error) = respond(socket?, complete) {
            eprintln!("model fixture request failed: {error}");
        }
    }
    Ok(())
}

fn respond(mut socket: TcpStream, complete: bool) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    socket.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut request = BufReader::new(&mut socket).take(MAX_REQUEST);
    let mut line = String::new();
    request.read_line(&mut line)?;
    if line.trim_end() != "POST /v1/chat/completions HTTP/1.1" {
        return socket.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    let mut size = 0;
    loop {
        line.clear();
        if request.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            size = value.trim().parse::<u64>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length")
            })?;
        }
    }
    if size == 0 || size > request.limit() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unbounded fixture request",
        ));
    }
    if io::copy(&mut request.take(size), &mut io::sink())? != size {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    // 中断模式只发送内容片段并关闭连接，省略真实模型流所需的结束帧。
    let length = TOKEN.len() + if complete { FINISH.len() } else { 0 };
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{TOKEN}"
    )?;
    if complete {
        socket.write_all(FINISH.as_bytes())?;
    }
    socket.flush()
}
