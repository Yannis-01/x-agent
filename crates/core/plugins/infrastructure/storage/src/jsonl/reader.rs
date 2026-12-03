use std::{
    fs::{File, Metadata},
    io::{self, BufRead, BufReader},
};

use serde_json::Value;
use storage_contracts::storage::{StorageError, StorageStage};

use super::writer::io_error;
use crate::{StorageConfig, resource::platform::BoundTarget};

#[cfg(test)]
#[path = "../../tests/unit/jsonl/reader.rs"]
mod tests;

pub(super) fn physical_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    limit: usize,
) -> Result<(), StorageError> {
    line.clear();
    loop {
        let available = reader
            .fill_buf()
            .map_err(|error| io_error(StorageStage::Read, error))?;
        if available.is_empty() {
            return Ok(());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let length = newline.map_or(available.len(), |index| index.saturating_add(1));
        let needed = line
            .len()
            .checked_add(length)
            .filter(|size| *size <= limit)
            .ok_or(StorageError::ResourceLimit("JSONL physical line"))?;
        line.try_reserve(needed.saturating_sub(line.len()))
            .map_err(|_| StorageError::ResourceLimit("JSONL physical line buffer"))?;
        let chunk = available.get(..length).ok_or_else(|| {
            io_error(
                StorageStage::Read,
                io::Error::other("unexpected buffer length"),
            )
        })?;
        line.extend_from_slice(chunk);
        reader.consume(length);
        if newline.is_some() {
            return Ok(());
        }
    }
}

pub(super) fn read_stable(
    target: &BoundTarget,
    offset: u64,
    limit: usize,
    config: &StorageConfig,
) -> Result<Vec<Value>, StorageError> {
    read_stable_with(target, offset, limit, config, || {})
}

fn read_stable_with(
    target: &BoundTarget,
    offset: u64,
    limit: usize,
    config: &StorageConfig,
    mut after_read: impl FnMut(),
) -> Result<Vec<Value>, StorageError> {
    for _ in 0..2 {
        let mut file = target.read()?;
        let before = stamp(&file)?;
        let decoded = read_page(&mut file, offset, limit, config);
        after_read();
        if stamp(&file)? == before && target.verify(&file).is_ok() {
            return decoded;
        }
    }
    Err(StorageError::ResourceBusy)
}

fn stamp(file: &File) -> Result<(u64, std::time::SystemTime), StorageError> {
    let state: Metadata = file
        .metadata()
        .map_err(|error| io_error(StorageStage::Read, error))?;
    Ok((
        state.len(),
        state
            .modified()
            .map_err(|error| io_error(StorageStage::Read, error))?,
    ))
}

fn read_page(
    file: &mut File,
    offset: u64,
    limit: usize,
    config: &StorageConfig,
) -> Result<Vec<Value>, StorageError> {
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut result = Vec::new();
    let mut seen = 0_u64;
    let mut position = 0_u64;
    let mut returned = 0_usize;
    while result.len() < limit {
        physical_line(&mut reader, &mut line, config.max_jsonl_entry_bytes)?;
        if line.is_empty() {
            break;
        }
        if line.last() != Some(&b'\n') {
            return Err(StorageError::RecoveryRequired { offset: position });
        }
        if seen >= offset {
            returned = returned
                .checked_add(line.len())
                .filter(|size| *size <= config.max_read_bytes)
                .ok_or(StorageError::ResourceLimit("JSONL read bytes"))?;
        }
        let row = serde_json::from_slice(&line).map_err(|source| StorageError::Json {
            offset: position,
            source,
        })?;
        if seen >= offset {
            result
                .try_reserve(1)
                .map_err(|_| StorageError::ResourceLimit("JSONL read records"))?;
            result.push(row);
        }
        seen = seen.saturating_add(1);
        position = position.saturating_add(line.len() as u64);
    }
    Ok(result)
}
