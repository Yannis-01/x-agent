//! 在托管任务的交互会话内使用 Windows 系统通知区域。

use super::*;
use std::ptr::null_mut;
use windows_sys::Win32::UI::{
    Shell::{
        NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE,
        NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
    },
    WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetShellWindow, IDI_INFORMATION,
        LoadIconW, MSG, PM_REMOVE, PeekMessageW,
    },
};

struct Icon {
    data: NOTIFYICONDATAW,
    registered: bool,
}

impl Drop for Icon {
    fn drop(&mut self) {
        // 退出或中断后移除任务栏资源。窗口由创建它的同一线程销毁。
        unsafe {
            if self.registered {
                Shell_NotifyIconW(NIM_DELETE, &self.data);
            }
            DestroyWindow(self.data.hWnd);
        }
    }
}

pub(super) fn deliver(notice: DesktopNotice, shutdown: &watch::Receiver<bool>) -> io::Result<()> {
    if unsafe { GetShellWindow() }.is_null() {
        return Err(io::ErrorKind::NotConnected.into());
    }
    // 使用系统预注册的窗口类。窗口保持隐藏，不抢占前台焦点。
    let window = unsafe {
        CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            std::ptr::null(),
        )
    };
    if window.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut icon = Icon {
        data: NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP,
            hIcon: unsafe { LoadIconW(null_mut(), IDI_INFORMATION) },
            ..NOTIFYICONDATAW::default()
        },
        registered: false,
    };
    fill(&mut icon.data.szTip, "CodeAgent");
    if icon.data.hIcon.is_null() || unsafe { Shell_NotifyIconW(NIM_ADD, &icon.data) } == 0 {
        return Err(io::ErrorKind::NotConnected.into());
    }
    icon.registered = true;
    icon.data.uFlags = NIF_INFO;
    icon.data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
    fill(&mut icon.data.szInfoTitle, notice.title());
    fill(&mut icon.data.szInfo, notice.body());
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &icon.data) } == 0 {
        return Err(io::ErrorKind::NotConnected.into());
    }
    // Shell 接收即表示已提交，系统有权按免打扰或锁屏策略隐藏提示。
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut message = MSG::default();
    while !stopping(shutdown) && Instant::now() < deadline {
        for _ in 0..16 {
            if unsafe { PeekMessageW(&mut message, window, 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            unsafe { DispatchMessageW(&message) };
        }
        thread::sleep(CHECK);
    }
    Ok(())
}

fn fill(buffer: &mut [u16], value: &str) {
    // 固定文案上限小于 Shell 字段容量，末尾始终保留 NUL。
    let capacity = buffer.len() - 1;
    for (target, code) in buffer[..capacity].iter_mut().zip(value.encode_utf16()) {
        *target = code;
    }
}
