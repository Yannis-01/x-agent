//! 转交托管服务的公开启动选项，复用二进制的参数与 Profile 校验。

use super::{OsString, Path, invalid, io, normalized_path};
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_configuration_and_feature_flags::{Profile, Transport};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use std::net::SocketAddr;

#[derive(Default)]
pub(super) struct DeploymentArguments(Vec<(String, OsString)>);

impl DeploymentArguments {
    pub(super) fn accepts(flag: &str) -> bool {
        matches!(
            flag,
            "--profile"
                | "--model-address"
                | "--model"
                | "--model-streaming"
                | "--worker"
                | "--worker-provider"
                | "--worker-memory"
                | "--worker-stateful"
                | "--worker-stateful-text-tool"
                | "--wasm-text-tool"
                | "--wasm-memory"
                | "--worker-text-tool"
                | "--worker-stream-text-tool"
                | "--worker-executor"
        )
    }

    pub(super) fn push(&mut self, flag: &str, value: OsString) -> io::Result<()> {
        if flag != "--wasm-text-tool" && self.0.iter().any(|(prior, _)| prior == flag) {
            return Err(invalid());
        }
        self.0.push((flag.to_owned(), value));
        Ok(())
    }

    pub(super) fn validate(
        &self,
        directory: &str,
        bind: SocketAddr,
    ) -> io::Result<(Vec<String>, Transport)> {
        let mut public_args = vec![
            "--data-dir".into(),
            directory.into(),
            "--bind".into(),
            bind.to_string(),
        ];
        let mut arguments = Vec::new();
        let mut profile = Profile::default();
        for (flag, raw) in &self.0 {
            let value = if flag == "--profile" {
                let path = normalized_path(Path::new(&raw))?;
                if !Path::new(&path).is_absolute() || !Path::new(&path).metadata()?.is_file() {
                    return Err(invalid());
                }
                let yaml = std::fs::read_to_string(&path)?;
                profile = Profile::from_yaml(&path, &yaml).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "CodeAgent YAML profile is invalid",
                    )
                })?;
                path
            } else {
                raw.clone().into_string().map_err(|_| invalid())?
            };
            // 参数不可改变 unit 行边界、插入 XML 控制字符或触发 Windows 环境展开。
            if value.is_empty()
                || value
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
                || (cfg!(windows) && value.contains('%'))
            {
                return Err(invalid());
            }
            arguments.extend([flag.clone(), value]);
        }
        public_args.extend(arguments.iter().cloned());
        let options = crate::cli::options(public_args.into_iter().map(OsString::from))?
            .ok_or_else(invalid)?;
        crate::cli::validate_memory_profile(
            &profile,
            options.wasm_memory.as_ref(),
            options.worker.as_ref(),
        )?;
        // 安装定义前核对 Worker 执行器与附件 Profile，避免发布必然启动失败的服务。
        if options
            .worker
            .as_ref()
            .is_some_and(core_bootstrap_runtime::WorkerBinding::is_executor)
            && !profile.runtime.artifact_tool_enabled
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Worker Executor requires an enabled artifact tool profile",
            ));
        }
        crate::cli::text_route_operations(
            profile.runtime.artifact_tool_enabled,
            &options.wasm_tools,
            options.worker.as_ref(),
            options.model_provider.is_some(),
        )?;
        if let Some((address, model)) = options.model_provider {
            LoopbackModelProvider::new(address, model, None).map_err(io::Error::other)?;
        }
        Ok((arguments, profile.transport))
    }
}
