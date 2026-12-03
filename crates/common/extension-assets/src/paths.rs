//! Name and display-path checks shared by both extension loaders.

use crate::AssetError;
use std::path::Path;

pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Skill and command names are command-like identifiers. Colons are allowed
/// so a future namespace (`plugin:skill`) does not require a format change.
pub fn validate_skill_name(name: &str) -> Result<(), AssetError> {
    validate(name)
}

pub fn validate_command_name(name: &str) -> Result<(), AssetError> {
    validate(name)
}

fn validate(name: &str) -> Result<(), AssetError> {
    if name.is_empty()
        || name.len() > 128
        || name == "."
        || name == ".."
        || name.chars().any(char::is_control)
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
    {
        return Err(AssetError::InvalidName);
    }
    for character in name.chars() {
        if character.is_ascii_alphanumeric()
            || character == '-'
            || character == '_'
            || character == ':'
        {
            continue;
        }
        return Err(AssetError::InvalidName);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/paths/tests.rs"]
mod tests;
