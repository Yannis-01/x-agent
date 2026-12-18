//! 按 `target_os` 选择读取器实现。

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
/// procfs 文本解析只被 Linux 读取器使用；单元测试在所有平台运行。
#[cfg(any(target_os = "linux", test))]
pub(crate) mod procfs;
#[cfg(target_os = "windows")]
mod windows;

use crate::collector::reader::{HostMemoryReader, SelfMemoryReader};

#[cfg(test)]
mod test_counter {
    //! 测试计数器：记录 `self_memory_reader()` 被调用的次数，只在测试构建中存在。
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// `self_memory_reader()` 被调用的次数。
    pub(crate) static CALLS: AtomicUsize = AtomicUsize::new(0);

    /// 读取 `self_memory_reader()` 被调用的次数。
    pub(crate) fn self_reader_calls() -> usize {
        CALLS.load(Ordering::SeqCst)
    }
}

/// 当前平台自身的进程内存读取器。
pub(crate) fn self_memory_reader() -> Box<dyn SelfMemoryReader> {
    #[cfg(test)]
    test_counter::CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxSelfReader)
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacSelfReader)
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsSelfReader)
    }
}

/// 当前平台的宿主机内存读取器。
pub(crate) fn host_memory_reader() -> Box<dyn HostMemoryReader> {
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxHostReader)
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacHostReader)
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsHostReader)
    }
}

/// 读取自身的进程内存读取器被调用的次数；只在测试构建中存在。
#[cfg(test)]
pub(crate) use test_counter::self_reader_calls;

#[cfg(test)]
#[path = "../../tests/unit/platform/component.rs"]
mod component;
