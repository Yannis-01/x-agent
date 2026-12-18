//! 三个配置环境变量的声明与读取，全部以本插件的身份登记。
//! 过渡安排：架构 ITF-X09 规定的注册表配置通道落地后，这三项迁移到注册表并移除这里的声明。

use environment_management_contracts::Field;
use std::{env::VarError, io};

const SAMPLING_ENABLED: &str = "CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_ENABLED";
const SAMPLING_INTERVAL_SECONDS: &str =
    "CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_INTERVAL_SECONDS";
const HOST_MEMORY_ENABLED: &str = "CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_HOST_MEMORY_ENABLED";

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new(SAMPLING_ENABLED).description(
        "Enables memory sampling and metric registration; one of true, false, 1 or 0."
    ),
    Field::new(SAMPLING_INTERVAL_SECONDS)
        .description("Sampling interval in whole seconds from 1 to 60."),
    Field::new(HOST_MEMORY_ENABLED)
        .description("Reads host memory into samples; one of true, false, 1 or 0."),
);

/// 读取一个文本变量；未设置时为空，读取失败时返回错误。
fn text(name: &str) -> io::Result<Option<String>> {
    match ENVIRONMENT.var(name) {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "environment value is not Unicode",
        )),
    }
}

/// 采样开关变量的取值。
pub(crate) fn sampling_enabled() -> io::Result<Option<String>> {
    text(SAMPLING_ENABLED)
}

/// 采样间隔变量的取值。
pub(crate) fn sampling_interval_seconds() -> io::Result<Option<String>> {
    text(SAMPLING_INTERVAL_SECONDS)
}

/// 宿主机内存开关变量的取值。
pub(crate) fn host_memory_enabled() -> io::Result<Option<String>> {
    text(HOST_MEMORY_ENABLED)
}
