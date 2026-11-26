//! 从已打开目录句柄核对当前用户所有权和私有 DACL。

use std::{
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetTokenInformation,
        IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

struct Descriptor(*mut core::ffi::c_void);

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // GetSecurityInfo 交付的缓冲区由 LocalFree 释放。
            unsafe { LocalFree(self.0) };
        }
    }
}

pub(super) fn create_private_directory(path: &Path) -> io::Result<()> {
    let security = private_descriptor(true)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0,
        bInheritHandle: 0,
    };
    let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { CreateDirectoryW(path.as_ptr(), &attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Set the owner at creation time. An elevated token's default owner may be the
/// Administrators group even inside a directory owned by the current user.
/// CREATE_NEW never changes an existing file's owner, permissions or contents.
pub(super) fn create_private_file(path: &Path, flags: u32) -> io::Result<File> {
    let security = private_descriptor(false)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0,
        bInheritHandle: 0,
    };
    let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // Match std OpenOptions read/write sharing, while assigning a protected DACL
    // and explicit current-user owner before any bytes become visible.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | flags,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn private_descriptor(inherit: bool) -> io::Result<Descriptor> {
    let token = current_user()?;
    let user = unsafe { (*token.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut raw_sid = ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user, &mut raw_sid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SID 及安全描述符都由系统分配，保持存活直至目录创建完成。
    let _sid_owner = Descriptor(raw_sid.cast());
    let end = (0..256)
        .find(|index| unsafe { *raw_sid.add(*index) } == 0)
        .ok_or_else(private_required)?;
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(raw_sid, end) });
    let inheritance = if inherit { "OICI" } else { "" };
    let descriptor: Vec<_> = format!(
        "O:{sid}D:P(A;{inheritance};FA;;;{sid})(A;{inheritance};FA;;;SY)(A;{inheritance};FA;;;BA)"
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    let mut security = Descriptor(ptr::null_mut());
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor.as_ptr(),
            SDDL_REVISION_1,
            &mut security.0,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(security)
}

pub(super) fn require_private_owner(directory: &File) -> io::Result<()> {
    let mut owner = ptr::null_mut();
    let mut acl = ptr::null_mut();
    let mut descriptor = Descriptor(ptr::null_mut());
    // 所有输出指针和目录句柄在系统调用期间有效，描述符负责结果寿命。
    let status = unsafe {
        GetSecurityInfo(
            directory.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor.0,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let token = current_user()?;
    // GetTokenInformation 的输出按本机指针对齐，并一直保留到所有 SID 比对之后。
    let user = unsafe { (*token.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    if owner.is_null() || acl.is_null() || unsafe { EqualSid(owner, user) } == 0 {
        return Err(private_required());
    }
    require_private_dacl(acl, user)
}

pub(super) fn current_user() -> io::Result<Vec<usize>> {
    let mut handle = ptr::null_mut();
    // 只请求本进程令牌的查询权限，成功后转交 OwnedHandle 管理。
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut length = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut length,
        )
    };
    if (length as usize) < size_of::<TOKEN_USER>() {
        return Err(private_required());
    }
    let mut buffer = vec![0_usize; (length as usize).div_ceil(size_of::<usize>())];
    // 输出容量由上一次查询确定，缓冲区对齐满足 TOKEN_USER 的读取要求。
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}

fn require_private_dacl(acl: *const ACL, user: PSID) -> io::Result<()> {
    let mut information = ACL_SIZE_INFORMATION::default();
    // ACL 由已验证的系统描述符持有。系统查询为逐条 ACE 读取提供边界。
    if unsafe {
        GetAclInformation(
            acl,
            (&raw mut information).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    for index in 0..information.AceCount {
        let mut ace = ptr::null_mut();
        if unsafe { GetAce(acl, index, &mut ace) } == 0 || ace.is_null() {
            return Err(private_required());
        }
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        match header.AceType {
            // 普通拒绝 ACE 不授予访问；条件或对象 ACE 需要另行校验语义。
            1 => continue,
            0 => {}
            _ => return Err(private_required()),
        }
        let offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        let record_size = usize::from(header.AceSize);
        if record_size < offset + 8 {
            return Err(private_required());
        }
        // SID 的固定头是 8 字节。先检查子授权数量，再传递有效范围中的 SID。
        let sid = unsafe { ace.cast::<u8>().add(offset) };
        let sid_size = 8 + 4 * usize::from(unsafe { *sid.add(1) });
        if offset + sid_size > record_size {
            return Err(private_required());
        }
        let trusted = unsafe {
            EqualSid(sid.cast(), user) != 0
                || IsWellKnownSid(sid.cast(), WinLocalSystemSid) != 0
                || IsWellKnownSid(sid.cast(), WinBuiltinAdministratorsSid) != 0
        };
        if !trusted {
            return Err(private_required());
        }
    }
    Ok(())
}

fn private_required() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "attachment directory must be owned by the current user and private",
    )
}
