//! Bounded decoding for persistent update metadata.

use super::{METADATA_LIMIT, invalid, strict_read};
use std::{fs, io, path::Path};

pub(super) enum Record<T> {
    Missing,
    Valid(T),
    Damaged,
}

impl<T> Record<T> {
    pub(super) fn into_valid(self) -> Option<T> {
        match self {
            Self::Valid(value) => Some(value),
            Self::Missing | Self::Damaged => None,
        }
    }
}

pub(super) fn read_record<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Record<T>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(invalid("release metadata is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Record::Missing),
        Err(error) => return Err(error),
    }
    let bytes = match strict_read(path, METADATA_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => return Ok(Record::Damaged),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Record::Missing),
        Err(error) => return Err(error),
    };
    Ok(match serde_json::from_slice(&bytes) {
        Ok(value) => Record::Valid(value),
        Err(_) => Record::Damaged,
    })
}
