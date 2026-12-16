//! Each ACP process exclusively owns its runtime databases. Transcripts use the
//! original session root and an OS lease per editable session.
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

pub(in crate::cli) struct Instance {
    pub(in crate::cli) directory: PathBuf,
    _reservation: File,
}

impl Instance {
    pub(in crate::cli) fn reserve(root: &Path) -> io::Result<Self> {
        let pool = root.join("acp-instances");
        core_bootstrap_runtime::host::create_data_dir(&pool)?;
        for index in 0..=u32::MAX {
            let lock = lock(&pool.join(format!("{index}.lock")));
            match lock {
                Ok(file) => {
                    return Ok(Self {
                        directory: if index == 0 {
                            root.to_owned()
                        } else {
                            pool.join(index.to_string())
                        },
                        _reservation: file,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other("no available ACP instance"))
    }
}

pub(super) fn claim_session(root: &Path, id: &str) -> io::Result<File> {
    let leases = root.join("acp-instances/sessions");
    core_bootstrap_runtime::host::create_data_dir(&leases)?;
    lock(&leases.join(hex::encode(Sha256::digest(id.as_bytes())))).map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            io::Error::new(
                error.kind(),
                "session is already open in another ACP window",
            )
        } else {
            error
        }
    })
}

fn lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}
