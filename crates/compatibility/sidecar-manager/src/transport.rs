//! Injectable NDJSON transports for sidecar processes.

use crate::protocol::SidecarError;
use crate::protocol::SidecarErrorKind;
use async_trait::async_trait;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

#[async_trait]
pub trait SidecarTransport: Send + Sync + 'static {
    /// Connect the underlying channel before sending or receiving frames.
    async fn connect(&self) -> Result<(), SidecarError>;
    /// Write one NDJSON frame; the caller owns the trailing newline.
    async fn send(&self, frame: &str) -> Result<(), SidecarError>;
    /// Read the next frame. `None` means the peer closed the channel.
    async fn recv(&self) -> Result<Option<String>, SidecarError>;
    /// Stop the transport and release process resources.
    async fn shutdown(&self) -> Result<(), SidecarError>;
}

#[derive(Debug)]
pub struct NodeProcessTransport {
    node_path: Arc<str>,
    runtime_entry: Arc<str>,
    args: Arc<[String]>,
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<Option<BufReader<ChildStdout>>>,
    inbound: Mutex<Vec<u8>>,
    sent_frames: Mutex<Vec<String>>,
    received_frames: Mutex<Vec<String>>,
    connected: AtomicBool,
}

impl NodeProcessTransport {
    pub fn new(node_path: &str, runtime_entry: &str, args: &[String]) -> Self {
        Self {
            node_path: Arc::from(node_path),
            runtime_entry: Arc::from(runtime_entry),
            args: Arc::from(args),
            child: Mutex::new(None),
            stdin: Mutex::new(None),
            stdout: Mutex::new(None),
            inbound: Mutex::new(Vec::new()),
            sent_frames: Mutex::new(Vec::new()),
            received_frames: Mutex::new(Vec::new()),
            connected: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl SidecarTransport for NodeProcessTransport {
    async fn connect(&self) -> Result<(), SidecarError> {
        let mut command = Command::new(self.node_path.to_string());
        // Debug credential fixtures belong to private providers, never to extension scripts.
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("CODEAGENT_SESSION_PROFILE_")
            {
                command.env_remove(key);
            }
        }
        command
            .arg(self.runtime_entry.to_string())
            .args(self.args.iter())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .env("CODEAGENT_SIDECAR_CHANNEL", "stdio");
        let mut child = command.spawn().map_err(|error| {
            SidecarError::kind(SidecarErrorKind::NodeUnavailable).with_detail(error.to_string())
        })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().map(BufReader::new);
        if let Some(mut stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut buffer = vec![0_u8; 4096];
                loop {
                    match stderr.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            let text = String::from_utf8_lossy(&buffer[..read]);
                            for line in text.lines() {
                                eprintln!("sidecar stderr: {line}");
                            }
                        }
                    }
                }
            });
        }
        *self.child.lock().await = Some(child);
        *self.stdin.lock().await = stdin;
        *self.stdout.lock().await = stdout;
        self.connected.store(true, Ordering::Release);
        Ok(())
    }

    async fn send(&self, frame: &str) -> Result<(), SidecarError> {
        let mut sent = self.sent_frames.lock().await;
        if sent.len() >= 512 {
            sent.remove(0);
        }
        sent.push(frame.to_owned());
        drop(sent);
        let mut guard = self.stdin.lock().await;
        let Some(stdin) = guard.as_mut() else {
            return Err(SidecarError::kind(SidecarErrorKind::TransportUnavailable));
        };
        let bytes = frame.as_bytes();
        let length = bytes
            .len()
            .checked_add(1)
            .ok_or_else(|| SidecarError::kind(SidecarErrorKind::Internal))?;
        if length > crate::protocol::MAX_FRAME_BYTES {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("frame exceeds maximum size"));
        }
        stdin.write_all(bytes).await.map_err(transport_error)?;
        stdin.write_all(b"\n").await.map_err(transport_error)?;
        stdin.flush().await.map_err(transport_error)
    }

    async fn recv(&self) -> Result<Option<String>, SidecarError> {
        let mut guard = self.stdout.lock().await;
        let Some(stdout) = guard.as_mut() else {
            return Ok(None);
        };
        let mut chunk = vec![0_u8; 4096];
        loop {
            let inbound = self.inbound.lock().await;
            let Some(newline) = inbound.iter().position(|byte| *byte == b'\n') else {
                drop(inbound);
                let read = stdout.read(&mut chunk).await.map_err(transport_error)?;
                if read == 0 {
                    self.connected.store(false, Ordering::Release);
                    let partial = !self.inbound.lock().await.is_empty();
                    if partial {
                        self.inbound.lock().await.clear();
                        return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                            .with_detail("partial frame before transport closed"));
                    }
                    return Ok(None);
                }
                let mut inbound = self.inbound.lock().await;
                inbound.extend_from_slice(&chunk[..read]);
                if inbound.len() > crate::protocol::MAX_FRAME_BYTES {
                    if let Some(newline) = inbound.iter().position(|byte| *byte == b'\n') {
                        inbound.drain(..=newline);
                    } else {
                        inbound.clear();
                    }
                }
                continue;
            };
            let mut inbound = inbound;
            if inbound.len() > crate::protocol::MAX_FRAME_BYTES {
                inbound.drain(..=newline);
                continue;
            }
            let mut frame_bytes: Vec<u8> = inbound.drain(..=newline).collect();
            drop(inbound);
            while frame_bytes
                .last()
                .is_some_and(|byte| byte.is_ascii_whitespace())
            {
                frame_bytes.pop();
            }
            let frame = String::from_utf8_lossy(&frame_bytes).into_owned();
            {
                let mut received = self.received_frames.lock().await;
                if received.len() >= 512 {
                    received.remove(0);
                }
                received.push(frame.clone());
            }
            return Ok(Some(frame));
        }
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        self.connected.store(false, Ordering::Release);
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        let _ = timeout(std::time::Duration::from_secs(1), async {
            let _guard = self.stdout.lock().await;
        })
        .await;
        *self.stdin.lock().await = None;
        *self.stdout.lock().await = None;
        Ok(())
    }
}

impl NodeProcessTransport {
    pub async fn sent_frames(&self) -> Vec<String> {
        self.sent_frames.lock().await.clone()
    }

    pub async fn received_frames(&self) -> Vec<String> {
        self.received_frames.lock().await.clone()
    }
}

fn transport_error(error: std::io::Error) -> SidecarError {
    SidecarError::kind(SidecarErrorKind::TransportUnavailable).with_detail(error.to_string())
}

#[cfg(test)]
#[path = "../tests/unit/transport.rs"]
mod tests;
