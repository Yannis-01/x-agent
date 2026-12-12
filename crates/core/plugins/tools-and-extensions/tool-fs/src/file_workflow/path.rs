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
