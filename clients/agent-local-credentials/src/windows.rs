//! Windows Credential Manager 的系统调用边界。

use super::{CredentialError, MAX_MODEL_CREDENTIAL_BYTES, SecretBlob, SystemBackend, VaultBackend};
use std::{io, ptr, slice};
use windows_sys::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_PERSIST_SESSION, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredFree, CredReadW, CredWriteW,
    },
};

struct ReadCredential(*mut CREDENTIALW);

impl Drop for ReadCredential {
    fn drop(&mut self) {
        // CredReadW 交付的系统分配由 CredFree 释放。
        unsafe { CredFree(self.0.cast()) };
    }
}

impl VaultBackend for SystemBackend {
    fn read_secret(&self, target: &str) -> Result<Option<SecretBlob>, CredentialError> {
        let target = wide_target(target);
        let mut credential = ptr::null_mut();
        // UTF-16 名称以零结尾，输出指针在整个调用期间有效。
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
            return missing_or_error();
        }
        if credential.is_null() {
            return Err(CredentialError::InvalidCredential);
        }
        let credential = ReadCredential(credential);
        // 调用成功后，系统对象及其数据在 ReadCredential 析构前均有效。
        let record = unsafe { &*credential.0 };
        let length = record.CredentialBlobSize as usize;
        if !(1..=MAX_MODEL_CREDENTIAL_BYTES).contains(&length) || record.CredentialBlob.is_null() {
            return Err(CredentialError::InvalidCredential);
        }
        let value = unsafe { slice::from_raw_parts(record.CredentialBlob, length) };
        Ok(Some(SecretBlob::new(value.to_owned())))
    }

    fn write_secret(&self, target: &str, blob: &mut [u8]) -> Result<(), CredentialError> {
        let persist = if target.starts_with(super::managed::PREFIX)
            || target.starts_with(super::model::PREFIX)
        {
            CRED_PERSIST_LOCAL_MACHINE
        } else {
            CRED_PERSIST_SESSION
        };
        let mut target = wide_target(target);
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: persist,
            ..CREDENTIALW::default()
        };
        // 名称和数据缓冲区在调用返回前存活。设备令牌仅在本次登录会话可用。
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(CredentialError::Platform(io::Error::last_os_error()));
        }
        Ok(())
    }

    fn delete_secret(&self, target: &str) -> Result<(), CredentialError> {
        let target = wide_target(target);
        // 固定命名空间和回环端点生成的名称只定位 CodeAgent 的一条缓存。
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            missing_or_error::<()>()?;
        }
        Ok(())
    }
}

fn wide_target(target: &str) -> Vec<u16> {
    target.encode_utf16().chain([0]).collect()
}

fn missing_or_error<T>() -> Result<Option<T>, CredentialError> {
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
        Ok(None)
    } else {
        Err(CredentialError::Platform(error))
    }
}
