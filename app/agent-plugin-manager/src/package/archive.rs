//! 压缩目录和字节预算，校验过程中不写入文件系统。

use super::{CHECKSUMS, MANIFEST, MAX_ZIP_PACKAGE_BYTES, SIGNATURE, ZipPackageError};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use zip::ZipArchive;

const MAX_ENTRIES: usize = 64;
const MAX_CONTENT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_METADATA_BYTES: u64 = 1024 * 1024;

pub(super) struct PackageArchive<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    entries: BTreeMap<String, usize>,
}

impl<'a> PackageArchive<'a> {
    pub(super) fn open(bytes: &'a [u8]) -> Result<Self, ZipPackageError> {
        if bytes.len() as u64 > MAX_ZIP_PACKAGE_BYTES {
            return Err(ZipPackageError::LimitExceeded);
        }
        let mut archive = ZipArchive::new(Cursor::new(bytes))?;
        if archive.len() > MAX_ENTRIES {
            return Err(ZipPackageError::LimitExceeded);
        }
        // 目录和本地头必须一致。库使用此接口拒绝原始重复文件名与重叠条目。
        archive.validate_header_consistency()?;

        let mut entries = BTreeMap::new();
        let mut case_folded = BTreeSet::new();
        let mut total = 0;
        for index in 0..archive.len() {
            let entry = archive.by_index_data(index)?;
            let name = entry.name()?;
            let special_mode = entry
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000));
            if entry.name_raw() != name.as_bytes()
                || !safe_path(&name)
                || !entry.is_file()
                || special_mode
                || entry.encrypted()
                || !case_folded.insert(name.to_lowercase())
            {
                return Err(ZipPackageError::UnsafeEntry(name.into_owned()));
            }
            let size = entry.size();
            total += size.min(MAX_ZIP_PACKAGE_BYTES + 1);
            if total > MAX_ZIP_PACKAGE_BYTES || size > limit_for(&name) {
                return Err(ZipPackageError::LimitExceeded);
            }
            entries.insert(name.into_owned(), index);
        }
        Ok(Self { archive, entries })
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    pub(super) fn read(&mut self, name: &str) -> Result<Vec<u8>, ZipPackageError> {
        let index = *self
            .entries
            .get(name)
            .ok_or_else(|| ZipPackageError::MissingEntry(name.to_owned()))?;
        let file = self.archive.by_index(index)?;
        let expected = file.size();
        let mut bytes = Vec::new();
        // 同时限制实际输出，忽略伪造的未压缩大小时也不会超出单文件预算。
        file.take(expected + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != expected {
            return Err(ZipPackageError::LimitExceeded);
        }
        Ok(bytes)
    }
}

pub(super) fn safe_path(path: &str) -> bool {
    path.len() <= 512
        && path.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|character| {
                    character.is_control()
                        || matches!(character, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
                })
                && !reserved_device_name(part)
        })
}

fn reserved_device_name(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].into_iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|number| {
                matches!(
                    number,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

fn limit_for(name: &str) -> u64 {
    match name {
        SIGNATURE => 64,
        MANIFEST | CHECKSUMS => MAX_METADATA_BYTES,
        _ => MAX_CONTENT_BYTES,
    }
}
