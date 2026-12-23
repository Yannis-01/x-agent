//! 按 `target_os` 选择的进程级读取：RSS 与累计 CPU 时间。

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(test)]
#[path = "../../tests/unit/platform/tests.rs"]
mod tests;

/// 一次进程级读取的结果。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ProcessSample {
    /// 常驻内存（字节）。
    pub rss_bytes: Option<u64>,
    /// 累计 CPU 时间（用户加内核）。
    pub cpu_time: Option<std::time::Duration>,
}

/// 读取 Core 自身进程的 RSS 与累计 CPU 时间；单项失败时该项缺席。
pub(crate) fn read_self() -> ProcessSample {
    #[cfg(target_os = "linux")]
    {
        linux::read_self()
    }
    #[cfg(target_os = "macos")]
    {
        macos::read_self()
    }
    #[cfg(target_os = "windows")]
    {
        windows::read_self()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        ProcessSample::default()
    }
}
