//! Windows trust and process handling for NSIS compatibility.

use super::{MAX_ARCHIVE, ReleaseInstall, archive::verify_digest_signature, invalid};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, Prefix},
    ptr::null_mut,
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_CANCELLED, ERROR_ELEVATION_REQUIRED, ERROR_LOCK_VIOLATION,
        ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION, ERROR_SHARING_VIOLATION,
    },
    Security::WinTrust::{
        WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
        WTD_CHOICE_FILE, WTD_DISABLE_MD2_MD4, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
        WinVerifyTrust,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
};

mod elevation;
mod process;

pub(crate) fn verify(
    path: &Path,
    expected: &[u8; 32],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> io::Result<[u8; 32]> {
    let (_file, digest) = open_verified(path, expected)?;
    verify_signature(&digest, signature, public_key)?;
    Ok(digest)
}

pub(crate) fn verify_signature(
    digest: &[u8; 32],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> io::Result<()> {
    verify_digest_signature(
        b"codeagent.release-windows-installer.v1\0",
        digest,
        signature,
        public_key,
    )
}

fn open_verified(path: &Path, expected: &[u8; 32]) -> io::Result<(File, [u8; 32])> {
    let mut file = open_installer(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid("Windows installer is not a regular file"));
    }
    let size = metadata.len();
    if !(64..=MAX_ARCHIVE).contains(&size) {
        return Err(invalid("invalid Windows installer length"));
    }
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    let pe_offset = u32::from_le_bytes(header[60..64].try_into().unwrap()) as u64;
    if &header[..2] != b"MZ" || !(64..=size - 4).contains(&pe_offset) {
        return Err(invalid("invalid Windows installer header"));
    }
    file.seek(SeekFrom::Start(pe_offset))?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    if &magic != b"PE\0\0" {
        return Err(invalid("invalid Windows installer PE signature"));
    }

    file.rewind()?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    let digest = hash.finalize().into();
    if expected != &digest {
        return Err(invalid("Windows installer SHA-256 does not match"));
    }

    file.rewind()?;
    verify_authenticode(path, &file)?;
    Ok((file, digest))
}

fn open_installer(path: &Path) -> io::Result<File> {
    for attempt in 1..=5 {
        match OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            Err(error)
                if attempt < 5
                    && matches!(
                        error.raw_os_error().map(|code| code as u32),
                        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                    ) =>
            {
                thread::sleep(Duration::from_secs(1));
            }
            result => return result,
        }
    }
    unreachable!("the final attempt always returns")
}

fn verify_authenticode(path: &Path, file: &File) -> io::Result<()> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: name.as_ptr(),
        hFile: file.as_raw_handle(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4,
        ..Default::default()
    };
    let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // The file handle, UTF-16 name and input structures stay live through state closure.
    let status = unsafe { WinVerifyTrust(null_mut(), &mut policy, (&raw mut data).cast()) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe { WinVerifyTrust(null_mut(), &mut policy, (&raw mut data).cast()) };
    if status != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Windows installer Authenticode rejected the file ({:#010x})",
                status as u32
            ),
        ));
    }
    Ok(())
}

pub(super) fn run(
    install: &ReleaseInstall,
    path: &Path,
    digest: &[u8; 32],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> io::Result<()> {
    // Retain the same read handle through process exit, denying writes and replacements.
    let (_verified, _) = open_verified(path, digest)?;
    verify_signature(digest, signature, public_key)?;
    let destination = destination_arg(&install.root)?;
    match process::spawn(path, &install.root, &destination) {
        Ok(process) => process.wait(),
        Err(error) if error.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED as i32) => {
            elevation::run(install, path, &destination)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn failure_reason(error: &io::Error) -> Option<&'static str> {
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_CANCELLED) => Some("windows_installer_elevation_cancelled"),
        Some(ERROR_REQUIRES_INTERACTIVE_WINDOWSTATION) => {
            Some("windows_installer_elevation_requires_interactive_session")
        }
        _ => None,
    }
}

fn local_path(path: &Path) -> io::Result<OsString> {
    let skip = match path.components().next() {
        Some(Component::Prefix(prefix)) if path.is_absolute() => match prefix.kind() {
            Prefix::Disk(_) => 0,
            Prefix::VerbatimDisk(_) => 4,
            _ => return Err(invalid("NSIS requires a local installation drive")),
        },
        _ => return Err(invalid("NSIS requires an absolute installation directory")),
    };
    let units: Vec<_> = path.as_os_str().encode_wide().skip(skip).collect();
    let local = OsString::from_wide(&units);
    // The shell and NSIS receive a drive path. Require it to name the same object.
    if Path::new(&local).canonicalize()? != path.canonicalize()? {
        return Err(invalid(
            "NSIS path changes when removing the Windows extended path prefix",
        ));
    }
    Ok(local)
}

fn destination_arg(root: &Path) -> io::Result<OsString> {
    // NSIS treats everything after the final, unquoted /D= as the installation directory.
    let units: Vec<_> = "/D="
        .encode_utf16()
        .chain(local_path(root)?.encode_wide())
        .collect();
    Ok(OsString::from_wide(&units))
}
