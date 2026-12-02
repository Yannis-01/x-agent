use std::{
    ffi::OsString,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

pub(super) const USAGE: &str = "codeagent-core serve --config-dir <path> [--host <loopback>] [--port <port>] [--settings <profile.yaml>] [--skip-safe-check]";

pub(super) fn options(args: impl Iterator<Item = OsString>) -> io::Result<Option<super::Options>> {
    let mut args = args;
    let mut data_dir = None;
    let mut host = None;
    let mut port = None;
    let mut settings = None;
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--config-dir") if data_dir.is_none() => {
                data_dir = Some(
                    args.next()
                        .filter(|path| !path.is_empty())
                        .ok_or_else(invalid)?,
                );
            }
            Some("--host") if host.is_none() => {
                let value = args.next().ok_or_else(invalid)?;
                let value = value.to_str().ok_or_else(invalid)?;
                let value = value
                    .strip_prefix('[')
                    .and_then(|value| value.strip_suffix(']'))
                    .unwrap_or(value);
                let ip = if value.eq_ignore_ascii_case("localhost") {
                    IpAddr::V4(Ipv4Addr::LOCALHOST)
                } else {
                    value.parse::<IpAddr>().map_err(|_| invalid())?
                };
                if !ip.is_loopback() {
                    return Err(invalid());
                }
                host = Some(ip);
            }
            Some("--port") if port.is_none() => {
                port = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse::<u16>().ok())
                        .ok_or_else(invalid)?,
                );
            }
            Some("--settings") if settings.is_none() => {
                settings = Some(
                    args.next()
                        .filter(|path| !path.is_empty())
                        .ok_or_else(invalid)?,
                );
            }
            // The TS launcher flag controls its project check. Rust always runs its host checks.
            Some("--skip-safe-check") => {}
            _ => return Err(invalid()),
        }
    }
    let address = SocketAddr::new(
        host.unwrap_or(Ipv4Addr::LOCALHOST.into()),
        port.unwrap_or(0),
    );
    let mut options = vec![
        "--data-dir".into(),
        data_dir.ok_or_else(invalid)?,
        "--bind".into(),
        address.to_string().into(),
    ];
    if let Some(settings) = settings {
        options.extend(["--profile".into(), settings]);
    }
    super::options(options.into_iter())
}

/// Writes the launcher handshake to the dedicated SDK child stdout.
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
        version: env!("CARGO_PKG_VERSION"),
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &ready).map_err(io::Error::other)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
