//! Protect and recover credentials for the service account.

use std::io;
use zeroize::Zeroizing;

#[cfg(not(windows))]
pub fn protect_settings_model_credential(_value: &str) -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "protected model credential storage is unavailable on this platform",
    ))
}

#[cfg(windows)]
pub fn protect_settings_model_credential(value: &str) -> io::Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{ptr, slice};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData},
    };

    let mut plaintext = Zeroizing::new(value.as_bytes().to_vec());
    let failed = || io::Error::other("could not protect model credential");
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len()).map_err(|_| failed())?,
        pbData: plaintext.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // Windows owns the output allocation and must release it with LocalFree.
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(failed());
    }
    let bytes = unsafe { slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let encoded = STANDARD.encode(bytes);
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(format!("dpapi:{encoded}"))
}

#[cfg(not(windows))]
pub fn unprotect_settings_model_credential(_value: &str) -> io::Result<Zeroizing<String>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "encrypted model credentials are unavailable on this platform",
    ))
}

#[cfg(windows)]
pub fn unprotect_settings_model_credential(value: &str) -> io::Result<Zeroizing<String>> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{ptr, slice};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
        },
    };
    use zeroize::Zeroize;

    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid encrypted model credential",
        )
    };
    let mut ciphertext = Zeroizing::new(
        STANDARD
            .decode(value.strip_prefix("dpapi:").unwrap_or(value))
            .map_err(|_| invalid())?,
    );
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len()).map_err(|_| invalid())?,
        pbData: ciphertext.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // Windows owns the output allocation and must release it with LocalFree.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(invalid());
    }
    let bytes = unsafe { slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
    let plaintext = std::str::from_utf8(bytes)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .map(|key| Zeroizing::new(key.to_owned()));
    bytes.zeroize();
    unsafe { LocalFree(output.pbData.cast()) };
    plaintext.ok_or_else(invalid)
}
