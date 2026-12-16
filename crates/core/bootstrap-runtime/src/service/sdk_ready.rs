//! SDK launcher readiness handshake.

use std::{
    io::{self, Write},
    net::SocketAddr,
};

pub type TerminalReady =
    tokio::sync::oneshot::Sender<(SocketAddr, zeroize::Zeroizing<String>)>;

pub enum ReadyOutput {
    Stdout,
    Terminal(TerminalReady),
}

impl ReadyOutput {
    pub(crate) fn publish(
        self,
        address: SocketAddr,
        token: zeroize::Zeroizing<String>,
    ) -> io::Result<()> {
        match self {
            Self::Stdout => write_ready(address, &token),
            Self::Terminal(channel) => channel
                .send((address, token))
                .map_err(|_| io::Error::other("terminal startup was cancelled")),
        }
    }
}

/// Writes the launcher handshake to the dedicated server stdout.
fn write_ready(address: SocketAddr, token: &str) -> io::Result<()> {
    #[derive(serde::Serialize)]
    struct Auth<'a> {
        scheme: &'static str,
        token: &'a str,
    }

    #[derive(serde::Serialize)]
    struct Ready<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        base_url: String,
        auth: Auth<'a>,
        pid: u32,
        version: &'static str,
    }

    let ready = Ready {
        kind: "codeagent.server.ready",
        base_url: format!("http://{address}"),
        auth: Auth {
            scheme: "bearer",
            token,
        },
        pid: std::process::id(),
        version: crate::build_info::installed_version(),
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &ready).map_err(io::Error::other)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
