//! Windows system integration: UAC elevation, PATH, shortcuts, auto-start, Add/Remove Programs.

use installer_plugin_api::{InstallScope, InstallerError, ProductBranding, Result};
use std::path::{Path, PathBuf};

pub const MANAGED_SHELL_START: &str = "# >>> codeagent initialize >>>";
pub const MANAGED_SHELL_END: &str = "# <<< codeagent initialize <<<";

/// Returns `true` when the current process holds elevated privileges (`Admin` on Windows, `root` on Unix).
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION::default();
            let mut ret_len: u32 = 0;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elevation as *mut _ as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elevation.TokenIsElevated != 0
        }
    }
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Quotes a value safely for POSIX `sh`/`bash`/`zsh`.
pub fn shell_quote_posix(val: &str) -> String {
    format!("'{}'", val.replace('\'', r"'\''"))
}

fn is_valid_posix_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Renders a POSIX `env.sh` activation script (compatible with `sh`, `bash`, and `zsh`).
pub fn render_posix_env_script(
    install_dir: &Path,
    add_to_path: bool,
    env_vars: &[(String, String)],
) -> String {
    let mut lines = vec![
        "# CodeAgent shell environment (managed by installer)".to_string(),
    ];
    if add_to_path {
        let bin_dir = install_dir.join("bin");
        let quoted_bin = shell_quote_posix(&bin_dir.to_string_lossy());
        lines.push(format!("_codeagent_bin={quoted_bin}"));
        lines.push(r#"case ":${PATH:-}:" in"#.to_string());
        lines.push(r#"    *":$_codeagent_bin:"*) ;;"#.to_string());
        lines.push(r#"    *) export PATH="$_codeagent_bin${PATH:+:$PATH}" ;;"#.to_string());
        lines.push("esac".to_string());
        lines.push("unset _codeagent_bin".to_string());
    }
    for (name, val) in env_vars {
        let trimmed = name.trim();
        if is_valid_posix_var_name(trimmed) {
            lines.push(format!("export {trimmed}={}", shell_quote_posix(val)));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Renders a Fish shell environment activation script (`env.fish`).
pub fn render_fish_env_script(
    install_dir: &Path,
    add_to_path: bool,
    env_vars: &[(String, String)],
) -> String {
    let mut lines = vec![
        "# CodeAgent fish environment (managed by installer)".to_string(),
    ];
    if add_to_path {
        let bin_dir = install_dir.join("bin");
        let quoted_bin = shell_quote_posix(&bin_dir.to_string_lossy());
        lines.push(format!("if not contains -- {quoted_bin} $PATH"));
        lines.push(format!("    set -gx PATH {quoted_bin} $PATH"));
        lines.push("end".to_string());
    }
    for (name, val) in env_vars {
        let trimmed = name.trim();
        if is_valid_posix_var_name(trimmed) {
            lines.push(format!("set -gx {trimmed} {}", shell_quote_posix(val)));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Removes any managed `# >>> codeagent initialize >>>` block from a shell profile file.
pub fn remove_managed_shell_block(existing: &str) -> String {
    let mut kept = Vec::new();
    let mut inside = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed == MANAGED_SHELL_START {
            inside = true;
            continue;
        }
        if inside {
            if trimmed == MANAGED_SHELL_END {
                inside = false;
            }
            continue;
        }
        kept.push(line);
    }
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    }
}

/// Idempotently inserts or replaces the managed `# >>> codeagent initialize >>>` block in a shell RC file.
pub fn upsert_managed_shell_block(existing: &str, env_sh_path: &Path) -> String {
    let cleaned = remove_managed_shell_block(existing);
    let quoted_env = shell_quote_posix(&env_sh_path.to_string_lossy());
    let block = format!(
        "{MANAGED_SHELL_START}\n\
# !! Contents within this block are managed by CodeAgent installer !!\n\
if [ -f {quoted_env} ]; then\n\
    . {quoted_env}\n\
fi\n\
{MANAGED_SHELL_END}\n"
    );
    if cleaned.is_empty() {
        block
    } else {
        format!("{cleaned}\n{block}")
    }
}

/// Attempts to recover `<install_dir>` from a managed block or `export CLI_INSTALL_DIR=...` inside a shell script.
pub fn extract_install_dir_from_shell_content(content: &str) -> Option<PathBuf> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(". ") {
            let unquoted = rest.trim().trim_matches('\'').trim_matches('"');
            if let Some(base) = unquoted.strip_suffix("/env.sh") {
                if !base.is_empty() {
                    return Some(PathBuf::from(base));
                }
            }
        }
        if let Some(rest) = trimmed.strip_prefix("export CLI_INSTALL_DIR=") {
            let unquoted = rest.trim().trim_matches('\'').trim_matches('"');
            if !unquoted.is_empty() {
                return Some(PathBuf::from(unquoted));
            }
        }
    }
    None
}

/// Handle to a child process launched via `ShellExecuteExW` (`SEE_MASK_NOCLOSEPROCESS`),
/// allowing the non-elevated parent installer to hide its window and wait until the
/// elevated child finishes before returning control to the NSIS outer bootstrapper
/// (which deletes `$PLUGINSDIR` as soon as the parent process exits).
pub struct ElevatedChild {
    #[cfg(windows)]
    raw_handle: Option<isize>,
}

impl ElevatedChild {
    /// Blocks until the child process terminates and returns its exit code (defaults to `0`
    /// if Windows did not return a waitable process handle or exit code query fails).
    pub fn wait(mut self) -> i32 {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::System::Threading::{
                GetExitCodeProcess, WaitForSingleObject, INFINITE,
            };

            let Some(raw) = self.raw_handle.take() else {
                return 0;
            };
            let handle = HANDLE(raw as *mut core::ffi::c_void);
            if handle.is_invalid() {
                return 0;
            }
            unsafe {
                let _ = WaitForSingleObject(handle, INFINITE);
                let mut exit_code: u32 = 0;
                let ok = GetExitCodeProcess(handle, &mut exit_code).is_ok();
                let _ = CloseHandle(handle);
                if ok {
                    exit_code as i32
                } else {
                    0
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = &mut self;
            0
        }
    }
}

impl Drop for ElevatedChild {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(raw) = self.raw_handle.take() {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            let handle = HANDLE(raw as *mut core::ffi::c_void);
            if !handle.is_invalid() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
    }
}

/// Spawns `exe` via `ShellExecuteExW` (`SEE_MASK_NOCLOSEPROCESS`) with an optional verb
/// (such as `Some("runas")` for UAC elevation, or `None` for standard launch) and returns
/// a waitable [`ElevatedChild`] handle.
pub fn spawn_shell_process_for_wait(
    exe: &Path,
    args: &[String],
    verb: Option<&str>,
) -> Result<ElevatedChild> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let verb_wide: Option<Vec<u16>> = verb.map(|v| {
            std::ffi::OsStr::new(v)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        });
        let file: Vec<u16> = exe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let quoted_args = args
            .iter()
            .map(|a| quote_win_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        let params: Vec<u16> = std::ffi::OsStr::new(&quoted_args)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: verb_wide
                .as_ref()
                .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };

        unsafe { ShellExecuteExW(&mut sei) }.map_err(|_| InstallerError::ElevationRequired)?;

        let raw_handle = if sei.hProcess.is_invalid() {
            None
        } else {
            Some(sei.hProcess.0 as isize)
        };
        Ok(ElevatedChild { raw_handle })
    }
    #[cfg(not(windows))]
    {
        let _ = (exe, args, verb);
        Err(InstallerError::ElevationRequired)
    }
}

/// Relaunches the current executable with UAC elevation (`runas`) and returns a waitable
/// [`ElevatedChild`] handle so the caller can stay alive until the elevated process finishes.
pub fn spawn_elevated_process(args: &[String]) -> Result<ElevatedChild> {
    let exe = std::env::current_exe()?;
    spawn_shell_process_for_wait(&exe, args, Some("runas"))
}

/// Relaunches the current executable with UAC elevation (`runas`) without waiting for completion.
/// Used by uninstaller paths that must exit immediately to release locks on `<install_dir>\uninstall.exe`.
pub fn relaunch_elevated(args: &[String]) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let exe = std::env::current_exe()?;
        let verb: Vec<u16> = std::ffi::OsStr::new("runas")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let file: Vec<u16> = exe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let quoted_args = args
            .iter()
            .map(|a| quote_win_arg(a))
            .collect::<Vec<_>>()
            .join(" ");
        let params: Vec<u16> = std::ffi::OsStr::new(&quoted_args)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let hinst = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR(params.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (hinst.0 as isize) <= 32 {
            return Err(InstallerError::ElevationRequired);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Err(InstallerError::ElevationRequired)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn quote_win_arg(arg: &str) -> String {
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let escaped = arg.replace('"', r#"\""#);
    format!(r#""{escaped}""#)
}

/// Adds `dir` to User or Machine `PATH` (preserving `REG_EXPAND_SZ`) and broadcasts `WM_SETTINGCHANGE`.
pub fn add_to_path(dir: &Path, scope: InstallScope) -> Result<()> {
    #[cfg(windows)]
    {
        let target = dir.to_string_lossy().trim_end_matches('\\').to_string();
        let (root, subkey) = env_registry_location(scope);
        let current = reg_read_string(root, subkey, "Path").unwrap_or_default();
        let mut entries: Vec<String> = current
            .split(';')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        if !entries
            .iter()
            .any(|e| e.trim_end_matches('\\').eq_ignore_ascii_case(&target))
        {
            entries.push(target);
            let updated = entries.join(";");
            reg_write_expand_string(root, subkey, "Path", &updated)?;
            broadcast_env_change();
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (dir, scope);
        Ok(())
    }
}

/// Persists an environment variable in User or Machine registry and broadcasts `WM_SETTINGCHANGE`.
pub fn set_env_var(name: &str, value: &str, scope: InstallScope) -> Result<()> {
    #[cfg(windows)]
    {
        let (root, subkey) = env_registry_location(scope);
        reg_write_string(root, subkey, name, value)?;
        broadcast_env_change();
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (name, value, scope);
        Ok(())
    }
}

/// Removes an environment variable only if its current value still equals `expected_value`.
pub fn remove_env_var_if_matches(
    name: &str,
    expected_value: &str,
    scope: InstallScope,
) -> Result<()> {
    #[cfg(windows)]
    {
        let (root, subkey) = env_registry_location(scope);
        if let Some(cur) = reg_read_string(root, subkey, name) {
            if cur.eq_ignore_ascii_case(expected_value) {
                let _ = reg_delete_value(root, subkey, name);
                broadcast_env_change();
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (name, expected_value, scope);
        Ok(())
    }
}

/// Finds Windows Terminal (`wt.exe`) if available on this system.
pub fn find_windows_terminal() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("wt.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let candidate = PathBuf::from(local).join(r"Microsoft\WindowsApps\wt.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Removes `dir` from User or Machine `PATH`.
pub fn remove_from_path(dir: &Path, scope: InstallScope) -> Result<()> {
    #[cfg(windows)]
    {
        let target = dir.to_string_lossy().trim_end_matches('\\').to_string();
        let (root, subkey) = env_registry_location(scope);
        let Some(current) = reg_read_string(root, subkey, "Path") else {
            return Ok(());
        };
        let entries: Vec<String> = current
            .split(';')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !s.trim_end_matches('\\').eq_ignore_ascii_case(&target))
            .map(|s| s.to_string())
            .collect();
        let updated = entries.join(";");
        reg_write_expand_string(root, subkey, "Path", &updated)?;
        broadcast_env_change();
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (dir, scope);
        Ok(())
    }
}

/// Creates a `.lnk` desktop shortcut pointing to `target_exe`.
pub fn create_desktop_shortcut(
    target_exe: &Path,
    working_dir: &Path,
    shortcut_name: &str,
    description: &str,
    icon_path: &Path,
    scope: InstallScope,
) -> Result<PathBuf> {
    let desktop = desktop_dir(scope)?;
    std::fs::create_dir_all(&desktop)?;
    let lnk_path = desktop.join(format!("{shortcut_name}.lnk"));

    #[cfg(windows)]
    {
        create_lnk_com(target_exe, working_dir, description, icon_path, &lnk_path)?;
    }
    #[cfg(not(windows))]
    {
        let _ = (target_exe, working_dir, description, icon_path);
        std::fs::write(&lnk_path, b"")?;
    }

    Ok(lnk_path)
}

/// Creates a `.lnk` Start Menu Programs shortcut inside `<Programs>/<folder_name>/`.
pub fn create_start_menu_shortcut(
    target_exe: &Path,
    working_dir: &Path,
    folder_name: &str,
    shortcut_name: &str,
    description: &str,
    icon_path: &Path,
    scope: InstallScope,
) -> Result<PathBuf> {
    let programs = start_menu_programs_dir(scope)?;
    let folder = programs.join(folder_name);
    std::fs::create_dir_all(&folder)?;
    let lnk_path = folder.join(format!("{shortcut_name}.lnk"));

    #[cfg(windows)]
    {
        create_lnk_com(target_exe, working_dir, description, icon_path, &lnk_path)?;
    }
    #[cfg(not(windows))]
    {
        let _ = (target_exe, working_dir, description, icon_path);
        std::fs::write(&lnk_path, b"")?;
    }

    Ok(lnk_path)
}

/// Removes a `.lnk` shortcut (and cleans its parent Start Menu folder if now empty).
pub fn remove_desktop_shortcut(shortcut_path: &Path) -> Result<()> {
    if shortcut_path.exists() {
        std::fs::remove_file(shortcut_path)?;
        if let Some(parent) = shortcut_path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
    Ok(())
}

/// Registers or updates the Windows `Run` auto-start value.
pub fn set_auto_start(value_name: &str, command_line: &str, scope: InstallScope) -> Result<()> {
    #[cfg(windows)]
    {
        let (root, subkey) = run_registry_location(scope);
        reg_write_string(root, subkey, value_name, command_line)?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (value_name, command_line, scope);
        Ok(())
    }
}

/// Removes the Windows `Run` auto-start value.
pub fn remove_auto_start(value_name: &str, scope: InstallScope) -> Result<()> {
    #[cfg(windows)]
    {
        let (root, subkey) = run_registry_location(scope);
        let _ = reg_delete_value(root, subkey, value_name);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (value_name, scope);
        Ok(())
    }
}

/// Registers the application in Windows Add/Remove Programs (`Uninstall` registry key).
pub fn register_uninstaller(
    branding: &ProductBranding,
    install_dir: &Path,
    uninstall_exe: &Path,
    display_icon: &Path,
    estimated_kb: u32,
    scope: InstallScope,
) -> Result<String> {
    let key_path = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
        branding.product_id
    );
    #[cfg(windows)]
    {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        let root = match scope {
            InstallScope::CurrentUser => HKEY_CURRENT_USER,
            InstallScope::AllUsers => HKEY_LOCAL_MACHINE,
        };
        let uninstall_cmd = format!(
            "\"{}\" --uninstall --install-dir \"{}\"",
            uninstall_exe.display(),
            install_dir.display()
        );
        let quiet_cmd = format!("{uninstall_cmd} --silent");

        reg_write_string(root, &key_path, "DisplayName", &branding.app_name)?;
        reg_write_string(root, &key_path, "DisplayVersion", &branding.version)?;
        reg_write_string(root, &key_path, "Publisher", &branding.publisher)?;
        reg_write_string(root, &key_path, "InstallLocation", &install_dir.to_string_lossy())?;
        reg_write_string(root, &key_path, "DisplayIcon", &display_icon.to_string_lossy())?;
        reg_write_string(root, &key_path, "UninstallString", &uninstall_cmd)?;
        reg_write_string(root, &key_path, "QuietUninstallString", &quiet_cmd)?;
        reg_write_dword(root, &key_path, "EstimatedSize", estimated_kb)?;
        reg_write_dword(root, &key_path, "NoModify", 1)?;
        reg_write_dword(root, &key_path, "NoRepair", 1)?;
    }
    #[cfg(not(windows))]
    {
        let _ = (install_dir, uninstall_exe, display_icon, estimated_kb, scope);
    }
    Ok(key_path)
}

/// Removes the Windows Add/Remove Programs `Uninstall` registry key.
pub fn unregister_uninstaller(key_path: &str, scope: InstallScope) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{
            RegDeleteTreeW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        };

        let root = match scope {
            InstallScope::CurrentUser => HKEY_CURRENT_USER,
            InstallScope::AllUsers => HKEY_LOCAL_MACHINE,
        };
        let wide: Vec<u16> = std::ffi::OsStr::new(key_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = RegDeleteTreeW(root, PCWSTR(wide.as_ptr()));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (key_path, scope);
    }
    Ok(())
}

fn desktop_dir(scope: InstallScope) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{
            FOLDERID_Desktop, FOLDERID_PublicDesktop, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
        };
        let folder_id = match scope {
            InstallScope::CurrentUser => &FOLDERID_Desktop,
            InstallScope::AllUsers => &FOLDERID_PublicDesktop,
        };
        unsafe {
            if let Ok(pwstr) = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) {
                let s = pwstr.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
                if !s.is_empty() {
                    return Ok(PathBuf::from(s));
                }
            }
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or_else(|| InstallerError::IntegrationFailed("cannot resolve Desktop path".into()))?;
    let _ = scope;
    Ok(home.join("Desktop"))
}

fn start_menu_programs_dir(scope: InstallScope) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{
            FOLDERID_CommonPrograms, FOLDERID_Programs, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
        };
        let folder_id = match scope {
            InstallScope::CurrentUser => &FOLDERID_Programs,
            InstallScope::AllUsers => &FOLDERID_CommonPrograms,
        };
        unsafe {
            if let Ok(pwstr) = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) {
                let s = pwstr.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
                if !s.is_empty() {
                    return Ok(PathBuf::from(s));
                }
            }
        }
    }
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| InstallerError::IntegrationFailed("cannot resolve Start Menu path".into()))?;
    let _ = scope;
    Ok(appdata.join(r"Microsoft\Windows\Start Menu\Programs"))
}

#[cfg(windows)]
fn create_lnk_com(
    target_exe: &Path,
    working_dir: &Path,
    description: &str,
    icon_path: &Path,
    lnk_path: &Path,
) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    fn to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    unsafe {
        let hr_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let did_init = hr_init.is_ok();

        let res: Result<()> = (|| {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                    InstallerError::IntegrationFailed(format!("CoCreateInstance(ShellLink): {e}"))
                })?;

            let target_w = to_wide(target_exe.as_os_str());
            let dir_w = to_wide(working_dir.as_os_str());
            let desc_w = to_wide(std::ffi::OsStr::new(description));
            let icon_w = to_wide(icon_path.as_os_str());
            let lnk_w = to_wide(lnk_path.as_os_str());

            link.SetPath(PCWSTR(target_w.as_ptr())).map_err(|e| {
                InstallerError::IntegrationFailed(format!("IShellLinkW::SetPath: {e}"))
            })?;
            link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))
                .map_err(|e| {
                    InstallerError::IntegrationFailed(format!(
                        "IShellLinkW::SetWorkingDirectory: {e}"
                    ))
                })?;
            link.SetDescription(PCWSTR(desc_w.as_ptr())).map_err(|e| {
                InstallerError::IntegrationFailed(format!("IShellLinkW::SetDescription: {e}"))
            })?;
            link.SetIconLocation(PCWSTR(icon_w.as_ptr()), 0)
                .map_err(|e| {
                    InstallerError::IntegrationFailed(format!("IShellLinkW::SetIconLocation: {e}"))
                })?;

            let persist: IPersistFile = link.cast().map_err(|e| {
                InstallerError::IntegrationFailed(format!("cast IPersistFile: {e}"))
            })?;
            persist
                .Save(PCWSTR(lnk_w.as_ptr()), true)
                .map_err(|e| {
                    InstallerError::IntegrationFailed(format!("IPersistFile::Save: {e}"))
                })?;
            Ok(())
        })();

        if did_init {
            CoUninitialize();
        }
        res
    }
}

#[cfg(windows)]
fn env_registry_location(scope: InstallScope) -> (windows::Win32::System::Registry::HKEY, &'static str) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    match scope {
        InstallScope::CurrentUser => (HKEY_CURRENT_USER, "Environment"),
        InstallScope::AllUsers => (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
    }
}

#[cfg(windows)]
fn run_registry_location(scope: InstallScope) -> (windows::Win32::System::Registry::HKEY, &'static str) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let subkey = r"Software\Microsoft\Windows\CurrentVersion\Run";
    match scope {
        InstallScope::CurrentUser => (HKEY_CURRENT_USER, subkey),
        InstallScope::AllUsers => (HKEY_LOCAL_MACHINE, subkey),
    }
}

#[cfg(windows)]
fn to_wide_str(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn reg_read_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    name: &str,
) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_VALUE_TYPE,
    };

    let sub_w = to_wide_str(subkey);
    let name_w = to_wide_str(name);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut kind = REG_VALUE_TYPE::default();
        let mut size: u32 = 0;
        if RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
        .is_err()
            || size < 2
        {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

#[cfg(windows)]
fn reg_write_typed_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    name: &str,
    val: &str,
    reg_type: windows::Win32::System::Registry::REG_VALUE_TYPE,
) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, KEY_WRITE, REG_OPTION_NON_VOLATILE,
    };

    let sub_w = to_wide_str(subkey);
    let name_w = to_wide_str(name);
    let val_w = to_wide_str(val);
    let bytes = unsafe {
        std::slice::from_raw_parts(val_w.as_ptr() as *const u8, val_w.len() * 2)
    };
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| InstallerError::IntegrationFailed(format!("RegCreateKeyExW({subkey}): {e}")))?;

        let set_res = RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, reg_type, Some(bytes));
        let _ = RegCloseKey(hkey);
        set_res
            .ok()
            .map_err(|e| InstallerError::IntegrationFailed(format!("RegSetValueExW({name}): {e}")))?;
    }
    Ok(())
}

#[cfg(windows)]
fn reg_write_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    name: &str,
    val: &str,
) -> Result<()> {
    reg_write_typed_string(
        root,
        subkey,
        name,
        val,
        windows::Win32::System::Registry::REG_SZ,
    )
}

#[cfg(windows)]
fn reg_write_expand_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    name: &str,
    val: &str,
) -> Result<()> {
    reg_write_typed_string(
        root,
        subkey,
        name,
        val,
        windows::Win32::System::Registry::REG_EXPAND_SZ,
    )
}

#[cfg(windows)]
fn reg_write_dword(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    name: &str,
    val: u32,
) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, KEY_WRITE, REG_DWORD,
        REG_OPTION_NON_VOLATILE,
    };

    let sub_w = to_wide_str(subkey);
    let name_w = to_wide_str(name);
    let bytes = val.to_le_bytes();
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| InstallerError::IntegrationFailed(format!("RegCreateKeyExW({subkey}): {e}")))?;

        let set_res = RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, REG_DWORD, Some(&bytes));
        let _ = RegCloseKey(hkey);
        set_res
            .ok()
            .map_err(|e| InstallerError::IntegrationFailed(format!("RegSetValueExW({name}): {e}")))?;
    }
    Ok(())
}

#[cfg(windows)]
fn reg_delete_value(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    name: &str,
) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, KEY_WRITE};

    let sub_w = to_wide_str(subkey);
    let name_w = to_wide_str(name);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), 0, KEY_WRITE, &mut hkey).is_ok() {
            let _ = RegDeleteValueW(hkey, PCWSTR(name_w.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn broadcast_env_change() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };

    let env_w = to_wide_str("Environment");
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(env_w.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            None,
        );
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_win_path(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .strip_prefix(r"\\?\")
        .unwrap_or(raw.trim())
        .replace('/', "\\");
    trimmed.trim_end_matches('\\').to_ascii_lowercase()
}

/// Terminates running CodeAgent processes whose executable lives inside `install_dir`.
/// Returns `(exe_name, pid)` pairs for processes that were terminated.
pub fn stop_processes_in_dir(install_dir: &Path) -> Vec<(String, u32)> {
    #[cfg(windows)]
    {
        use windows::core::PWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
            PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE,
        };

        let norm_dir = std::fs::canonicalize(install_dir)
            .unwrap_or_else(|_| install_dir.to_path_buf())
            .to_string_lossy()
            .to_string();
        let dir_prefix = format!("{}\\", normalize_win_path(&norm_dir));
        let self_pid = std::process::id();

        let mut stopped = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return stopped;
            };
            let mut entry = PROCESSENTRY32W::default();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let pid = entry.th32ProcessID;
                    if pid != 0 && pid != self_pid {
                        let len = entry
                            .szExeFile
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(entry.szExeFile.len());
                        let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                        if exe_name.eq_ignore_ascii_case("codeagent.exe")
                            || exe_name.eq_ignore_ascii_case("codeagent-tui.exe")
                            || exe_name.eq_ignore_ascii_case("codeagent-tui-bin.exe")
                            || exe_name.eq_ignore_ascii_case("codeagent-core.exe")
                        {
                            let access = PROCESS_QUERY_LIMITED_INFORMATION
                                | PROCESS_TERMINATE
                                | PROCESS_SYNCHRONIZE;
                            if let Ok(handle) = OpenProcess(access, false, pid) {
                                let mut buf = vec![0u16; 1024];
                                let mut buf_len = buf.len() as u32;
                                if QueryFullProcessImageNameW(
                                    handle,
                                    PROCESS_NAME_WIN32,
                                    PWSTR(buf.as_mut_ptr()),
                                    &mut buf_len,
                                )
                                .is_ok()
                                {
                                    let img_path = String::from_utf16_lossy(
                                        &buf[..buf_len as usize],
                                    );
                                    let canon_img = std::fs::canonicalize(&img_path)
                                        .unwrap_or_else(|_| PathBuf::from(&img_path))
                                        .to_string_lossy()
                                        .to_string();
                                    let norm_img = normalize_win_path(&canon_img);
                                    if norm_img.starts_with(&dir_prefix)
                                        && TerminateProcess(handle, 0).is_ok()
                                    {
                                        let _ = WaitForSingleObject(handle, 5000);
                                        stopped.push((exe_name, pid));
                                    }
                                }
                                let _ = CloseHandle(handle);
                            }
                        }
                    }
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }

        if !stopped.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        stopped
    }
    #[cfg(unix)]
    {
        let norm_dir = std::fs::canonicalize(install_dir)
            .unwrap_or_else(|_| install_dir.to_path_buf());
        let self_pid = std::process::id();
        let mut stopped = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return stopped;
        };
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == 0 || pid == self_pid {
                continue;
            }
            let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
                continue;
            };
            let exe_name = exe
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            if !matches!(
                exe_name.as_str(),
                "codeagent" | "codeagent-tui" | "codeagent-core"
            ) {
                continue;
            }
            let canon_img = std::fs::canonicalize(&exe).unwrap_or(exe);
            if !canon_img.starts_with(&norm_dir) {
                continue;
            }
            let raw_pid = pid as libc::pid_t;
            if unsafe { libc::kill(raw_pid, libc::SIGTERM) } == 0 {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while std::time::Instant::now() < deadline {
                    if !entry.path().exists() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                if entry.path().exists() {
                    let _ = unsafe { libc::kill(raw_pid, libc::SIGKILL) };
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                stopped.push((exe_name, pid));
            }
        }
        stopped
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = install_dir;
        Vec::new()
    }
}

/// Looks up previously registered `InstallLocation` entries in Windows Uninstall registry keys.
pub fn find_registered_install_locations(product_id: &str) -> Vec<(PathBuf, InstallScope)> {
    #[cfg(windows)]
    {
        use std::collections::HashSet;
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

        let subkey = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            product_id
        );
        let mut results = Vec::new();
        let mut seen = HashSet::new();

        for (root, scope) in [
            (HKEY_CURRENT_USER, InstallScope::CurrentUser),
            (HKEY_LOCAL_MACHINE, InstallScope::AllUsers),
        ] {
            if let Some(loc) = reg_read_string(root, &subkey, "InstallLocation") {
                let trimmed = loc.trim();
                if !trimmed.is_empty() {
                    let key = normalize_win_path(trimmed);
                    if seen.insert(key) {
                        results.push((PathBuf::from(trimmed), scope));
                    }
                }
            }
        }
        results
    }
    #[cfg(not(windows))]
    {
        let _ = product_id;
        Vec::new()
    }
}

/// Reads previously stored installation directory values from User (`HKCU\Environment`) and
/// System (`HKLM\...\Environment`) registry environment variables.
pub fn find_env_install_locations(env_var_name: &str) -> Vec<(PathBuf, InstallScope)> {
    let trimmed_name = env_var_name.trim();
    if trimmed_name.is_empty() {
        return Vec::new();
    }

    #[cfg(windows)]
    {
        use std::collections::HashSet;

        let mut results = Vec::new();
        let mut seen = HashSet::new();
        for scope in [InstallScope::CurrentUser, InstallScope::AllUsers] {
            let (root, subkey) = env_registry_location(scope);
            if let Some(val) = reg_read_string(root, subkey, trimmed_name) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    let key = normalize_win_path(trimmed);
                    if seen.insert(key) {
                        results.push((PathBuf::from(trimmed), scope));
                    }
                }
            }
        }
        results
    }
    #[cfg(unix)]
    {
        let trimmed_name = env_var_name.trim();
        let mut results = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push_unique = |p: PathBuf, scope: InstallScope| {
            if seen.insert(p.clone()) {
                results.push((p, scope));
            }
        };

        if !trimmed_name.is_empty() {
            if let Some(val) = std::env::var_os(trimmed_name).filter(|v| !v.is_empty()) {
                let p = PathBuf::from(val);
                let scope = if p.starts_with("/opt") || p.starts_with("/usr") {
                    InstallScope::AllUsers
                } else {
                    InstallScope::CurrentUser
                };
                push_unique(p, scope);
            }
        }

        let sys_profile = Path::new("/etc/profile.d/codeagent.sh");
        if let Ok(content) = std::fs::read_to_string(sys_profile) {
            if let Some(p) = extract_install_dir_from_shell_content(&content) {
                push_unique(p, InstallScope::AllUsers);
            }
        }

        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from) {
            for rc in [".bashrc", ".zshrc", ".profile"] {
                if let Ok(content) = std::fs::read_to_string(home.join(rc)) {
                    if let Some(p) = extract_install_dir_from_shell_content(&content) {
                        push_unique(p, InstallScope::CurrentUser);
                    }
                }
            }
            for (link_path, scope) in [
                (home.join(".local/bin/codeagent"), InstallScope::CurrentUser),
                (PathBuf::from("/usr/local/bin/codeagent"), InstallScope::AllUsers),
            ] {
                if let Ok(target) = std::fs::read_link(&link_path) {
                    if let Some(install_root) = target.parent().and_then(|bin| {
                        if bin.file_name() == Some(std::ffi::OsStr::new("bin")) {
                            bin.parent()
                        } else {
                            None
                        }
                    }) {
                        push_unique(install_root.to_path_buf(), scope);
                    }
                }
            }
        }
        results
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = trimmed_name;
        Vec::new()
    }
}

/// Applies Unix shell integration (`env.sh`, `env.fish`, optional `/etc/profile.d` or user RC managed blocks).
/// Returns `(relative_files_in_install_dir, modified_shell_files)`.
#[cfg(unix)]
pub fn apply_unix_shell_integration(
    install_dir: &Path,
    add_to_path: bool,
    env_vars: &[(String, String)],
    scope: InstallScope,
    register_shell_hooks: bool,
) -> Result<(Vec<String>, Vec<PathBuf>)> {
    use std::os::unix::fs::PermissionsExt;

    let mut installed_files = Vec::new();
    let mut modified_shell_files = Vec::new();

    let env_sh = install_dir.join("env.sh");
    std::fs::write(&env_sh, render_posix_env_script(install_dir, add_to_path, env_vars))?;
    let _ = std::fs::set_permissions(&env_sh, std::fs::Permissions::from_mode(0o644));
    installed_files.push("env.sh".to_string());

    let env_fish = install_dir.join("env.fish");
    std::fs::write(&env_fish, render_fish_env_script(install_dir, add_to_path, env_vars))?;
    let _ = std::fs::set_permissions(&env_fish, std::fs::Permissions::from_mode(0o644));
    installed_files.push("env.fish".to_string());

    if !register_shell_hooks {
        return Ok((installed_files, modified_shell_files));
    }

    match scope {
        InstallScope::CurrentUser => {
            if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from) {
                let candidates = [home.join(".bashrc"), home.join(".zshrc"), home.join(".profile")];
                let existing: Vec<PathBuf> = candidates.iter().filter(|p| p.is_file()).cloned().collect();
                let targets = if existing.is_empty() {
                    vec![home.join(".bashrc"), home.join(".profile")]
                } else {
                    existing
                };
                for rc_path in targets {
                    let prev = std::fs::read_to_string(&rc_path).unwrap_or_default();
                    let next = upsert_managed_shell_block(&prev, &env_sh);
                    if next != prev {
                        std::fs::write(&rc_path, next)?;
                        modified_shell_files.push(rc_path);
                    } else if prev.contains(MANAGED_SHELL_START) {
                        modified_shell_files.push(rc_path);
                    }
                }
                let fish_conf_dir = home.join(".config/fish/conf.d");
                if fish_conf_dir.is_dir() {
                    let fish_file = fish_conf_dir.join("codeagent.fish");
                    let source_line = format!(
                        "{MANAGED_SHELL_START}\nif test -f {0}\n    source {0}\nend\n{MANAGED_SHELL_END}\n",
                        shell_quote_posix(&env_fish.to_string_lossy())
                    );
                    std::fs::write(&fish_file, source_line)?;
                    modified_shell_files.push(fish_file);
                }
            }
        }
        InstallScope::AllUsers => {
            let profile_d = Path::new("/etc/profile.d");
            if profile_d.is_dir() {
                let sys_sh = profile_d.join("codeagent.sh");
                let prev = std::fs::read_to_string(&sys_sh).unwrap_or_default();
                let next = upsert_managed_shell_block(&prev, &env_sh);
                std::fs::write(&sys_sh, next)?;
                let _ = std::fs::set_permissions(&sys_sh, std::fs::Permissions::from_mode(0o644));
                modified_shell_files.push(sys_sh);
            }
            let etc_fish = Path::new("/etc/fish/conf.d");
            if etc_fish.is_dir() {
                let fish_file = etc_fish.join("codeagent.fish");
                let source_line = format!(
                    "{MANAGED_SHELL_START}\nif test -f {0}\n    source {0}\nend\n{MANAGED_SHELL_END}\n",
                    shell_quote_posix(&env_fish.to_string_lossy())
                );
                std::fs::write(&fish_file, source_line)?;
                modified_shell_files.push(fish_file);
            }
        }
    }

    Ok((installed_files, modified_shell_files))
}

#[cfg(unix)]
pub fn cleanup_unix_shell_integration(modified_files: &[PathBuf]) {
    for path in modified_files {
        if !path.is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        let cleaned = remove_managed_shell_block(&content);
        let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        if cleaned.is_empty() && (file_name == "codeagent.sh" || file_name == "codeagent.fish") {
            let _ = std::fs::remove_file(path);
        } else if cleaned != content {
            let _ = std::fs::write(path, cleaned);
        }
    }
}

#[cfg(unix)]
pub fn create_bin_symlink(core_exe: &Path, scope: InstallScope) -> Result<Option<PathBuf>> {
    use std::os::unix::fs::symlink;

    let link_dir = match scope {
        InstallScope::CurrentUser => {
            let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from) else {
                return Ok(None);
            };
            home.join(".local/bin")
        }
        InstallScope::AllUsers => PathBuf::from("/usr/local/bin"),
    };
    if !link_dir.exists() {
        std::fs::create_dir_all(&link_dir)?;
    }
    let link_path = link_dir.join("codeagent");
    if let Ok(meta) = std::fs::symlink_metadata(&link_path) {
        if meta.file_type().is_symlink() {
            let _ = std::fs::remove_file(&link_path);
        } else {
            return Ok(None);
        }
    }
    symlink(core_exe, &link_path)?;
    Ok(Some(link_path))
}

#[cfg(unix)]
pub fn remove_bin_symlink(symlink_path: &Path, install_dir: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(symlink_path) {
        if meta.file_type().is_symlink() {
            if let Ok(target) = std::fs::read_link(symlink_path) {
                if target.starts_with(install_dir) || !target.exists() {
                    let _ = std::fs::remove_file(symlink_path);
                }
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
pub fn create_unix_desktop_entry(
    core_exe: &Path,
    branding: &ProductBranding,
    scope: InstallScope,
) -> Result<Option<PathBuf>> {
    let apps_dir = match scope {
        InstallScope::CurrentUser => {
            let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from) else {
                return Ok(None);
            };
            home.join(".local/share/applications")
        }
        InstallScope::AllUsers => PathBuf::from("/usr/share/applications"),
    };
    std::fs::create_dir_all(&apps_dir)?;
    let desktop_file = apps_dir.join(format!("{}.desktop", branding.product_id.to_ascii_lowercase()));
    let body = format!(
        "[Desktop Entry]\nType=Application\nName={}\nComment={}\nExec={}\nTerminal=true\nCategories=Development;\n",
        branding.app_name,
        branding.tagline_en,
        core_exe.display()
    );
    std::fs::write(&desktop_file, body)?;
    Ok(Some(desktop_file))
}

#[cfg(unix)]
pub fn remove_unix_desktop_entry(desktop_file: &Path) -> Result<()> {
    if desktop_file.is_file() {
        let _ = std::fs::remove_file(desktop_file);
    }
    Ok(())
}

/// Applies `CREATE_NO_WINDOW` on Windows so background CLI/hook subprocesses do not flash a console window.
pub(crate) fn hide_console_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    #[test]
    fn env_registry_location_maps_user_and_system_scopes() {
        let (user_root, user_subkey) = env_registry_location(InstallScope::CurrentUser);
        assert_eq!(user_root, HKEY_CURRENT_USER);
        assert_eq!(user_subkey, "Environment");

        let (sys_root, sys_subkey) = env_registry_location(InstallScope::AllUsers);
        assert_eq!(sys_root, HKEY_LOCAL_MACHINE);
        assert_eq!(
            sys_subkey,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"
        );
    }

    #[test]
    fn user_env_var_roundtrip_and_cleanup() {
        let var_name = format!("CODEAGENT_TEST_INSTALL_DIR_{}", std::process::id());
        let test_path = r"C:\Temp\CodeAgentTestInstallDir";
        let _ = remove_env_var_if_matches(&var_name, test_path, InstallScope::CurrentUser);

        set_env_var(&var_name, test_path, InstallScope::CurrentUser).unwrap();
        let found = find_env_install_locations(&var_name);
        assert!(found
            .iter()
            .any(|(p, s)| p == Path::new(test_path) && *s == InstallScope::CurrentUser));

        remove_env_var_if_matches(&var_name, test_path, InstallScope::CurrentUser).unwrap();
        let after = find_env_install_locations(&var_name);
        assert!(after.is_empty(), "registry test var should be removed");
    }
}
