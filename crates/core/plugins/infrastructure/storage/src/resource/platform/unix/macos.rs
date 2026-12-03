//! Darwin 卷能力查询及基于系统 Unicode 规则的文件名比较。
use super::*;
use std::{ffi::c_void, mem::MaybeUninit, os::fd::AsRawFd};

#[repr(C)]
struct VolumeCapabilities {
    length: u32,
    value: libc::vol_capabilities_attr_t,
}

pub(super) fn case_sensitive(handle: &File) -> Result<bool, StorageError> {
    let mut attributes = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut result = MaybeUninit::<VolumeCapabilities>::zeroed();
    // SAFETY: 有效的目录描述符用于确定卷；attrlist 请求的内容
    // 恰好对应固定大小的卷能力结果，
    // 其中包括 u32 类型的长度字段。这个仅含整数的缓冲区预先清零，
    // 因此遇到较短的响应时，也能在读取能力字段前安全检查并拒绝。
    let result = unsafe {
        if libc::fgetattrlist(
            handle.as_raw_fd(),
            (&raw mut attributes).cast(),
            result.as_mut_ptr().cast(),
            size_of::<VolumeCapabilities>(),
            0,
        ) != 0
        {
            return Err(open_error(io::Error::last_os_error()));
        }
        result.assume_init()
    };
    if usize::try_from(result.length).ok() != Some(size_of::<VolumeCapabilities>()) {
        return Err(StorageError::InvalidPath(
            "unexpected volume capabilities result".into(),
        ));
    }
    let valid = result
        .value
        .valid
        .get(libc::VOL_CAPABILITIES_FORMAT)
        .copied()
        .unwrap_or(0);
    let capabilities = result
        .value
        .capabilities
        .get(libc::VOL_CAPABILITIES_FORMAT)
        .copied()
        .unwrap_or(0);
    if valid & libc::VOL_CAP_FMT_CASE_SENSITIVE == 0 {
        return Err(StorageError::InvalidPath(
            "volume does not report name comparison rules".into(),
        ));
    }
    Ok(capabilities & libc::VOL_CAP_FMT_CASE_SENSITIVE != 0)
}

type StringRef = *mut c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(
        allocator: *const c_void,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> StringRef;
    fn CFStringCreateMutableCopy(
        allocator: *const c_void,
        max_length: isize,
        string: StringRef,
    ) -> StringRef;
    fn CFStringFold(string: StringRef, flags: usize, locale: *const c_void);
    fn CFStringNormalize(string: StringRef, form: isize);
    fn CFStringGetLength(string: StringRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(string: StringRef, buffer: *mut i8, size: isize, encoding: u32) -> u8;
    fn CFRelease(value: StringRef);
}

struct OwnedString(StringRef);

impl Drop for OwnedString {
    fn drop(&mut self) {
        // SAFETY: 每个非空的 Create 返回值都由唯一对象持有，且始终在当前线程使用。
        unsafe {
            CFRelease(self.0);
        }
    }
}

pub(super) fn key_name(name: &OsStr, case_sensitive: bool) -> Result<OsString, StorageError> {
    let text = name
        .to_str()
        .ok_or_else(|| StorageError::InvalidPath("filename is not valid UTF-8".into()))?;
    let length =
        isize::try_from(text.len()).map_err(|_| StorageError::ResourceLimit("filename bytes"))?;
    const UTF8: u32 = 0x0800_0100;
    // SAFETY: 输入包含 length 个有效的 UTF-8 字节。CoreFoundation 会复制这些
    // 字节；返回空指针表示分配失败。之后均通过持有所有权的对象使用字符串，
    // 所有字符串在后续调用期间均有效。Fold 遵循系统 Unicode 规则；对于
    // 大小写敏感的卷保留大小写；规范分解用于归并 Darwin 中等价的 Unicode 文件名。
    unsafe {
        let source = CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), length, UTF8, 0);
        if source.is_null() {
            return Err(StorageError::ResourceLimit("filename normalization"));
        }
        let source = OwnedString(source);
        let key = CFStringCreateMutableCopy(std::ptr::null(), 0, source.0);
        if key.is_null() {
            return Err(StorageError::ResourceLimit("filename normalization"));
        }
        let key = OwnedString(key);
        if !case_sensitive {
            CFStringFold(key.0, 1, std::ptr::null());
        }
        CFStringNormalize(key.0, 0); // 使用 kCFStringNormalizationFormD，转换为规范分解形式。
        let maximum = CFStringGetMaximumSizeForEncoding(CFStringGetLength(key.0), UTF8);
        let capacity = usize::try_from(maximum)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(StorageError::ResourceLimit("normalized filename bytes"))?;
        let size = isize::try_from(capacity)
            .map_err(|_| StorageError::ResourceLimit("normalized filename bytes"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| StorageError::ResourceLimit("normalized filename allocation"))?;
        // 上面已经预留了全部容量，其中包含 C 字符串结束符的位置。
        bytes.resize(capacity, 0_u8);
        if CFStringGetCString(key.0, bytes.as_mut_ptr().cast(), size, UTF8) == 0 {
            return Err(StorageError::InvalidPath(
                "cannot normalize filename".into(),
            ));
        }
        let value = std::ffi::CStr::from_bytes_until_nul(&bytes)
            .map_err(|_| StorageError::InvalidPath("invalid normalized filename".into()))?;
        let text = value.to_str().map_err(|_| {
            StorageError::InvalidPath("invalid normalized filename encoding".into())
        })?;
        let mut name = OsString::new();
        name.try_reserve_exact(text.len())
            .map_err(|_| StorageError::ResourceLimit("normalized filename allocation"))?;
        name.push(text);
        Ok(name)
    }
}
