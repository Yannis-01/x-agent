//! 存储测试共用的子进程管理与带超时限制的本机回环 IPC 辅助代码。
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};

const IPC_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Worker(pub Child);

impl Drop for Worker {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

pub fn send(socket: &mut TcpStream, message: &str) {
    writeln!(socket, "{message}").unwrap();
}

pub fn receive(socket: &mut BufReader<TcpStream>, expected: &str) {
    let mut line = String::new();
    socket.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), expected);
}

pub async fn start_worker(worker_test: &str, path: &Path) -> (Worker, BufReader<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", worker_test])
        .env(
            "CODEAGENT_STORAGE_CHILD_ADDRESS",
            listener.local_addr().unwrap().to_string(),
        )
        .env("CODEAGENT_STORAGE_CHILD_TARGET", path)
        .spawn()
        .unwrap();
    let mut worker = Worker(child);
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + IPC_TIMEOUT;
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                assert!(
                    worker.0.try_wait().unwrap().is_none(),
                    "child exited before connecting"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("child did not connect: {error}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket.set_read_timeout(Some(IPC_TIMEOUT)).unwrap();
    socket.set_write_timeout(Some(IPC_TIMEOUT)).unwrap();
    (worker, BufReader::new(socket))
}

pub fn child_channel() -> Option<(BufReader<TcpStream>, PathBuf)> {
    let address = std::env::var("CODEAGENT_STORAGE_CHILD_ADDRESS").ok()?;
    let target = PathBuf::from(std::env::var_os("CODEAGENT_STORAGE_CHILD_TARGET").unwrap());
    let socket = TcpStream::connect(address).unwrap();
    socket.set_read_timeout(Some(IPC_TIMEOUT)).unwrap();
    socket.set_write_timeout(Some(IPC_TIMEOUT)).unwrap();
    Some((BufReader::new(socket), target))
}
