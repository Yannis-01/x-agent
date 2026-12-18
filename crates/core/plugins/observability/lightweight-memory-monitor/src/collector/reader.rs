//! 读取器 trait：平台实现只负责读取原始计数，失败以 `ReadError` 返回。

use lightweight_memory_monitor_contracts::{HostMemory, ReadError, SelfMemory};
use std::time::SystemTime;

/// 读取 Core 自身进程的内存计数、缺页次数和进程启动时刻。
pub(crate) trait SelfMemoryReader: Send + Sync {
    /// 读取失败时返回错误；该项在本次采集中缺席。
    fn read(&self) -> Result<SelfMemory, ReadError>;
    /// 进程启动时刻；只在首次激活时读取一次。
    fn process_start_time(&self) -> Result<SystemTime, ReadError>;
}

/// 读取宿主机内存与交换空间水位。
pub(crate) trait HostMemoryReader: Send + Sync {
    /// 读取失败时返回错误；该项在本次采集中缺席。
    fn read(&self) -> Result<HostMemory, ReadError>;
}
