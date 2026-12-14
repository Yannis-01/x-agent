//! 已安装执行配置的私有收据。

use super::ownership;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const DIRECT_RECEIPT: &str = "service-registration-v1.sha256";
const RELEASE_RECEIPT: &str = "service-registration-v2.json";
const MAX_RECEIPT: u64 = 64 * 1024;

pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) struct Receipt(PathBuf);

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    pub(super) digest: String,
    pub(super) release_root: Option<PathBuf>,
}

impl Registration {
    fn validate(&self) -> io::Result<()> {
        if self.digest.len() != 64
            || !self
                .digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            || self
                .release_root
                .as_ref()
                .is_some_and(|root| !root.is_absolute())
        {
            return Err(ownership::mismatch());
        }
        Ok(())
    }

    fn filename(&self) -> &'static str {
        if self.release_root.is_some() {
            RELEASE_RECEIPT
        } else {
            DIRECT_RECEIPT
        }
    }
}

impl Receipt {
    pub(super) fn new(directory: &Path) -> Self {
        Self(directory.to_owned())
    }

    pub(super) fn load(&self) -> io::Result<Option<Registration>> {
        let direct = read(&self.0.join(DIRECT_RECEIPT), 64)?;
        let release = read(&self.0.join(RELEASE_RECEIPT), MAX_RECEIPT)?;
        let registration = match (direct, release) {
            (None, None) => return Ok(None),
            (Some(digest), None) => Registration {
                digest: String::from_utf8(digest).map_err(|_| ownership::mismatch())?,
                release_root: None,
            },
            (None, Some(bytes)) => {
                let entry: Registration =
                    serde_json::from_slice(&bytes).map_err(|_| ownership::mismatch())?;
                if entry.release_root.is_none() {
                    return Err(ownership::mismatch());
                }
                entry
            }
            (Some(_), Some(_)) => return Err(ownership::mismatch()),
        };
        registration.validate()?;
        Ok(Some(registration))
    }

    pub(super) fn publish(&self, expected: &Registration) -> io::Result<()> {
        expected.validate()?;
        if let Some(actual) = self.load()? {
            return if &actual == expected {
                Ok(())
            } else {
                Err(ownership::mismatch())
            };
        }
        let mut staging = tempfile::NamedTempFile::new_in(&self.0)?;
        if expected.release_root.is_some() {
            serde_json::to_writer(&mut staging, expected)?;
        } else {
            staging.write_all(expected.digest.as_bytes())?;
        }
        staging.as_file().sync_all()?;
        staging
            .persist_noclobber(self.0.join(expected.filename()))
            .map_err(|error| error.error)?;
        self.sync()
    }

    pub(super) fn verify_existing(&self, expected: &Registration) -> io::Result<()> {
        if self
            .load()?
            .as_ref()
            .is_some_and(|existing| existing != expected)
        {
            return Err(ownership::mismatch());
        }
        Ok(())
    }

    pub(super) fn remove(&self, expected: &Registration) -> io::Result<()> {
        self.verify_existing(expected)?;
        fs::remove_file(self.0.join(expected.filename()))?;
        self.sync()
    }

    fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        fs::File::open(&self.0)?.sync_all()?;
        Ok(())
    }
}

fn read(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > limit {
        return Err(ownership::mismatch());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(ownership::mismatch());
    }
    Ok(Some(bytes))
}

#[cfg(test)]
#[path = "../../tests/unit/service_manager/receipt/tests.rs"]
mod tests;
