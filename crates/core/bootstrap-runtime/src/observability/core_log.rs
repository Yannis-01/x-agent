//! The Core JSONL file family: private append, UTC daily rotation and bounded archives.

use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use time::{Date, OffsetDateTime, format_description::well_known::Iso8601};
use tracing_appender::non_blocking::{NonBlocking, NonBlockingBuilder, WorkerGuard};

const PREFIX: &str = "core.log.";
const ARCHIVE_FILES: usize = 13;
const ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;

pub(super) fn writer(directory: &Path) -> io::Result<(NonBlocking, WorkerGuard)> {
    let directory = std::path::absolute(directory)?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&directory)?;
    let daily = DailyLog::open(directory, OffsetDateTime::now_utc().date())?;
    Ok(NonBlockingBuilder::default()
        .buffered_lines_limit(4096)
        .finish(daily))
}

struct DailyLog {
    directory: PathBuf,
    day: Date,
    file: File,
}

impl DailyLog {
    fn open(directory: PathBuf, day: Date) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(&directory)?;
        if !metadata.is_dir() {
            return Err(io::Error::other("Core log path is not a directory"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o022 != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Core log directory must be owned by the process user and not writable by others",
                ));
            }
        }
        let file = open_log_file(&directory.join(format!("{PREFIX}{day}")))?;
        // Never remove today's open log, legacy logs or unrelated entries. Cleanup is best effort.
        prune_archives(&directory, day, ARCHIVE_FILES, ARCHIVE_BYTES);
        Ok(Self {
            directory,
            day,
            file,
        })
    }

    fn advance(&mut self, day: Date) -> io::Result<()> {
        if day > self.day {
            *self = Self::open(self.directory.clone(), day)?;
        }
        Ok(())
    }
}

impl Write for DailyLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.advance(OffsetDateTime::now_utc().date())?;
        self.file.write(bytes)
    }

    fn write_all(&mut self, line: &[u8]) -> io::Result<()> {
        self.advance(OffsetDateTime::now_utc().date())?;
        self.file.write_all(line)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn open_log_file(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        use std::os::unix::fs::MetadataExt;
        let file = File::from(open(
            path,
            OFlags::WRONLY
                | OFlags::APPEND
                | OFlags::CREATE
                | OFlags::CLOEXEC
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )?);
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o077 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Core log must be a private regular file",
            ));
        }
        file
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("Core log must be a regular file"));
        }
        file
    };
    Ok(file)
}

fn prune_archives(directory: &Path, today: Date, files: usize, bytes: u64) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut archives: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let suffix = name.to_str()?.strip_prefix(PREFIX)?;
            let date = Date::parse(suffix, &Iso8601::DATE).ok()?;
            if date >= today || date.to_string() != suffix {
                return None;
            }
            let meta = entry.metadata().ok()?;
            meta.is_file().then(|| (date, entry.path(), meta.len()))
        })
        .collect();
    archives.sort_unstable_by_key(|(day, _, _)| std::cmp::Reverse(*day));
    let mut total = 0u64;
    for (index, (_, path, len)) in archives.into_iter().enumerate() {
        total = total.saturating_add(len);
        if index >= files || total > bytes {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/observability/tests/core_log.rs"]
mod tests;
