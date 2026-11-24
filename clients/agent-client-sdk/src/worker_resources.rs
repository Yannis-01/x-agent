//! 已核验 Worker 的宿主资源观测，供主动检查和被动状态共用。

use crate::wire::present;
use serde::{Deserialize, Serialize};

/// 缺失读数表示宿主未取得该项观测。零值表示实际观测为零。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResources {
    /// 当前进程累计 CPU 时间，单位为毫秒。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub cpu_millis: Option<u64>,
    /// 当前进程驻留内存，单位为字节。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub resident_memory_bytes: Option<u64>,
    /// 当前实例单个暂存工件的逻辑文件长度，单位为字节。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub disk_used_bytes: Option<u64>,
    /// 宿主持有的在途业务调用数，排除健康探测。
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub active_calls: Option<u32>,
}

impl WorkerResources {
    pub(crate) fn has_measurement(self) -> bool {
        self.cpu_millis.is_some()
            || self.resident_memory_bytes.is_some()
            || self.disk_used_bytes.is_some()
            || self.active_calls.is_some()
    }
}
