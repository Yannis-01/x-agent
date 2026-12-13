//! 由更新插件解析启动器或本机管理员提供的更新配置。

use super::{OnlineUpdateConfig, ReleaseQueryConfig};
use crate::{
    env_access::ENVIRONMENT,
    release_install::{configured_release_root, native_package_type},
};
use std::{env, io, time::Duration};

impl ReleaseQueryConfig {
    /// 构建信息和内嵌公钥由产品入口提供。运行时公钥优先于构建时的默认值。
    pub fn from_environment(
        version: &str,
        commit_id: Option<&str>,
        build_time: Option<&str>,
        embedded_public_key: Option<&str>,
        disable_update: bool,
    ) -> io::Result<Option<Self>> {
        let entrypoint = ENVIRONMENT
            .var("CODEAGENT3_ENTRYPOINT")
            .unwrap_or_else(|_| "cli3.x".into());
        if !matches!(entrypoint.as_str(), "cli3.x" | "sdk-cli" | "mcp") {
            return Ok(None);
        }
        let config = ReleaseQueryConfig {
            version: version.to_owned(),
            commit_id: commit_id.map(str::to_owned),
            build_time: build_time.map(str::to_owned),
            package_type: ENVIRONMENT
                .var("CODEAGENT_UPDATE_PACKAGE_TYPE")
                .unwrap_or_else(|_| native_package_type()),
            client_type: ENVIRONMENT
                .var("CODEAGENT_UPDATE_CLIENT_TYPE")
                .unwrap_or_else(|_| "cli3.x".into()),
            disable_update,
            force_endpoint: endpoint("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE")?,
            latest_endpoint: endpoint("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST")?,
            access_endpoint: endpoint("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS")?,
            online: online_config(embedded_public_key)?,
        };
        Ok((config.force_endpoint.is_some()
            || config.latest_endpoint.is_some()
            || config.access_endpoint.is_some()
            || config.online.is_some())
        .then_some(config))
    }
}

fn online_config(embedded_public_key: Option<&str>) -> io::Result<Option<OnlineUpdateConfig>> {
    let Some(key) = ENVIRONMENT
        .var("CODEAGENT_RELEASE_PUBLIC_KEY")
        .ok()
        .or_else(|| embedded_public_key.map(str::to_owned))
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
        launcher_managed: ENVIRONMENT
            .var_os("CODEAGENT_RELEASE_LAUNCHER")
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
    match ENVIRONMENT.var(key) {
        Ok(value) => value.parse().map_err(|_| invalid_setting()),
        Err(env::VarError::NotPresent) => Ok(default),
        Err(env::VarError::NotUnicode(_)) => Err(invalid_setting()),
    }
}

fn endpoint(key: &str) -> io::Result<Option<url::Url>> {
    match ENVIRONMENT.var(key) {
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
