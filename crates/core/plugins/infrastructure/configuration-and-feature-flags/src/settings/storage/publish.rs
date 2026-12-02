use super::platform::Directory;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
};

pub(super) enum Failure {
    Atomic(io::Error),
    After(&'static str),
}

pub(super) struct Draft<'a> {
    directory: &'a Directory,
    name: OsString,
    armed: bool,
}
impl Drop for Draft<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.directory.remove(&self.name);
        }
    }
}

pub(super) fn stage<'a>(
    dir: &'a Directory,
    existing: Option<&File>,
    bytes: &[u8],
) -> io::Result<Draft<'a>> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
    let mut draft_name = OsString::from(format!(".cac-write-{:032x}", u128::from_ne_bytes(nonce)));
    draft_name.push(".tmp");
    let mut file = dir.create_private(&draft_name)?;
    let draft = Draft {
        directory: dir,
        name: draft_name,
        armed: true,
    };
    file.write_all(bytes)?;
    dir.preserve_access(existing, &file)?;
    file.sync_all()?;
    Ok(draft)
}

impl Draft<'_> {
    pub(super) fn publish(mut self, target: &OsStr, exists: bool) -> Result<(), Failure> {
        self.directory
            .publish(&self.name, target, exists)
            .map_err(Failure::Atomic)?;
        // The staging name has been consumed by the rename; never unlink it after publication.
        self.armed = false;
        self.directory
            .sync()
            .map_err(|_| Failure::After("sync_directory"))
    }
}
