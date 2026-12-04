use std::path::{Component, Path, PathBuf};
use tool_execution_contracts::ToolRuntimeError;

/// Expand only trusted cwd/home data; no filesystem observation occurs here.
pub(crate) fn expand(
    input: &str,
    main_cwd: &Path,
    home: Option<&Path>,
) -> Result<PathBuf, ToolRuntimeError> {
    let path = if input == "~" || input.starts_with("~/") || input.starts_with("~\\") {
        home.ok_or_else(|| super::invalid("home expansion requires a trusted home directory"))?
            .join(input.get(2..).unwrap_or(""))
    } else {
        let path = Path::new(input);
        #[cfg(windows)]
        if path.has_root() && !path.is_absolute()
            || (!path.is_absolute()
                && matches!(path.components().next(), Some(Component::Prefix(_))))
        {
            return Err(super::invalid(
                "drive-relative and rooted-relative paths are unavailable",
            ));
        }
        if path.is_absolute() {
            path.to_owned()
        } else {
            main_cwd.join(path)
        }
    };
    normalize(&path)
}

pub(crate) fn normalize(path: &Path) -> Result<PathBuf, ToolRuntimeError> {
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(super::invalid(
            "file paths must resolve to absolute NUL-free paths",
        ));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        #[cfg(windows)]
        if let Component::Normal(name) = component {
            let name = name
                .to_str()
                .ok_or_else(|| super::invalid("file paths must be UTF-8"))?;
            let base = name
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end_matches(' ')
                .to_ascii_uppercase();
            let device = matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) || base
                .strip_prefix("COM")
                .or_else(|| base.strip_prefix("LPT"))
                .is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                });
            if name.contains(':') || name.ends_with(['.', ' ']) || device {
                return Err(super::invalid(
                    "streams, device names and trailing dot/space aliases are unavailable",
                ));
            }
        }
        match component {
            Component::CurDir => (),
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    // Windows canonicalize returns a verbatim drive/UNC prefix. Compare that
    // same physical path to ordinary explicit roots without interpreting I/O.
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if let Some(Component::Prefix(prefix)) = normalized.components().next() {
            let replacement = match prefix.kind() {
                Prefix::VerbatimDisk(drive) => Some(format!("{}:\\", drive as char)),
                Prefix::VerbatimUNC(server, share) => Some(format!(
                    "\\\\{}\\{}\\",
                    server.to_string_lossy(),
                    share.to_string_lossy()
                )),
                Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                    return Err(super::invalid("device namespace paths are unavailable"));
                }
                _ => None,
            };
            if let Some(replacement) = replacement {
                let mut plain = PathBuf::from(replacement);
                for part in normalized.components().skip(1) {
                    if !matches!(part, Component::RootDir) {
                        plain.push(part.as_os_str());
                    }
                }
                normalized = plain;
            }
        }
    }
    Ok(normalized)
}
pub(super) fn within(target: &Path, root: &Path) -> bool {
    let Ok(target) = normalize(target) else {
        return false;
    };
    #[cfg(windows)]
    {
        let mut parts = target.components();
        root.components().all(|wanted| {
            parts.next().is_some_and(|got| {
                got.as_os_str()
                    .to_str()
                    .zip(wanted.as_os_str().to_str())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            })
        })
    }
    #[cfg(not(windows))]
    {
        target.starts_with(root)
    }
}
/// Tighten only deny matching; a native comparison must never expand allows.
/// No filesystem probe or linguistic Unicode normalization is performed here.
pub(super) fn denied_by(target: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        windows_deny_within(target, root).unwrap_or(true)
    }
    #[cfg(not(windows))]
    {
        within(target, root)
    }
}
#[cfg(windows)]
fn windows_deny_within(target: &Path, root: &Path) -> Result<bool, ()> {
    let target = normalize(target).map_err(|_| ())?;
    let mut parts = target.components();
    for wanted in root.components() {
        let Some(got) = parts.next() else {
            return Ok(false);
        };
        if !windows_ordinal_equal(got.as_os_str(), wanted.as_os_str())? {
            return Ok(false);
        }
    }
    Ok(true)
}
#[cfg(windows)]
fn windows_ordinal_equal(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> Result<bool, ()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{
        CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
    };
    let left: Vec<u16> = left.encode_wide().collect();
    let right: Vec<u16> = right.encode_wide().collect();
    let left_len = i32::try_from(left.len()).map_err(|_| ())?;
    let right_len = i32::try_from(right.len()).map_err(|_| ())?;
    if left_len == 0 || right_len == 0 {
        return Ok(left_len == right_len);
    }
    // SAFETY: both nonempty UTF-16 buffers remain live for this synchronous call. Explicit
    // checked lengths avoid terminator assumptions; TRUE is exactly 1.
    // Windows supplies its uppercase table. This conservative deny-policy
    // comparison is not an NTFS-volume identity test or an allow credential.
    let result =
        unsafe { CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) };
    match result {
        CSTR_EQUAL => Ok(true),
        CSTR_LESS_THAN | CSTR_GREATER_THAN => Ok(false),
        _ => Err(()),
    }
}
pub(crate) fn unc(path: &Path) -> bool {
    #[cfg(windows)]
    {
        matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..)))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

#[cfg(test)]
#[path = "../../tests/unit/file_workflow/path.rs"]
mod tests;
