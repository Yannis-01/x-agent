//! Path resolution, drive extraction, and disk space inspection.

use installer_plugin_api::{DiskSpaceInfo, InstallScope, ProductBranding};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MIN_REQUIRED_BYTES: u64 = 512 * 1024 * 1024;
static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Resolves the current user's home directory (`%USERPROFILE%`/`$HOME`).
fn user_home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
    }
}

/// Resolves the default user configuration directory (e.g. `%USERPROFILE%\.cac` or `~/.cac`).
pub fn default_config_dir(branding: &ProductBranding) -> PathBuf {
    user_home_dir().join(&branding.default_data_subpath)
}

fn normalize_compare_path(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy()
            .trim()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        let raw = path.to_string_lossy().trim().to_string();
        if raw == "/" {
            raw
        } else {
            raw.trim_end_matches('/').to_string()
        }
    }
}

/// Returns `true` when `path` equals the default user config directory (`%USERPROFILE%\.cac`).
pub fn is_default_config_dir(path: &Path, branding: &ProductBranding) -> bool {
    normalize_compare_path(path) == normalize_compare_path(&default_config_dir(branding))
}

/// Returns `true` when `path` matches the legacy installer default (`%LOCALAPPDATA%\codeagent\resident`
/// or `%ProgramData%\codeagent\resident`) used by earlier installer versions.
pub fn is_legacy_resident_default_dir(path: &Path) -> bool {
    let norm = normalize_compare_path(path);
    let mut legacy_candidates = Vec::new();
    if let Some(local_app) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        legacy_candidates.push(PathBuf::from(local_app).join(r"codeagent\resident"));
    }
    if let Some(prog_data) = std::env::var_os("ProgramData").filter(|v| !v.is_empty()) {
        legacy_candidates.push(PathBuf::from(prog_data).join(r"codeagent\resident"));
    }
    legacy_candidates
        .iter()
        .any(|cand| normalize_compare_path(cand) == norm)
}

/// Returns `true` when `D:\` exists as a fixed local drive and is writable by the current user.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_usable_d_drive(subpath: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;

        const DRIVE_FIXED: u32 = 3;
        let root = Path::new(r"D:\");
        let wide: Vec<u16> = root
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
        if drive_type != DRIVE_FIXED || !root.is_dir() {
            return false;
        }
        let target = root.join(subpath);
        let probe_anchor = if target.is_dir() { &target } else { root };
        probe_dir_writable(probe_anchor)
    }
    #[cfg(not(windows))]
    {
        let _ = subpath;
        false
    }
}

/// Resolves the default per-user install directory: `D:\<subpath>` when a writable local `D:\`
/// drive is available, otherwise `<USERPROFILE>\<subpath>`.
pub fn default_user_install_dir_with_d_drive_check<F>(
    branding: &ProductBranding,
    d_drive_available: F,
) -> PathBuf
where
    F: FnOnce() -> bool,
{
    if d_drive_available() {
        PathBuf::from(r"D:\").join(&branding.default_user_install_subpath)
    } else {
        user_home_dir().join(&branding.default_user_install_subpath)
    }
}

/// Resolves default install and user configuration directories for the chosen scope.
pub fn default_paths(scope: InstallScope, branding: &ProductBranding) -> (PathBuf, PathBuf) {
    #[cfg(windows)]
    let install_dir = match scope {
        InstallScope::CurrentUser => default_user_install_dir_with_d_drive_check(branding, || {
            is_usable_d_drive(&branding.default_user_install_subpath)
        }),
        InstallScope::AllUsers => {
            let program_files = std::env::var_os("ProgramFiles")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
            program_files.join(&branding.default_all_users_install_subpath)
        }
    };

    #[cfg(not(windows))]
    let install_dir = match scope {
        InstallScope::CurrentUser => {
            let xdg_data = std::env::var_os("XDG_DATA_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| user_home_dir().join(".local/share"));
            xdg_data.join(&branding.default_user_install_subpath)
        }
        InstallScope::AllUsers => {
            PathBuf::from("/opt").join(&branding.default_all_users_install_subpath)
        }
    };

    let data_dir = default_config_dir(branding);

    (install_dir, data_dir)
}

/// Extracts a clean drive or mount label (e.g. `"C:"` on Windows, `"/"` on Unix) from a path.
pub fn extract_drive_label(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        return format!("{letter}:");
    }
    if raw.starts_with(r"\\") {
        return "UNC".to_string();
    }
    if raw.starts_with('/') {
        return "/".to_string();
    }
    "C:".to_string()
}

/// Validates a candidate directory path and probes available disk space & writability.
pub fn inspect_disk_space(path: &Path, is_elevated: bool) -> DiskSpaceInfo {
    let raw = path.to_string_lossy().to_string();
    let drive = extract_drive_label(path);

    if raw.trim().is_empty() || !path.is_absolute() {
        return DiskSpaceInfo {
            path: raw,
            drive,
            free_bytes: 0,
            free_gb: 0.0,
            valid: false,
            writable: false,
            requires_elevation: false,
            error_zh: Some("请输入有效的绝对安装路径".to_string()),
            error_en: Some("Please provide a valid absolute installation path".to_string()),
        };
    }

    if let Some(bad) = validate_path_chars(&raw) {
        return DiskSpaceInfo {
            path: raw,
            drive,
            free_bytes: 0,
            free_gb: 0.0,
            valid: false,
            writable: false,
            requires_elevation: false,
            error_zh: Some(format!("路径包含非法字符：{bad}")),
            error_en: Some(format!("Path contains invalid character: {bad}")),
        };
    }

    let anchor = nearest_existing_dir(path);
    let free_bytes = match query_free_bytes(&anchor) {
        Ok(bytes) => bytes,
        Err(err) => {
            return DiskSpaceInfo {
                path: raw,
                drive,
                free_bytes: 0,
                free_gb: 0.0,
                valid: false,
                writable: false,
                requires_elevation: false,
                error_zh: Some(format!("无法读取磁盘空间：{err}")),
                error_en: Some(format!("Failed to query disk space: {err}")),
            };
        }
    };

    let free_gb = (free_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
    let writable = probe_dir_writable(&anchor);
    let requires_elevation = !writable && !is_elevated && is_protected_system_path(path);

    if free_bytes < MIN_REQUIRED_BYTES {
        return DiskSpaceInfo {
            path: raw,
            drive,
            free_bytes,
            free_gb,
            valid: false,
            writable,
            requires_elevation,
            error_zh: Some("目标磁盘可用空间不足（最低需要 512 MB）".to_string()),
            error_en: Some("Insufficient disk space on target drive (512 MB required)".to_string()),
        };
    }

    DiskSpaceInfo {
        path: raw,
        drive,
        free_bytes,
        free_gb,
        valid: true,
        writable,
        requires_elevation,
        error_zh: None,
        error_en: None,
    }
}

fn validate_windows_path_chars(raw: &str) -> Option<char> {
    // Allow drive colon at index 1 (`C:\...`). Reject other invalid Win32 filename chars.
    for (idx, ch) in raw.chars().enumerate() {
        if idx == 1 && ch == ':' {
            continue;
        }
        if matches!(ch, '<' | '>' | '"' | '|' | '?' | '*' | ':') {
            return Some(ch);
        }
    }
    None
}

fn validate_path_chars(raw: &str) -> Option<char> {
    if cfg!(windows) {
        validate_windows_path_chars(raw)
    } else {
        raw.chars().find(|ch| *ch == '\0')
    }
}

/// Validates a candidate configuration directory (`data_dir`) for non-empty absolute path and legal characters.
pub fn validate_config_dir(path: &Path) -> std::result::Result<(), (String, String)> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() || !path.is_absolute() {
        return Err((
            "请输入有效的绝对配置路径".to_string(),
            "Please provide a valid absolute configuration path".to_string(),
        ));
    }
    if let Some(bad) = validate_path_chars(&raw) {
        return Err((
            format!("配置路径包含非法字符：{bad}"),
            format!("Configuration path contains invalid character: {bad}"),
        ));
    }
    Ok(())
}

fn is_protected_system_path(path: &Path) -> bool {
    if cfg!(windows) {
        let lower = path.to_string_lossy().to_ascii_lowercase();
        lower.contains(r"\program files") || lower.starts_with(r"c:\windows")
    } else {
        let raw = path.to_string_lossy();
        ["/opt", "/usr", "/etc", "/bin", "/sbin", "/lib"]
            .iter()
            .any(|prefix| raw == *prefix || raw.starts_with(&format!("{prefix}/")))
    }
}

/// Finds the nearest existing ancestor directory (falling back to the root).
pub fn nearest_existing_dir(path: &Path) -> PathBuf {
    let mut cur = path.to_path_buf();
    loop {
        if cur.is_dir() {
            return cur;
        }
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cur = parent.to_path_buf(),
            _ => break,
        }
    }
    if cfg!(windows) {
        PathBuf::from(format!("{}\\", extract_drive_label(path)))
    } else {
        PathBuf::from("/")
    }
}

fn probe_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".codeagent-write-probe-{}-{}.tmp", std::process::id(), seq));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(windows)]
pub fn query_free_bytes(dir: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available: u64 = 0;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut available),
            None,
            None,
        )
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    }
    Ok(available)
}

#[cfg(unix)]
pub fn query_free_bytes(dir: &Path) -> std::io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Ok((stat.f_bavail as u64).saturating_mul(frsize))
}

#[cfg(not(any(windows, unix)))]
pub fn query_free_bytes(_dir: &Path) -> std::io::Result<u64> {
    Ok(100 * 1024 * 1024 * 1024)
}
