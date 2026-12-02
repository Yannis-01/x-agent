//! Windows 用户任务以命名事件通知自身进入正常排空。

use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, SetLastError, WAIT_FAILED, WAIT_OBJECT_0,
    },
    System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject,
    },
};

pub(in super::super) struct DrainEvent(OwnedHandle);

impl DrainEvent {
    pub(in super::super) fn create(name: &str) -> io::Result<Self> {
        let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
        // 默认安全描述符使用当前进程令牌的 DACL，句柄为不可继承。
        let handle = unsafe {
            SetLastError(0);
            CreateEventW(ptr::null(), 1, 0, wide.as_ptr())
        };
        let status = io::Error::last_os_error();
        if handle.is_null() {
            return Err(status);
        }
        // 创建成功后由 OwnedHandle 管理事件句柄。
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        if status.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "managed service drain event already exists",
            ));
        }
        Ok(Self(handle))
    }

    pub(in super::super) async fn wait(&self) {
        loop {
            // 非阻塞查询其状态，避免停机等待占住运行时线程。
            let status = unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) };
            if matches!(status, WAIT_OBJECT_0 | WAIT_FAILED) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn open(name: &[u16]) -> io::Result<Option<OwnedHandle>> {
    // 只请求既有事件的置位权限，缺失事件不会被调用者创建。
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if !handle.is_null() {
        return Ok(Some(unsafe { OwnedHandle::from_raw_handle(handle) }));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
        Ok(None)
    } else {
        Err(error)
    }
}

pub(super) fn stop(name: &str) -> io::Result<()> {
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    if !signal(&wide)? {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(90);
    while open(&wide)?.is_some() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for CodeAgent to drain timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub(super) fn notify(name: &str) -> io::Result<()> {
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    signal(&wide).map(|_| ())
}

fn signal(name: &[u16]) -> io::Result<bool> {
    let Some(handle) = open(name)? else {
        return Ok(false);
    };
    // 置位后释放本进程句柄，事件消失表示托管服务已释放最后一个句柄。
    if unsafe { SetEvent(handle.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(true)
}

#[cfg(test)]
#[path = "../../../tests/unit/cli/service_manager/stop_event/tests.rs"]
mod tests;
