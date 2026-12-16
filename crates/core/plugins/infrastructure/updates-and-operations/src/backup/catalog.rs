//! 日备份目录命名、路径校验与过期镜像清理。

use std::{
    fs::{self, Metadata},
    io,
    path::Path,
};

pub const DATABASE_FILE: &str = "database.sqlite";
// 旧版本生成的 WAL 附件没有对应的 SQLite 基础文件，只为读取和清理旧备份识别文件名。
pub const LEGACY_WAL_FILE: &str = "wal.archive";
pub const LEGACY_WAL_MANIFEST_FILE: &str = "wal-manifest.json";
pub const MANIFEST_FILE: &str = "manifest.json";
pub const PREFIX: &str = "daily-";
pub const MANUAL_PREFIX: &str = "manual-";
pub const MIGRATION_PREFIX: &str = "migration-";
pub const MIGRATION_BASE_FILE: &str = "before-migration.sqlite";
pub const MIGRATION_WAL_FILE: &str = "before-migration.sqlite-wal";
pub const MIGRATION_JOURNAL_FILE: &str = "before-migration.sqlite-journal";
pub const MIGRATION_FILES_MANIFEST: &str = "before-migration.json";

pub fn is_backup_name(name: &str) -> bool {
    date_suffix(name).is_some() || is_manual_name(name) || is_migration_name(name)
}

pub fn is_manual_name(name: &str) -> bool {
    has_digest_suffix(name, MANUAL_PREFIX)
}

pub fn is_migration_name(name: &str) -> bool {
    has_digest_suffix(name, MIGRATION_PREFIX)
}

fn has_digest_suffix(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == 64
            && suffix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

pub fn date_suffix(name: &str) -> Option<&str> {
    let date = name.strip_prefix(PREFIX)?;
    let bytes = date.as_bytes();
    if bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, &byte)| {
            if matches!(index, 4 | 7) {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        valid_date(date).then_some(date)
    } else {
        None
    }
}

/// 校验已完成备份的目录与附件，读取清单前调用。
pub fn validate_bundle_layout(directory: &Path) -> io::Result<()> {
    if !plain_directory(directory)? {
        return Err(invalid_directory());
    }
    let migration = directory
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_migration_name);
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        require_regular(&fs::symlink_metadata(entry.path())?)?;
        let name = name.to_str();
        let regular = matches!(
            name,
            Some(DATABASE_FILE | MANIFEST_FILE | LEGACY_WAL_FILE | LEGACY_WAL_MANIFEST_FILE)
        );
        let pre_migration = migration
            && matches!(
                name,
                Some(
                    MIGRATION_BASE_FILE
                        | MIGRATION_WAL_FILE
                        | MIGRATION_JOURNAL_FILE
                        | MIGRATION_FILES_MANIFEST
                )
            );
        if !regular && !pre_migration {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "daily backup directory has unexpected files",
            ));
        }
    }
    Ok(())
}

/// 校验数据库文件大小与已读取的清单一致。
pub fn validate_bundle_size(directory: &Path, expected_size_bytes: u64) -> io::Result<()> {
    if fs::metadata(directory.join(DATABASE_FILE))?.len() != expected_size_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "daily backup file size differs from its manifest",
        ));
    }
    Ok(())
}

pub fn require_regular(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_file() || reparse_or_symlink(metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "database recovery requires an ordinary file",
        ));
    }
    Ok(())
}

pub fn plain_directory(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_dir() && !reparse_or_symlink(&metadata))
}

fn reparse_or_symlink(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

pub fn invalid_directory() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "backup recovery requires a local regular directory",
    )
}

fn valid_date(date: &str) -> bool {
    // 调用前已经校验 ASCII 结构。此处排除无法由每日备份生成的无效日历日期。
    let year: u16 = date[..4].parse().expect("validated date digits");
    let month: u8 = date[5..7].parse().expect("validated date digits");
    let day: u8 = date[8..].parse().expect("validated date digits");
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let last_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year != 0 && (1..=last_day).contains(&day)
}

/// 删除一个日备份目录；旧 WAL 附件缺失不视为失败。
pub fn remove_daily_backup(directory: &Path) -> io::Result<()> {
    // 先清理可选旧附件，删除失败时仍保留可独立恢复的镜像和清单。
    for name in [LEGACY_WAL_FILE, LEGACY_WAL_MANIFEST_FILE] {
        match fs::remove_file(directory.join(name)) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    fs::remove_file(directory.join(DATABASE_FILE))?;
    fs::remove_file(directory.join(MANIFEST_FILE))?;
    fs::remove_dir(directory)
}

#[cfg(test)]
#[path = "../../tests/unit/backup/catalog/tests.rs"]
mod tests;
