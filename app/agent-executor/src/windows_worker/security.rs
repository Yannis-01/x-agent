//! AppContainer SID 与专属 IPC/工件 DACL，按原生对象生命周期释放。

use std::{
    ffi::c_void,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        },
        EqualSid, FreeSid, GetTokenInformation,
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        PSID, SECURITY_ATTRIBUTES, TOKEN_APPCONTAINER_INFORMATION, TOKEN_GROUPS,
        TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, TokenAppContainerSid, TokenCapabilities,
        TokenUser,
    },
    System::{
        Com::CoTaskMemFree,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
    UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
};

pub(super) struct ContainerSid {
    pub(super) raw: PSID,
    name: Vec<u16>,
}

impl ContainerSid {
    pub(super) fn create(id: &str) -> io::Result<Self> {
        let name: Vec<_> = format!("CodeAgent.Worker.{id}")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut sid = ptr::null_mut();
        // Windows 为每次启动建立独立用户容器配置，进程结束后由监督器清理。
        let result = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                ptr::null(),
                0,
                &mut sid,
            )
        };
        if result < 0 || sid.is_null() {
            return Err(io::Error::other(format!(
                "could not create AppContainer profile (HRESULT {result:#010x})"
            )));
        }
        Ok(Self { raw: sid, name })
    }

    pub(super) fn name(&self) -> io::Result<String> {
        sid_text(self.raw)
    }

    pub(super) fn check_process(&self, process: HANDLE) -> io::Result<()> {
        let token = query_token(process)?;
        let identity = token_information(
            &token,
            TokenAppContainerSid,
            size_of::<TOKEN_APPCONTAINER_INFORMATION>(),
        )?;
        // TOKEN_GROUPS 的末尾是变长数组。空能力列表只需返回计数，不一定包含首个条目。
        let capabilities = token_information(&token, TokenCapabilities, size_of::<u32>())?;
        // Windows 应用能力和 SID 以实际子进程令牌为准，核对通过才允许运行。
        let sid = unsafe {
            (*identity.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer
        };
        let count = unsafe { *capabilities.as_ptr().cast::<u32>() };
        let matches = !sid.is_null() && unsafe { EqualSid(self.raw, sid) } != 0;
        // 嵌套 AppContainer 允许 Windows 添加根包的组 SID，它与网络等命名能力不同。
        let own_capability = count == 1 && capabilities.bytes >= size_of::<TOKEN_GROUPS>() && {
            let package = self.name()?;
            let digest = package
                .strip_prefix("S-1-15-2-")
                .ok_or_else(|| io::Error::other("invalid Worker container SID"))?;
            let parent = digest.split('-').take(7).collect::<Vec<_>>().join("-");
            // 只有确认实际返回长度包含首个条目时，才读取系统提供的 SID 指针。
            let groups = unsafe { &*capabilities.as_ptr().cast::<TOKEN_GROUPS>() };
            sid_text(groups.Groups[0].Sid)? == format!("S-1-15-3-{parent}")
        };
        if !matches || (count != 0 && !own_capability) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Worker AppContainer token differs from policy",
            ));
        }
        Ok(())
    }
}

impl Drop for ContainerSid {
    fn drop(&mut self) {
        // 只删除本次生成的随机配置，不重用或删除任何已有配置。
        unsafe {
            FreeSid(self.raw);
            if !self.name.is_empty() {
                DeleteAppContainerProfile(self.name.as_ptr());
            }
        }
    }
}

// SID 仅用于同步创建进程。将释放名包装为独立保有对象，避免裸指针跨任务。
pub(super) struct AppContainerProfile(Vec<u16>);

impl ContainerSid {
    pub(super) fn into_profile(mut self) -> AppContainerProfile {
        AppContainerProfile(std::mem::take(&mut self.name))
    }
}

impl Drop for AppContainerProfile {
    fn drop(&mut self) {
        unsafe { DeleteAppContainerProfile(self.0.as_ptr()) };
    }
}

pub(super) fn current_user() -> io::Result<String> {
    let token = query_token(unsafe { GetCurrentProcess() })?;
    let information = token_information(&token, TokenUser, size_of::<TOKEN_USER>())?;
    let sid = unsafe { (*information.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    sid_text(sid)
}

fn query_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut raw = ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// 缓冲区以指针对齐，同时保留系统实际返回的字节数供变长记录边界检查。
struct TokenInformation {
    words: Vec<usize>,
    bytes: usize,
}

impl TokenInformation {
    fn as_ptr(&self) -> *const usize {
        self.words.as_ptr()
    }
}

fn token_information(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
    minimum: usize,
) -> io::Result<TokenInformation> {
    let mut length = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            ptr::null_mut(),
            0,
            &mut length,
        )
    };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if (length as usize) < minimum {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated Worker token information",
        ));
    }
    // 令牌信息含指针，按指针尺寸分配并维持缓冲区直到 SID 查验完成。
    let capacity = length as usize;
    let mut buffer = vec![0_usize; capacity.div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let bytes = length as usize;
    if !(minimum..=capacity).contains(&bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Worker token information length",
        ));
    }
    Ok(TokenInformation {
        words: buffer,
        bytes,
    })
}

fn sid_text(sid: PSID) -> io::Result<String> {
    let mut encoded = ptr::null_mut::<u16>();
    if unsafe { ConvertSidToStringSidW(sid, &mut encoded) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _allocation = LocalAllocation(encoded.cast());
    read_wide(encoded)
}

pub(super) fn local_app_data() -> io::Result<String> {
    let mut encoded = ptr::null_mut::<u16>();
    // AppContainer 创建需要标准 LocalAppData 路径，取自系统已知目录而不是父进程环境。
    let result =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut encoded) };
    if result < 0 || encoded.is_null() {
        return Err(io::Error::other(
            "Windows LocalAppData directory is unavailable",
        ));
    }
    let text = read_wide(encoded);
    unsafe { CoTaskMemFree(encoded.cast()) };
    text
}

fn read_wide(encoded: *const u16) -> io::Result<String> {
    // 系统 API 返回 NUL 终止的 SID 字符串。
    let length = (0..)
        .find(|offset| unsafe { *encoded.add(*offset) == 0 })
        .expect("terminated SID");
    String::from_utf16(unsafe { std::slice::from_raw_parts(encoded, length) })
        .map_err(io::Error::other)
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

pub(super) struct AccessPolicy(LocalAllocation);

impl AccessPolicy {
    pub(super) fn for_artifact(owner: &str, container: &str) -> io::Result<Self> {
        // 工件和启动目录仅授予特定容器读和执行权限。
        Self::from_sddl(&format!(
            "D:P(A;OICI;FA;;;{owner})(A;OICI;FRFX;;;{container})"
        ))
    }

    pub(super) fn for_pipe(owner: &str, container: &str) -> io::Result<Self> {
        // IPC 允许容器写入低完整性对象，访问者仍由限定 DACL 和实际子 PID 共同核对。
        Self::from_sddl(&format!(
            "D:P(A;;GA;;;{owner})(A;;GRGW;;;{container})S:(ML;;NW;;;LW)"
        ))
    }

    fn from_sddl(text: &str) -> io::Result<Self> {
        let encoded: Vec<_> = text.encode_utf16().chain([0]).collect();
        let mut descriptor = ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                encoded.as_ptr(),
                1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(LocalAllocation(descriptor)))
    }

    pub(super) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: 0,
        }
    }
}
