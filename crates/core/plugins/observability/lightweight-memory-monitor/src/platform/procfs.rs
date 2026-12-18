//! procfs 文本解析：纯函数，在全平台可测；Linux 读取器负责读取文件后交给这里解析。

use lightweight_memory_monitor_contracts::ReadError;

/// `/proc/self/status` 中与内存有关的计数，单位为字节。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Status {
    /// 驻留内存（`VmRSS`）。
    pub resident: u64,
    /// 峰值驻留内存（`VmHWM`）。
    pub resident_peak: Option<u64>,
    /// 虚拟内存（`VmSize`）。
    pub virtual_size: u64,
    /// 数据段大小（`VmData`）。
    pub data: Option<u64>,
}

/// `/proc/self/stat` 中与采集有关的字段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Stat {
    /// 次要缺页次数（第 10 个字段）。
    pub faults_minor: Option<u64>,
    /// 重要缺页次数（第 12 个字段）。
    pub faults_major: Option<u64>,
    /// 进程启动时刻，以启动后的时钟滴答数表示（第 22 个字段）。
    pub starttime_ticks: Option<u64>,
}

/// `/proc/meminfo` 中的宿主机内存水位，单位为字节。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MemInfo {
    /// 物理内存总量（`MemTotal`）。
    pub total: u64,
    /// 物理内存可用量（`MemAvailable`）。
    pub available: Option<u64>,
    /// 交换空间总量（`SwapTotal`）。
    pub swap_total: Option<u64>,
    /// 交换空间可用量（`SwapFree`）。
    pub swap_free: Option<u64>,
}

/// 以 `key` 开头的那一行去掉 `key` 之后的内容；没有这一行时返回空。
fn line_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
}

/// 把 procfs 的「数值 kB」换算为字节；格式不符或溢出按无效值处理。
fn parse_kb(value: &str) -> Result<u64, ReadError> {
    let number = value
        .strip_suffix("kB")
        .map(str::trim)
        .ok_or(ReadError::InvalidValue)?;
    number
        .parse::<u64>()
        .map_err(|_| ReadError::InvalidValue)?
        .checked_mul(1024)
        .ok_or(ReadError::InvalidValue)
}

/// 必需的「数值 kB」字段：没有这一行按不可用处理。
fn required_kb(text: &str, key: &str) -> Result<u64, ReadError> {
    line_value(text, key)
        .ok_or(ReadError::Unavailable)
        .and_then(parse_kb)
}

/// 可选的「数值 kB」字段：没有这一行或格式不符时为空。
fn optional_kb(text: &str, key: &str) -> Option<u64> {
    line_value(text, key).and_then(|value| parse_kb(value).ok())
}

/// 解析 `/proc/self/status` 的文本；缺少 `VmRSS` 或 `VmSize` 时视为读取失败。
pub(crate) fn parse_status(text: &str) -> Result<Status, ReadError> {
    Ok(Status {
        resident: required_kb(text, "VmRSS:")?,
        resident_peak: optional_kb(text, "VmHWM:"),
        virtual_size: required_kb(text, "VmSize:")?,
        data: optional_kb(text, "VmData:"),
    })
}

/// 解析 `/proc/self/stat` 的文本；无法定位命令名之后的字段时视为读取失败。
/// 命令名（第 2 个字段）可以含空格和括号，因此从最后一个右括号之后开始数字段。
pub(crate) fn parse_stat(text: &str) -> Result<Stat, ReadError> {
    let (_, rest) = text
        .rfind(')')
        .map(|end| text.split_at(end + 1))
        .ok_or(ReadError::Unavailable)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // `rest` 的第一个字段是第 3 个字段（状态），所以第 n 个字段在下标 n - 3。
    let field = |number: usize| fields.get(number - 3).copied();
    let count = |number: usize| field(number).and_then(|value| value.parse().ok());
    Ok(Stat {
        faults_minor: count(10),
        faults_major: count(12),
        starttime_ticks: count(22),
    })
}

/// 缺页次数的汇总值：次要与重要缺页之和，任一缺失时为空。
pub(crate) fn fault_total(stat: &Stat) -> Option<u64> {
    stat.faults_minor?.checked_add(stat.faults_major?)
}

/// 解析 `/proc/meminfo` 的文本；缺少 `MemTotal` 时视为读取失败。
pub(crate) fn parse_meminfo(text: &str) -> Result<MemInfo, ReadError> {
    Ok(MemInfo {
        total: required_kb(text, "MemTotal:")?,
        available: optional_kb(text, "MemAvailable:"),
        swap_total: optional_kb(text, "SwapTotal:"),
        swap_free: optional_kb(text, "SwapFree:"),
    })
}

/// 解析 `/proc/stat` 的文本，取得启动时刻 `btime`（自纪元起的秒数）。
pub(crate) fn parse_btime(text: &str) -> Result<u64, ReadError> {
    line_value(text, "btime")
        .ok_or(ReadError::Unavailable)?
        .parse()
        .map_err(|_| ReadError::InvalidValue)
}

#[cfg(test)]
#[path = "../../tests/unit/platform/tests.rs"]
mod tests;
