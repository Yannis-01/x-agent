//! 用签名 ZIP 与真实隔离子进程验证服务端装配。

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[path = "worker_startup/native.rs"]
mod native;

#[cfg(windows)]
#[path = "worker_startup/windows.rs"]
mod windows;
