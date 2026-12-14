//! Registry values are read literally, including unexpanded %NAME% references.

use environment_management_contracts::Scope;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Error, ErrorKind},
    os::windows::ffi::{OsStrExt, OsStringExt},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
    System::Registry::{REG_EXPAND_SZ, REG_SZ, RegQueryValueExW},
    UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_SETTINGCHANGE,
    },
};
use winreg::{
    HKCU, HKLM, RegKey,
    enums::{KEY_QUERY_VALUE, KEY_SET_VALUE, RegType},
    types::ToRegValue,
};

// Limits in UTF-16 code units, excluding the terminating NUL.
const MAX_NAME: usize = 16_383;
const MAX_VALUE: usize = 32_767;

fn location(scope: Scope) -> io::Result<(&'static RegKey, &'static str)> {
    match scope {
        Scope::User => Ok((HKCU, "Environment")),
        Scope::System => Ok((
            HKLM,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        )),
        Scope::Temporary => Err(ErrorKind::InvalidInput.into()),
    }
}

fn validate(name: &str, value: Option<&OsStr>) -> io::Result<()> {
    if name.is_empty()
        || name.contains(['=', '\0'])
        || name.encode_utf16().count() > MAX_NAME
        || value.is_some_and(|value| {
            value.as_encoded_bytes().contains(&0) || value.encode_wide().count() > MAX_VALUE
        })
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(())
}

pub(crate) fn read(scope: Scope, name: &str) -> io::Result<Option<OsString>> {
    validate(name, None)?;
    let (root, path) = location(scope)?;
    let key = match root.open_subkey_with_flags(path, KEY_QUERY_VALUE) {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(query(&key, name)?.map(|(_, value)| value))
}

pub(crate) fn write(scope: Scope, name: &str, value: Option<&OsStr>) -> io::Result<()> {
    validate(name, value)?;
    let (root, path) = location(scope)?;
    let access = KEY_QUERY_VALUE | KEY_SET_VALUE;
    let key = match root.open_subkey_with_flags(path, access) {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if value.is_none() {
                return Ok(());
            }
            if !matches!(scope, Scope::User) {
                return Err(error);
            }
            root.create_subkey_with_flags(path, access)?.0
        }
        Err(error) => return Err(error),
    };
    if update(&key, name, value)? {
        notify();
    }
    Ok(())
}

// Read type and contents together, with a fixed upper bound even for corrupt values.
fn query(key: &RegKey, name: &str) -> io::Result<Option<(RegType, OsString)>> {
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let mut words = vec![0u16; MAX_VALUE + 1];
    let mut bytes = size_of_val(words.as_slice()) as u32;
    let mut kind = 0;
    // SAFETY: key stays open, name is terminated and bytes describes the writable buffer.
    let status = unsafe {
        RegQueryValueExW(
            key.raw_handle(),
            name.as_ptr(),
            ptr::null(),
            &mut kind,
            words.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND => return Ok(None),
        ERROR_MORE_DATA => return Err(ErrorKind::InvalidData.into()),
        ERROR_SUCCESS => {}
        code => return Err(Error::from_raw_os_error(code as i32)),
    }
    let kind = match kind {
        REG_SZ => RegType::REG_SZ,
        REG_EXPAND_SZ => RegType::REG_EXPAND_SZ,
        _ => return Err(ErrorKind::InvalidData.into()),
    };
    if !bytes.is_multiple_of(2) {
        return Err(ErrorKind::InvalidData.into());
    }
    // RegQueryValueExW can return unterminated text. Never scan beyond the result.
    let data = &words[..bytes as usize / 2];
    let text = data.strip_suffix(&[0]).unwrap_or(data);
    if text.contains(&0) || text.len() > MAX_VALUE {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(Some((kind, OsString::from_wide(text))))
}

fn update(key: &RegKey, name: &str, value: Option<&OsStr>) -> io::Result<bool> {
    let previous = query(key, name)?;
    if previous.as_ref().map(|(_, text)| text.as_os_str()) == value {
        return Ok(false);
    }
    if let Some(value) = value {
        let mut raw = value.to_reg_value();
        if let Some((kind, _)) = previous {
            raw.vtype = kind;
        }
        key.set_raw_value(name, &raw)?;
    } else if let Err(error) = key.delete_value(name) {
        if error.kind() == ErrorKind::NotFound {
            return Ok(false);
        }
        return Err(error);
    }
    Ok(true)
}

fn notify() {
    // The registry change has committed. A hung window cannot roll it back.
    // SAFETY: the message and its NUL-terminated argument use static storage.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            windows_sys::w!("Environment") as isize,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            200,
            ptr::null_mut(),
        );
    }
}

#[cfg(test)]
#[path = "../../tests/unit/host/windows.rs"]
mod tests;
