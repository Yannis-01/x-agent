use super::{IndexedPayload, MANIFEST, MAX_ENTRIES, MemberList, Payload, invalid, mode};
use crate::release_install::MAX_ARCHIVE;
use chrono::{DateTime, Datelike, SecondsFormat};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Take},
    path::Path,
};

const BLOCK: u64 = 512;
const MAX_TAR_BYTES: u64 = MAX_ARCHIVE + MAX_ENTRIES as u64 * 2 * BLOCK + 20 * BLOCK;
const MAX_WINDOW_LOG: u32 = 25;

pub(super) struct Container {
    file: File,
    members: BTreeMap<String, (u64, u64)>,
}

impl Container {
    pub(super) fn member(&mut self, name: &str) -> io::Result<Take<&mut File>> {
        let &(offset, size) = self
            .members
            .get(name)
            .ok_or_else(|| invalid("missing tar.zst release member"))?;
        self.file.seek(SeekFrom::Start(offset))?;
        Ok((&mut self.file).take(size))
    }
}

pub(super) fn index(snapshot: File, scratch: &Path) -> io::Result<IndexedPayload> {
    let mut file = tempfile::tempfile_in(scratch)?;
    let mut decoder = zstd::Decoder::new(snapshot)?;
    decoder.window_log_max(MAX_WINDOW_LOG)?;
    let len = io::copy(&mut decoder.take(MAX_TAR_BYTES + 1), &mut file)?;
    if len > MAX_TAR_BYTES {
        return Err(invalid("tar.zst release exceeds its expanded byte limit"));
    }
    file.rewind()?;

    let mut members = MemberList::default();
    let mut positions = BTreeMap::new();
    let mut manifest_bytes = Vec::new();
    let mut build_time = None;
    let mut end = 0;
    let mut archive = tar::Archive::new(&mut file);
    // Raw records expose extension headers instead of interpreting their paths or sizes.
    for item in archive.entries()?.raw(true) {
        let mut item = item?;
        let name = String::from_utf8(item.path_bytes().into_owned())
            .map_err(|_| invalid("invalid tar.zst release member name"))?;
        let header = item.header();
        if header.as_ustar().is_none()
            || !header.entry_type().is_file()
            || header.link_name_bytes().is_some()
            || header.mode()? != mode(&name)
        {
            return Err(invalid("unsafe tar.zst release member"));
        }
        let size = item.size();
        members.push(&name, size)?;
        let offset = item.raw_file_position();
        end = offset
            .checked_add(size.div_ceil(BLOCK) * BLOCK)
            .filter(|end| *end <= len)
            .ok_or_else(|| invalid("incomplete tar.zst release member"))?;
        if name == MANIFEST {
            let stamp = i64::try_from(header.mtime()?).ok();
            let instant = stamp
                .and_then(|stamp| DateTime::from_timestamp(stamp, 0))
                .filter(|instant| (1..=9999).contains(&instant.year()))
                .ok_or_else(|| invalid("invalid tar.zst release build time"))?;
            build_time = Some(instant.to_rfc3339_opts(SecondsFormat::Secs, true));
            item.read_to_end(&mut manifest_bytes)?;
        }
        positions.insert(name, (offset, size));
    }
    check_trailer(&mut file, end, len)?;
    Ok(IndexedPayload {
        payload: Payload::TarZst(Container {
            file,
            members: positions,
        }),
        names: members.names,
        manifest_bytes,
        build_time,
    })
}

fn check_trailer(file: &mut File, end: u64, length: u64) -> io::Result<()> {
    if length - end < 2 * BLOCK || !length.is_multiple_of(BLOCK) {
        return Err(invalid("missing tar.zst release terminator"));
    }
    file.seek(SeekFrom::Start(end))?;
    let mut block = [0; 8192];
    loop {
        let count = file.read(&mut block)?;
        if count == 0 {
            return Ok(());
        }
        if block[..count].iter().any(|byte| *byte != 0) {
            return Err(invalid("unexpected data after tar.zst release contents"));
        }
    }
}
