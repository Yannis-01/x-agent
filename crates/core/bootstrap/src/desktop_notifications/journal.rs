//! 与业务确认分离的本机投递记录。系统展示前先原子记录重复键。

use super::DesktopDeliveryStatus;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(super) const JOURNAL_FILE: &str = "desktop-notification-deliveries.json";
const MAX_JOURNAL_BYTES: u64 = 2 * 1024 * 1024;
const SCHEMA: u8 = 1;
pub(super) const MAX_EVENTS: usize = 16_384;

pub(super) struct Journal {
    file: PathBuf,
    pub(super) entries: Entries,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entries {
    schema: u8,
    pub(super) seen: BTreeMap<String, u64>,
    pub(super) last: Option<DesktopDeliveryStatus>,
}

impl Journal {
    pub(super) fn open(data_dir: &Path) -> io::Result<Self> {
        let file = data_dir.join(JOURNAL_FILE);
        let entries = match fs::symlink_metadata(&file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Entries {
                schema: SCHEMA,
                seen: BTreeMap::new(),
                last: None,
            },
            Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_JOURNAL_BYTES => {
                let source = File::open(&file)?;
                require_private(&source)?;
                let mut bytes = Vec::new();
                source.take(MAX_JOURNAL_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_JOURNAL_BYTES {
                    return Err(invalid());
                }
                let entries: Entries = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                if entries.schema != SCHEMA
                    || entries.seen.len() > MAX_EVENTS
                    || !entries.seen.keys().all(|key| {
                        key.len() == 64
                            && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    })
                {
                    return Err(invalid());
                }
                entries
            }
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid()),
        };
        Ok(Self { file, entries })
    }

    pub(super) fn persist(&self) -> io::Result<()> {
        let parent = self.file.parent().ok_or_else(invalid)?;
        let mut draft = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(draft.as_file_mut(), &self.entries).map_err(io::Error::other)?;
        draft.as_file_mut().flush()?;
        draft.as_file().sync_all()?;
        draft.persist(&self.file).map_err(|error| error.error)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}

#[cfg(unix)]
fn require_private(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(not(unix))]
fn require_private(_file: &File) -> io::Result<()> {
    Ok(())
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid desktop notification journal",
    )
}
