use std::{
    fs::File,
    io::{BufReader, Seek, SeekFrom},
};

use super::{
    reader::physical_line,
    writer::{io_error, uncertain},
};
use crate::resource::platform::BoundTarget;
use serde_json::Value;
use storage_contracts::storage::{JsonlRepairReport, StorageError, StorageStage};

pub(super) fn scan_and_repair_tail(
    target: &BoundTarget,
    file: &mut File,
    max_line: usize,
) -> Result<JsonlRepairReport, StorageError> {
    let original = file
        .metadata()
        .map_err(|error| io_error(StorageStage::Read, error))?
        .len();
    file.seek(SeekFrom::Start(0))
        .map_err(|error| io_error(StorageStage::Read, error))?;
    let mut reader = BufReader::new(&mut *file);
    let mut line = Vec::new();
    let mut retained = 0_u64;
    loop {
        physical_line(&mut reader, &mut line, max_line)?;
        if line.last() != Some(&b'\n') {
            break;
        }
        serde_json::from_slice::<Value>(&line).map_err(|source| StorageError::Json {
            offset: retained,
            source,
        })?;
        retained = retained
            .checked_add(line.len() as u64)
            .ok_or(StorageError::ResourceLimit("JSONL file length"))?;
    }
    let removed = original
        .checked_sub(retained)
        .ok_or_else(|| StorageError::Conflict("JSONL file changed during recovery scan".into()))?;
    if removed != 0 {
        target.verify(file)?;
        if file
            .metadata()
            .map_err(|error| io_error(StorageStage::Read, error))?
            .len()
            != original
        {
            return Err(StorageError::Conflict(
                "JSONL file changed during recovery scan".into(),
            ));
        }
        file.set_len(retained)
            .and_then(|()| file.sync_all())
            .map_err(|error| uncertain(StorageStage::Repair, error))?;
        target
            .verify(file)
            .map_err(|error| uncertain(StorageStage::Repair, error))?;
    }
    Ok(JsonlRepairReport {
        original_bytes: original,
        retained_bytes: retained,
        removed_bytes: removed,
    })
}
