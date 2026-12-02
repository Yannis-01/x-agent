use super::{CryptoError, STANDARD};
use base64::Engine;
use std::{io, ptr, slice};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

pub(super) fn protect(text: &str) -> Result<String, CryptoError> {
    transform(text.as_bytes(), true, |bytes| Ok(STANDARD.encode(bytes)))
}

pub(super) fn unprotect(value: &str) -> Result<String, CryptoError> {
    let bytes = STANDARD.decode(value).map_err(|_| CryptoError::Format)?;
    transform(&bytes, false, |bytes| {
        String::from_utf8(bytes.to_vec()).map_err(|_| CryptoError::Format)
    })
}

fn transform(
    bytes: &[u8],
    encrypt: bool,
    decode: impl FnOnce(&[u8]) -> Result<String, CryptoError>,
) -> Result<String, CryptoError> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| CryptoError::Format)?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // DPAPI allocates the output with LocalAlloc and borrows the input buffer.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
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
        if ok == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let decoded = if output.cbData == 0 {
            decode(&[])
        } else {
            decode(slice::from_raw_parts(output.pbData, output.cbData as usize))
        };
        LocalFree(output.pbData.cast());
        decoded
    }
}
