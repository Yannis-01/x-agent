//! 通过 Security.framework 访问当前用户的 Keychain。

use super::{CredentialError, MAX_MODEL_CREDENTIAL_BYTES, SecretBlob, SystemBackend, VaultBackend};
use std::{ffi::c_void, io, ptr, slice};

const ACCOUNT: &[u8] = b"CodeAgent";
const NOT_FOUND: i32 = -25300;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecKeychainFindGenericPassword(
        keychain: *const c_void,
        service_length: u32,
        service: *const u8,
        account_length: u32,
        account: *const u8,
        password_length: *mut u32,
        password: *mut *mut c_void,
        item: *mut *mut c_void,
    ) -> i32;
    fn SecKeychainAddGenericPassword(
        keychain: *const c_void,
        service_length: u32,
        service: *const u8,
        account_length: u32,
        account: *const u8,
        password_length: u32,
        password: *const u8,
        item: *mut *mut c_void,
    ) -> i32;
    fn SecKeychainItemModifyAttributesAndData(
        item: *mut c_void,
        attributes: *const c_void,
        length: u32,
        password: *const u8,
    ) -> i32;
    fn SecKeychainItemFreeContent(attributes: *mut c_void, password: *mut c_void) -> i32;
    fn SecKeychainItemDelete(item: *mut c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *mut c_void);
}

#[derive(Default)]
struct Entry {
    item: *mut c_void,
    password: *mut c_void,
    length: u32,
}

impl Drop for Entry {
    fn drop(&mut self) {
        // 返回的密码缓冲区和 Keychain 对象分别使用原生释放函数。
        unsafe {
            if !self.password.is_null() {
                SecKeychainItemFreeContent(ptr::null_mut(), self.password);
            }
            if !self.item.is_null() {
                CFRelease(self.item);
            }
        }
    }
}

fn find(target: &str, read_password: bool) -> Result<Option<Entry>, CredentialError> {
    let mut entry = Entry::default();
    let (length, password) = if read_password {
        (&raw mut entry.length, &raw mut entry.password)
    } else {
        (ptr::null_mut(), ptr::null_mut())
    };
    // 所有输入使用显式长度，输出缓冲区由 Entry 管理。
    let status = unsafe {
        SecKeychainFindGenericPassword(
            ptr::null(),
            target.len() as u32,
            target.as_ptr(),
            ACCOUNT.len() as u32,
            ACCOUNT.as_ptr(),
            length,
            password,
            &mut entry.item,
        )
    };
    match status {
        0 if !entry.item.is_null() => Ok(Some(entry)),
        NOT_FOUND => Ok(None),
        _ => Err(platform_failed(status)),
    }
}

impl VaultBackend for SystemBackend {
    fn read_secret(&self, target: &str) -> Result<Option<SecretBlob>, CredentialError> {
        let Some(entry) = find(target, true)? else {
            return Ok(None);
        };
        let length = entry.length as usize;
        if !(1..=MAX_MODEL_CREDENTIAL_BYTES).contains(&length) || entry.password.is_null() {
            return Err(CredentialError::InvalidCredential);
        }
        // 密码指针由系统交付，长度核对后立即复制到可清零缓冲区。
        let value = unsafe { slice::from_raw_parts(entry.password.cast(), length) };
        Ok(Some(SecretBlob::new(value.to_owned())))
    }

    fn write_secret(&self, target: &str, blob: &mut [u8]) -> Result<(), CredentialError> {
        let existing = find(target, false)?;
        // 密码仅通过内存交给 Keychain，不进入启动参数。
        let status = unsafe {
            match &existing {
                Some(entry) => SecKeychainItemModifyAttributesAndData(
                    entry.item,
                    ptr::null(),
                    blob.len() as u32,
                    blob.as_ptr(),
                ),
                None => SecKeychainAddGenericPassword(
                    ptr::null(),
                    target.len() as u32,
                    target.as_ptr(),
                    ACCOUNT.len() as u32,
                    ACCOUNT.as_ptr(),
                    blob.len() as u32,
                    blob.as_ptr(),
                    ptr::null_mut(),
                ),
            }
        };
        checked(status)
    }

    fn delete_secret(&self, target: &str) -> Result<(), CredentialError> {
        let Some(entry) = find(target, false)? else {
            return Ok(());
        };
        // 只删除精确匹配命名空间及账户的条目。
        checked(unsafe { SecKeychainItemDelete(entry.item) })
    }
}

fn checked(status: i32) -> Result<(), CredentialError> {
    if status == 0 {
        Ok(())
    } else {
        Err(platform_failed(status))
    }
}

fn platform_failed(status: i32) -> CredentialError {
    CredentialError::Platform(io::Error::other(format!(
        "Keychain operation failed ({status})"
    )))
}
