use super::{check_cancelled, io_error, path, stat};
use core_contracts::{
    CancellationToken,
    fs::{FsDirEntry, FsEntryType, FsError, FsErrorCode, FsTarget, FsTargetKey},
};
use std::{fs, path::Path};

pub(crate) fn list_dir(
    target: &FsTarget,
    limit: usize,
    signal: &CancellationToken,
) -> Result<Vec<FsDirEntry>, FsError> {
    let info = stat(target)?
        .ok_or_else(|| FsError::new(FsErrorCode::NotFound, "directory does not exist"))?;
    if info.kind != FsEntryType::Directory {
        return Err(FsError::new(
            FsErrorCode::NotDirectory,
            "target is not a directory",
        ));
    }
    let error = |error| io_error("list", target.display_path(), error);
    let entries = fs::read_dir(target.key().as_path()).map_err(error)?;
    let mut result = Vec::new();
    for child in entries {
        check_cancelled(signal)?;
        if result.len() == limit {
            return Err(FsError::new(
                FsErrorCode::TooLarge,
                format!("directory exceeds the {limit} entry limit"),
            ));
        }
        let child = child.map_err(error)?;
        let name = child.file_name();
        let display = target.display_path().join(&name);
        let physical = child.path();
        let (child, info) = match path::resolve(&physical, Path::new("")) {
            Ok(resolved) => {
                let child = FsTarget::new(resolved.key().clone(), display);
                let info = stat(&child)?;
                (child, info)
            }
            Err(error) if error.code == FsErrorCode::NotFound => {
                (FsTarget::new(FsTargetKey::new(physical), display), None)
            }
            Err(error) => return Err(error),
        };
        result.push(FsDirEntry {
            name,
            target: child,
            stat: info,
        });
    }
    result.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(result)
}
