use super::platform::Directory;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
};

pub(super) enum Failure {
    Before(io::Error),
    Atomic(io::Error),
    After(&'static str),
}

struct Draft<'a> {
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

pub(super) fn replace(
    dir: &Directory,
    name: &OsStr,
    existing: Option<&File>,
    bytes: &[u8],
) -> Result<(), Failure> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| Failure::Before(io::Error::other(e.to_string())))?;
    let mut draft_name = OsString::from(format!(".cac-write-{:032x}", u128::from_ne_bytes(nonce)));
    draft_name.push(".tmp");
    let mut file = dir.create_private(&draft_name).map_err(Failure::Before)?;
    let mut draft = Draft {
        directory: dir,
        name: draft_name,
        armed: true,
    };
    file.write_all(bytes).map_err(Failure::Before)?;
    dir.preserve_access(existing, &file)
        .map_err(Failure::Before)?;
    file.sync_all().map_err(Failure::Before)?;
    drop(file);
    dir.publish(&draft.name, name, existing.is_some())
        .map_err(Failure::Atomic)?;
    // The staging name has been consumed by the rename; never unlink it after publication.
    draft.armed = false;
    dir.sync().map_err(|_| Failure::After("sync_directory"))?;
    Ok(())
}
