//! Arguments of the `serve` entry that SDK launchers use to start a server child.
use codeagent_plugin_cli_serve_commands::ServerLaunch;
use std::{
    ffi::OsString,
    io::{self, Write},
    net::SocketAddr,
};

pub(super) const USAGE: &str = "codeagent serve [--config-dir <path>] [--host <loopback>] [--port <port>] [--inspector <port>] [--settings <profile.yaml>] [--skip-safe-check] [--token <token>]";

/// Parses the arguments of the raw `codeagent serve` entry.
pub(super) fn options(args: impl Iterator<Item = OsString>) -> io::Result<Option<super::Options>> {
    let mut args = args;
    let mut data_dir = None;
    let mut host = None;
    let mut port = None;
    let mut inspector = None;
    let mut settings = None;
    let mut token = None;
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--config-dir") if data_dir.is_none() => {
                data_dir = Some(args.next().ok_or_else(invalid)?);
            }
            Some("--host") if host.is_none() => {
                host = Some(args.next().ok_or_else(invalid)?);
            }
            Some("--port") if port.is_none() => {
                port = Some(args.next().ok_or_else(invalid)?);
            }
            Some("--inspector") if inspector.is_none() => {
                let value = args.next().ok_or_else(invalid)?;
                let port = value
                    .to_str()
                    .and_then(|port| port.parse::<u16>().ok())
                    .ok_or_else(invalid)?;
                super::set_inspector_port(port)?;
                inspector = Some(port);
            }
            Some("--settings") if settings.is_none() => {
                settings = Some(args.next().ok_or_else(invalid)?);
            }
            Some("--token") if token.is_none() => {
                token = Some(args.next().ok_or_else(invalid)?);
            }
            // The TS launcher flag controls its project check. Rust always runs its host checks.
            Some("--skip-safe-check") => {}
            _ => return Err(invalid()),
        }
    }
    let text = |value: Option<OsString>| -> io::Result<Option<String>> {
        value
            .map(|value| value.into_string().map_err(|_| invalid()))
            .transpose()
    };
    let host = text(host)?;
    let port = text(port)?;
    let launch = ServerLaunch::new(
        data_dir.map(std::path::PathBuf::from),
        host.as_deref(),
        port.as_deref(),
        settings.map(std::path::PathBuf::from),
        text(token)?.as_deref(),
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    launch_options(launch).map(Some)
}

/// Converts a validated launcher request into the shared server startup options.
pub(super) fn launch_options(launch: ServerLaunch) -> io::Result<super::Options> {
    let data_dir = match launch.data_dir {
        Some(data_dir) => data_dir,
        None => super::resident_data_dir::default_data_dir()?,
    };
    let mut options = vec![
        "--data-dir".into(),
        data_dir.into_os_string(),
        "--bind".into(),
        launch.bind.to_string().into(),
    ];
    if let Some(settings) = launch.settings {
        options.extend(["--profile".into(), settings.into_os_string()]);
    }
    let mut options = super::options(options.into_iter())?
        .ok_or_else(|| io::Error::other("generated server options requested help"))?;
    options.token = launch.token.map(zeroize::Zeroizing::new);
    Ok(options)
}

type TerminalReady = tokio::sync::oneshot::Sender<(SocketAddr, zeroize::Zeroizing<String>)>;

pub(super) enum Ready {
    Stdout,
    Terminal {
        ready: TerminalReady,
        closed: tokio::sync::oneshot::Receiver<()>,
        stopping: tokio::sync::oneshot::Sender<()>,
    },
}

pub(crate) enum ReadyOutput {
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
pub(crate) fn write_ready(address: SocketAddr, token: &str) -> io::Result<()> {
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
        version: crate::cli::installed_version(),
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &ready).map_err(io::Error::other)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
