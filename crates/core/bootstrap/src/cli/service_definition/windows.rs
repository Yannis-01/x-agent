//! Windows 当前用户登录任务定义。

use super::{LaunchSpec, xml};

pub(super) fn render(spec: &LaunchSpec<'_>, sid: &str) -> String {
    let executable = xml(spec.executable);
    let launcher = spec
        .release_root
        .map(|root| {
            let registration = spec
                .launcher_registration()
                .map(|flag| format!(" {flag}"))
                .unwrap_or_default();
            format!("--root {}{registration} -- ", xml(&quote_arg(root)))
        })
        .unwrap_or_default();
    let directory = xml(&quote_arg(spec.data_dir));
    let bind = spec.bind;
    let sid = xml(sid);
    let registration = spec
        .installation
        .map(|id| {
            let marker = crate::cli::service_manager::ownership::marker(id);
            format!(r"<Description>{marker}</Description><URI>\CodeAgent-{id}</URI>")
        })
        .unwrap_or_else(|| "<Description>CodeAgent local service</Description>".to_owned());
    let managed = if spec.installation.is_some() {
        " --managed-service"
    } else {
        ""
    };
    let extra = xml(&spec
        .extra_arguments
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[flag, value]| format!(" {flag} {}", quote_arg(value)))
        .collect::<String>());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>{registration}</RegistrationInfo>
  <Triggers><LogonTrigger><UserId>{sid}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="CodeAgentLocalUser">
    <UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <AllowHardTerminate>false</AllowHardTerminate>
  </Settings>
  <Actions Context="CodeAgentLocalUser"><Exec>
    <Command>{executable}</Command>
    <Arguments>{launcher}--data-dir {directory} --bind {bind} --windows-client-credentials{managed}{extra}</Arguments>
  </Exec></Actions>
</Task>
"#
    )
}

fn quote_arg(value: &str) -> String {
    // CreateProcess 参数中的反斜杠只在内嵌引号和结尾引号前翻倍。
    let mut result = String::from("\"");
    let mut trailing = 0;
    for c in value.chars() {
        if c == '\\' {
            trailing += 1;
            continue;
        }
        let count = if c == '"' { trailing * 2 + 1 } else { trailing };
        result.extend(std::iter::repeat_n('\\', count));
        result.push(c);
        trailing = 0;
    }
    result.extend(std::iter::repeat_n('\\', trailing * 2));
    result.push('"');
    result
}

#[cfg(windows)]
pub(super) fn current_user_sid() -> std::io::Result<String> {
    use std::{io, ptr, slice};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, LocalFree},
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    struct UserToken(HANDLE);
    impl Drop for UserToken {
        fn drop(&mut self) {
            // 句柄由成功的 OpenProcessToken 调用交付。
            unsafe { CloseHandle(self.0) };
        }
    }

    struct WindowsString(*mut u16);
    impl Drop for WindowsString {
        fn drop(&mut self) {
            // ConvertSidToStringSidW 的返回缓冲区由 LocalFree 释放。
            unsafe { LocalFree(self.0.cast()) };
        }
    }

    let mut token = ptr::null_mut();
    // 查询当前进程令牌的实际账户，任务定义不接受调用参数指定其他用户。
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = UserToken(token);

    // TOKEN_USER 和 SID 共用系统写入的缓冲区。使用 usize 确保结构体对齐。
    let mut buffer = [0_usize; 64];
    let mut length = 0;
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if (length as usize) < size_of::<TOKEN_USER>() {
        return Err(super::invalid("Windows account token lacks a user SID"));
    }
    let account = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut sid = ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(account.User.Sid, &mut sid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let sid = WindowsString(sid);
    // 系统交付以零结尾的字符串，在 WindowsString 释放前读取。
    if sid.0.is_null() {
        return Err(super::invalid("Windows account SID is unavailable"));
    }
    let mut len = 0;
    while unsafe { *sid.0.add(len) } != 0 {
        len += 1;
    }
    let account_sid = String::from_utf16(unsafe { slice::from_raw_parts(sid.0, len) })
        .map_err(|_| super::invalid("Windows account SID is invalid"))?;
    if matches!(account_sid.as_str(), "S-1-5-18" | "S-1-5-19" | "S-1-5-20") {
        return Err(super::invalid(
            "service definition requires a Windows user account",
        ));
    }
    Ok(account_sid)
}
