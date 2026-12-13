//! Release endpoints are supplied by the trusted launcher or local administrator.

use codeagent_plugin_updates_and_operations::ReleaseQueryConfig;
use std::io;

pub(super) fn query_config(
    disable_update: bool,
    build: super::BuildMetadata,
) -> io::Result<Option<ReleaseQueryConfig>> {
    ReleaseQueryConfig::from_environment(
        crate::PRODUCT_VERSION,
        build.commit_id,
        build.build_time,
        option_env!("CODEAGENT_RELEASE_PUBLIC_KEY"),
        disable_update,
    )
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
    let service = core_bootstrap::LocalService::open(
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
