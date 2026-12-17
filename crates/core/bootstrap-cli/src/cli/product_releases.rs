//! Release endpoints are supplied by the trusted launcher or local administrator.

use codeagent_plugin_updates_and_operations::{
    OnlineUpdateConfig, ReleaseQueryConfig,
    release_install::{configured_release_root, native_package_type},
};
use std::{env, io, time::Duration};

pub(super) fn query_config(
    disable_update: bool,
    build: super::BuildMetadata,
) -> io::Result<Option<ReleaseQueryConfig>> {
    let entrypoint = env::var("CODEAGENT3_ENTRYPOINT").unwrap_or_else(|_| "cli3.x".into());
    if !matches!(entrypoint.as_str(), "cli3.x" | "sdk-cli" | "mcp") {
        return Ok(None);
    }
    let config = ReleaseQueryConfig {
        version: core_bootstrap_runtime::host::PRODUCT_VERSION.to_owned(),
        commit_id: build.commit_id.map(str::to_owned),
        build_time: build.build_time.map(str::to_owned),
        package_type: env::var("CODEAGENT_UPDATE_PACKAGE_TYPE")
            .unwrap_or_else(|_| native_package_type()),
        client_type: env::var("CODEAGENT_UPDATE_CLIENT_TYPE").unwrap_or_else(|_| "cli3.x".into()),
        disable_update,
        force_endpoint: endpoint("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE")?,
        latest_endpoint: endpoint("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST")?,
        access_endpoint: endpoint("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS")?,
        online: online_config()?,
    };
    Ok((config.force_endpoint.is_some()
        || config.latest_endpoint.is_some()
        || config.access_endpoint.is_some()
        || config.online.is_some())
    .then_some(config))
}

fn online_config() -> io::Result<Option<OnlineUpdateConfig>> {
    let Some(key) = env::var("CODEAGENT_RELEASE_PUBLIC_KEY")
        .ok()
        .or_else(|| option_env!("CODEAGENT_RELEASE_PUBLIC_KEY").map(str::to_owned))
    else {
        return Ok(None);
    };
    let Some(root) = configured_release_root()? else {
        return Ok(None);
    };
    let mut public_key = [0; 32];
    hex::decode_to_slice(&key, &mut public_key).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "CODEAGENT_RELEASE_PUBLIC_KEY must contain a 32-byte Ed25519 public key",
        )
    })?;
    let updater = root
        .join("bin")
        .join(format!("codeagent-updater{}", env::consts::EXE_SUFFIX));
    let initial = milliseconds("CODEAGENT3_SILENT_UPDATE_INITIAL_DELAY_MS", 300_000)?;
    let interval = milliseconds("CODEAGENT3_SILENT_UPDATE_INTERVAL_MS", 1_800_000)?;
    Ok(Some(OnlineUpdateConfig {
        root,
        public_key,
        updater: updater.is_file().then_some(updater),
        launcher_managed: env::var_os("CODEAGENT_RELEASE_LAUNCHER")
            .is_some_and(|value| value == "1"),
        initial_delay: Duration::from_millis(initial.max(0) as u64),
        interval: (interval > 0).then(|| Duration::from_millis(interval as u64)),
    }))
}

fn milliseconds(key: &str, default: i64) -> io::Result<i64> {
    let invalid_setting = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid milliseconds in {key}"),
        )
    };
    match env::var(key) {
        Ok(value) => value.parse().map_err(|_| invalid_setting()),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(env::VarError::NotUnicode(_)) => Err(invalid_setting()),
    }
}

fn endpoint<T: std::str::FromStr>(key: &str) -> io::Result<Option<T>> {
    match env::var(key) {
        Ok(value) if !value.is_empty() => value.parse().map(Some).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid update endpoint {key}"),
            )
        }),
        Ok(_) | Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid update endpoint {key}"),
        )),
    }
}

/// Probe the candidate process with disposable state before the launcher commits the pointer.
pub(super) async fn health_check() -> io::Result<()> {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::oneshot,
    };

    let temp = tempfile::tempdir()?;
    let path = temp.path().canonicalize()?;
    let service = core_bootstrap_runtime::LocalService::open(
        &path,
        "127.0.0.1:0".parse().unwrap(),
        "release-health-probe",
    )
    .await?;
    let addr = service.local_addr()?;
    let (stop, signal) = oneshot::channel();
    let server = tokio::spawn(service.serve_until(async {
        let _ = signal.await;
    }));
    let probe = async {
        let mut stream = TcpStream::connect(addr).await?;
        stream
            .write_all(
                format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        let valid = response
            .split_once("\r\n\r\n")
            .is_some_and(|(headers, body)| {
                headers.starts_with("HTTP/1.1 200 ")
                    && serde_json::from_str::<serde_json::Value>(body).is_ok_and(|data| {
                        data["status"] == "ready" && data["service"] == "codeagent"
                    })
            });
        if valid {
            Ok(())
        } else {
            Err(io::Error::other("release health endpoint is not ready"))
        }
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), probe).await;
    let _ = stop.send(());
    server.await.map_err(io::Error::other)??;
    result.map_err(io::Error::other)?
}

pub(super) fn prepare_task(mut args: impl Iterator<Item = std::ffi::OsString>) -> u8 {
    use codeagent_plugin_updates_and_operations::release_install::{
        ReleaseInstall, prepare_task_exit_code,
    };
    let (Some(root), Some(task), None) = (args.next(), args.next(), args.next()) else {
        return 2;
    };
    let result = ReleaseInstall::open(std::path::Path::new(&root))
        .and_then(|install| install.prepare_task(std::path::Path::new(&task)));
    prepare_task_exit_code(result)
}
