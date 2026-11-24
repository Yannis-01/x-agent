//! 限制 Secret Service 子进程的等待时间、输入与输出。

use super::MAX_MODEL_CREDENTIAL_BYTES;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::{
    io::{self, Read, Write},
    os::fd::AsFd,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const MAX_SECRET_BYTES: usize = MAX_MODEL_CREDENTIAL_BYTES * 2;
const MAX_STDOUT_BYTES: usize = MAX_SECRET_BYTES + 1; // 查找结果可带一个换行。
const MAX_STDERR_BYTES: usize = 4096;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(super) struct Output {
    pub(super) status: ExitStatus,
    pub(super) stdout: Zeroizing<Vec<u8>>,
    pub(super) stderr_present: bool,
}

pub(super) fn run(
    mut command: Command,
    input: Option<&[u8]>,
    timeout: Duration,
) -> io::Result<Output> {
    if input.is_some_and(|bytes| bytes.len() > MAX_SECRET_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Secret Service input exceeds its limit",
        ));
    }
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(bytes) = input {
        // 新建管道的单次输入小于 Linux PIPE_BUF，子进程尚未读也能立即写入。
        // 关闭写端后，助手可以在读取到 EOF 时开始存储。
        let mut stdin = child.stdin.take().expect("requested piped stdin");
        if let Err(error) = stdin.write_all(bytes) {
            drop(stdin);
            terminate(&mut child);
            return Err(error);
        }
    }
    finish(&mut child, timeout)
}

fn finish(child: &mut Child, timeout: Duration) -> io::Result<Output> {
    let result = monitor(child, timeout);
    if result.is_err() {
        terminate(child);
    }
    result
}

fn terminate(child: &mut Child) {
    // 先终止再等待，确保超时后不会遗留仍在执行的助手或僵尸进程。
    let _ = child.kill();
    let _ = child.wait();
}

fn monitor(child: &mut Child, timeout: Duration) -> io::Result<Output> {
    let started = Instant::now();
    let mut stdout = child.stdout.take().expect("requested piped stdout");
    let mut stderr = child.stderr.take().expect("requested piped stderr");
    nonblocking(&stdout)?;
    nonblocking(&stderr)?;
    let mut secret = Zeroizing::new(vec![0; MAX_STDOUT_BYTES + 1]);
    let mut diagnostics = Zeroizing::new([0; MAX_STDERR_BYTES + 1]);
    let mut secret_len = 0;
    let mut diagnostics_len = 0;
    loop {
        let status = child.try_wait()?;
        // 退出后只排空当前可用数据，避免继承管道的其他进程拖延返回。
        read_available(&mut stdout, &mut secret, &mut secret_len)?;
        read_available(&mut stderr, &mut diagnostics[..], &mut diagnostics_len)?;
        if let Some(status) = status {
            secret.truncate(secret_len);
            return Ok(Output {
                status,
                stdout: secret,
                stderr_present: diagnostics_len != 0,
            });
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Secret Service helper did not finish before its deadline",
            ));
        }
        thread::sleep(remaining.min(POLL_INTERVAL));
    }
}

fn nonblocking(pipe: &impl AsFd) -> io::Result<()> {
    let flags = fcntl_getfl(pipe)?;
    fcntl_setfl(pipe, flags | OFlags::NONBLOCK)?;
    Ok(())
}

fn read_available(pipe: &mut impl Read, buffer: &mut [u8], length: &mut usize) -> io::Result<()> {
    loop {
        match pipe.read(&mut buffer[*length..]) {
            Ok(0) => return Ok(()),
            Ok(bytes) => {
                *length += bytes;
                if *length == buffer.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Secret Service helper exceeded its output limit",
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/linux/helper/tests.rs"]
mod tests;
