//! Authenticated discovery bound to the service data directory.
use ring::aead;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    net::SocketAddr,
    path::Path,
};
use zeroize::Zeroizing;

const RECORD: &str = "resident-v1.bin";

pub(super) fn open_regular(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular discovery file",
        ));
    }
    Ok(file)
}
#[derive(Serialize, Deserialize)]
pub(super) struct Grant {
    pub address: SocketAddr,
    pub token: String,
    pub expiry: i64,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    #[serde(default)]
    pub boot_id: Option<String>,
    /// Native launcher only. Never include in SDK discovery replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_issuer: Option<String>,
    /// A maintenance owner publishes only its stop capability, never a session grant.
    pub grant: Option<Grant>,
    pub stop: String,
    #[serde(default)]
    pub release: Option<super::Release>,
}
pub(super) struct Cipher {
    key: aead::LessSafeKey,
    directory_id: String,
}
impl Cipher {
    pub fn new(key: &[u8; 32], directory_id: String) -> Self {
        Self {
            key: aead::LessSafeKey::new(
                aead::UnboundKey::new(&aead::AES_256_GCM, key).expect("AES-256 key size"),
            ),
            directory_id,
        }
    }
    fn aad(&self) -> aead::Aad<&[u8]> {
        aead::Aad::from(self.directory_id.as_bytes())
    }
    pub fn publish(&self, dir: &Path, record: &Record) -> io::Result<fs::File> {
        let mut nonce = [0; 12];
        getrandom::fill(&mut nonce).map_err(io::Error::other)?;
        let mut data = Zeroizing::new(serde_json::to_vec(record)?);
        self.key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                self.aad(),
                &mut *data,
            )
            .map_err(|_| io::Error::other("resident record encryption failed"))?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&nonce)?;
        tmp.write_all(&data)?;
        tmp.flush()?;
        tmp.as_file().lock_shared()?;
        #[cfg(windows)]
        {
            // tempfile's MoveFileExW cannot replace a live discovery lease.
            // std retries the rename with POSIX semantics while both files
            // remain locked. Keep cleanup armed on failure.
            let (file, path) = tmp.keep()?;
            let path = tempfile::TempPath::try_from_path(path)?;
            fs::rename(&path, dir.join(RECORD))?;
            Ok(file)
        }
        #[cfg(not(windows))]
        Ok(tmp.persist(dir.join(RECORD))?)
    }
    pub fn read(&self, dir: &Path) -> io::Result<Option<Record>> {
        let file = match open_regular(&dir.join(RECORD)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            r => r?,
        };
        // A crashed or stopped instance leaves no live lock.
        match file.try_lock() {
            Ok(()) => return Ok(None),
            Err(fs::TryLockError::WouldBlock) => {}
            Err(e) => return Err(e.into()),
        }
        let mut bytes = Zeroizing::new(Vec::new());
        file.take(4097).read_to_end(&mut bytes)?;
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid resident record");
        if !(28..=4096).contains(&bytes.len()) {
            return Err(invalid());
        }
        let (nonce, data) = bytes.split_at_mut(12);
        let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| invalid())?;
        let plain = self
            .key
            .open_in_place(nonce, self.aad(), data)
            .map_err(|_| invalid())?;
        let record: Record = serde_json::from_slice(plain)?;
        if record
            .grant
            .as_ref()
            .is_some_and(|grant| !grant.address.ip().is_loopback())
            || (record.grant.is_none() && record.browser_issuer.is_some())
            || record.stop.len() != 64
            || !record.stop.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        Ok(Some(record))
    }
}
#[cfg(test)]
#[path = "../../../tests/unit/cli/resident/record/tests.rs"]
mod tests;
