//! 已安装执行配置的私有收据，仅保存摘要。

use super::{Path, PathBuf, Write, fs, io, ownership};
use sha2::{Digest, Sha256};
use std::io::Read;

const RECEIPT: &str = "service-registration-v1.sha256";

pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) struct Receipt(PathBuf);

impl Receipt {
    pub(super) fn new(directory: &Path) -> Self {
        Self(directory.join(RECEIPT))
    }

    pub(super) fn load(&self) -> io::Result<Option<String>> {
        let metadata = match fs::symlink_metadata(&self.0) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.len() != 64 {
            return Err(ownership::mismatch());
        }
        let mut hash = String::new();
        fs::File::open(&self.0)?
            .take(65)
            .read_to_string(&mut hash)?;
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(ownership::mismatch());
        }
        Ok(Some(hash))
    }

    pub(super) fn publish(&self, expected: &str) -> io::Result<()> {
        if let Some(actual) = self.load()? {
            return if actual == expected {
                Ok(())
            } else {
                Err(ownership::mismatch())
            };
        }
        let parent = self.0.parent().expect("receipt has a parent directory");
        let mut staging = tempfile::NamedTempFile::new_in(parent)?;
        staging.write_all(expected.as_bytes())?;
        staging.as_file().sync_all()?;
        staging
            .persist_noclobber(&self.0)
            .map_err(|error| error.error)?;
        Ok(())
    }

    pub(super) fn verify_existing(&self, expected: &str) -> io::Result<()> {
        if self.load()?.is_some_and(|existing| existing != expected) {
            return Err(ownership::mismatch());
        }
        Ok(())
    }

    pub(super) fn remove(&self, expected: &str) -> io::Result<()> {
        self.verify_existing(expected)?;
        fs::remove_file(&self.0)
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/bin/codeagent-server/service_manager/receipt/tests.rs"]
mod tests;
