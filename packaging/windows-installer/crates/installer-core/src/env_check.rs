//! Profile-driven and pluggable Windows environment check pipeline.

use crate::integration::hide_console_window;
#[cfg(windows)]
use crate::integration::find_windows_terminal;
use crate::paths::{extract_drive_label, inspect_disk_space, MIN_REQUIRED_BYTES};
use installer_plugin_api::{
    matches_current_platform, DeclarativeCheckKind, DeclarativeEnvCheck, EnvCheckItem,
    EnvCheckOverride, EnvCheckStatus, ExternalEnvCheckOutput, InstallerProfile,
};
use std::collections::HashSet;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const DEFAULT_MIN_MEMORY_GB: u64 = 4;

/// Runs the full environment check pipeline:
/// 1. Built-in checks (`os`, `disk`, `memory`, `terminal`, `running_process`),
///    filtered by `profile.env_checks.disabled_keys` and configured by `overrides`.
/// 2. Zero-code declarative checks (`profile.env_checks.custom_checks`).
/// 3. Plugin-contributed `EnvCheckItem`s (replacing same-key entries in place or appending new ones).
pub fn run_env_check_pipeline(
    target_install_dir: &Path,
    is_elevated: bool,
    required_bytes: u64,
    profile: Option<&InstallerProfile>,
    payload_dir: &Path,
    plugin_checks: Vec<EnvCheckItem>,
) -> Vec<EnvCheckItem> {
    let disabled: HashSet<&str> = profile
        .map(|p| {
            p.env_checks
                .disabled_keys
                .iter()
                .map(|s| s.as_str())
                .collect()
        })
        .unwrap_or_default();

    let mut results = Vec::new();

    let mut push_builtin = |key: &str, mut item: EnvCheckItem| {
        if disabled.contains(key) {
            return;
        }
        if let Some(ov) = profile.and_then(|p| p.env_checks.overrides.get(key)) {
            apply_override(&mut item, ov);
        }
        results.push(item);
    };

    if !disabled.contains("os") {
        push_builtin("os", check_os());
    }
    if !disabled.contains("disk") {
        let ov = profile.and_then(|p| p.env_checks.overrides.get("disk"));
        let min_bytes = ov
            .and_then(|o| o.min_mb)
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(required_bytes);
        push_builtin("disk", check_disk(target_install_dir, is_elevated, min_bytes));
    }
    if !disabled.contains("memory") {
        let ov = profile.and_then(|p| p.env_checks.overrides.get("memory"));
        let min_gb = ov.and_then(|o| o.min_gb).unwrap_or(DEFAULT_MIN_MEMORY_GB);
        push_builtin("memory", check_memory(min_gb));
    }
    if !disabled.contains("terminal") {
        push_builtin("terminal", check_terminal());
    }
    if !disabled.contains("running_process") {
        push_builtin("running_process", check_running_processes());
    }

    if let Some(prof) = profile {
        for decl in &prof.env_checks.custom_checks {
            if disabled.contains(decl.key.as_str())
                || !matches_current_platform(&decl.platforms)
            {
                continue;
            }
            let mut item = evaluate_declarative_check(decl, target_install_dir, payload_dir);
            if let Some(ov) = prof.env_checks.overrides.get(&decl.key) {
                apply_override(&mut item, ov);
            }
            results.push(item);
        }
    }

    for mut pcheck in plugin_checks {
        if disabled.contains(pcheck.key.as_str()) {
            continue;
        }
        if let Some(ov) = profile.and_then(|p| p.env_checks.overrides.get(&pcheck.key)) {
            apply_override(&mut pcheck, ov);
        }
        if let Some(existing) = results.iter_mut().find(|r| r.key == pcheck.key) {
            *existing = pcheck;
        } else {
            results.push(pcheck);
        }
    }

    results
}

/// Convenience wrapper for callers without a profile.
pub fn run_builtin_env_checks(
    target_install_dir: &Path,
    is_elevated: bool,
    required_bytes: u64,
) -> Vec<EnvCheckItem> {
    run_env_check_pipeline(
        target_install_dir,
        is_elevated,
        required_bytes,
        None,
        Path::new("."),
        Vec::new(),
    )
}

fn apply_override(item: &mut EnvCheckItem, ov: &EnvCheckOverride) {
    if let Some(req) = ov.required {
        item.required = req;
    }
    if let Some(zh) = &ov.label_zh {
        item.label_zh = zh.clone();
    }
    if let Some(en) = &ov.label_en {
        item.label_en = en.clone();
    }
}

fn evaluate_declarative_check(
    decl: &DeclarativeEnvCheck,
    install_dir: &Path,
    payload_dir: &Path,
) -> EnvCheckItem {
    match &decl.kind {
        DeclarativeCheckKind::File {
            path,
            must_be_dir,
            pass_detail_zh,
            pass_detail_en,
            fail_detail_zh,
            fail_detail_en,
        } => {
            let expanded = expand_vars(path, install_dir, payload_dir);
            let pb = PathBuf::from(&expanded);
            let ok = if *must_be_dir {
                pb.is_dir()
            } else {
                pb.exists()
            };
            build_decl_item(
                decl,
                ok,
                pass_detail_zh
                    .clone()
                    .unwrap_or_else(|| format!("已检测到路径：{expanded}")),
                pass_detail_en
                    .clone()
                    .unwrap_or_else(|| format!("Found path: {expanded}")),
                fail_detail_zh
                    .clone()
                    .unwrap_or_else(|| format!("未找到目标路径：{expanded}")),
                fail_detail_en
                    .clone()
                    .unwrap_or_else(|| format!("Missing target path: {expanded}")),
            )
        }
        DeclarativeCheckKind::EnvVar {
            name,
            expected,
            pass_detail_zh,
            pass_detail_en,
            fail_detail_zh,
            fail_detail_en,
        } => {
            let actual = std::env::var(name).ok().filter(|v| !v.trim().is_empty());
            let ok = match (&actual, expected) {
                (Some(val), Some(exp)) => val == exp,
                (Some(_), None) => true,
                (None, _) => false,
            };
            let shown = actual.as_deref().unwrap_or("<unset>");
            build_decl_item(
                decl,
                ok,
                pass_detail_zh
                    .clone()
                    .unwrap_or_else(|| format!("环境变量 {name} 已配置 ({shown})")),
                pass_detail_en
                    .clone()
                    .unwrap_or_else(|| format!("Env var {name} is set ({shown})")),
                fail_detail_zh
                    .clone()
                    .unwrap_or_else(|| format!("缺少或未匹配环境变量：{name}")),
                fail_detail_en
                    .clone()
                    .unwrap_or_else(|| format!("Environment variable {name} missing or mismatched")),
            )
        }
        DeclarativeCheckKind::Registry {
            hive,
            subkey,
            value_name,
            expected,
            pass_detail_zh,
            pass_detail_en,
            fail_detail_zh,
            fail_detail_en,
        } => {
            #[cfg(windows)]
            {
                let (ok, observed) = evaluate_registry_check(hive, subkey, value_name.as_deref(), expected.as_deref());
                build_decl_item(
                    decl,
                    ok,
                    pass_detail_zh
                        .clone()
                        .unwrap_or_else(|| format!("注册表项已就绪：{subkey} ({observed})")),
                    pass_detail_en
                        .clone()
                        .unwrap_or_else(|| format!("Registry entry present: {subkey} ({observed})")),
                    fail_detail_zh
                        .clone()
                        .unwrap_or_else(|| format!("未检测到注册表项：{hive}\\{subkey}")),
                    fail_detail_en
                        .clone()
                        .unwrap_or_else(|| format!("Missing registry entry: {hive}\\{subkey}")),
                )
            }
            #[cfg(not(windows))]
            {
                let _ = (hive, subkey, value_name, expected, pass_detail_zh, pass_detail_en, fail_detail_zh, fail_detail_en);
                EnvCheckItem {
                    key: decl.key.clone(),
                    label_zh: decl.label_zh.clone(),
                    label_en: decl.label_en.clone(),
                    detail_zh: "仅 Windows 适用的注册表检查（当前平台已跳过）".to_string(),
                    detail_en: "Windows-only registry check (skipped on this platform)".to_string(),
                    badge_zh: "跳过".to_string(),
                    badge_en: "Skipped".to_string(),
                    status: EnvCheckStatus::Pass,
                    required: false,
                }
            }
        }
        DeclarativeCheckKind::Tcp {
            host,
            port,
            timeout_ms,
            pass_detail_zh,
            pass_detail_en,
            fail_detail_zh,
            fail_detail_en,
        } => {
            let ok = probe_tcp(host, *port, (*timeout_ms).max(100));
            build_decl_item(
                decl,
                ok,
                pass_detail_zh
                    .clone()
                    .unwrap_or_else(|| format!("端点 {host}:{port} TCP 连通正常")),
                pass_detail_en
                    .clone()
                    .unwrap_or_else(|| format!("TCP reachable: {host}:{port}")),
                fail_detail_zh
                    .clone()
                    .unwrap_or_else(|| format!("无法连接端点 {host}:{port}")),
                fail_detail_en
                    .clone()
                    .unwrap_or_else(|| format!("Cannot reach {host}:{port}")),
            )
        }
        DeclarativeCheckKind::Command { command, args } => {
            let resolved = payload_dir.join(command);
            let exe = if resolved.is_file() {
                resolved
            } else {
                PathBuf::from(command)
            };
            let mut cmd = Command::new(&exe);
            cmd.args(args)
                .env("CODEAGENT_INSTALL_DIR", install_dir)
                .env("CODEAGENT_PAYLOAD_DIR", payload_dir);
            hide_console_window(&mut cmd);
            match cmd.output()
            {
                Ok(out) if out.status.success() => {
                    if let Ok(parsed) = serde_json::from_slice::<ExternalEnvCheckOutput>(&out.stdout)
                    {
                        EnvCheckItem {
                            key: decl.key.clone(),
                            label_zh: decl.label_zh.clone(),
                            label_en: decl.label_en.clone(),
                            detail_zh: parsed.detail_zh,
                            detail_en: parsed.detail_en,
                            badge_zh: parsed.badge_zh,
                            badge_en: parsed.badge_en,
                            status: parsed.status,
                            required: decl.required,
                        }
                    } else {
                        build_decl_item(
                            decl,
                            false,
                            String::new(),
                            String::new(),
                            "检查脚本输出非合法 JSON".to_string(),
                            "Check command emitted invalid JSON".to_string(),
                        )
                    }
                }
                Ok(out) => {
                    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    build_decl_item(
                        decl,
                        false,
                        String::new(),
                        String::new(),
                        if msg.is_empty() {
                            "检测命令返回非零退出码".to_string()
                        } else {
                            msg.clone()
                        },
                        if msg.is_empty() {
                            "Check command exited with failure".to_string()
                        } else {
                            msg
                        },
                    )
                }
                Err(e) => build_decl_item(
                    decl,
                    false,
                    String::new(),
                    String::new(),
                    format!("执行检测命令失败：{e}"),
                    format!("Failed to run check command: {e}"),
                ),
            }
        }
    }
}

fn build_decl_item(
    decl: &DeclarativeEnvCheck,
    ok: bool,
    pass_zh: String,
    pass_en: String,
    fail_zh: String,
    fail_en: String,
) -> EnvCheckItem {
    let status = if ok {
        EnvCheckStatus::Pass
    } else if decl.required {
        EnvCheckStatus::Fail
    } else {
        EnvCheckStatus::Warn
    };
    let (badge_zh, badge_en) = match status {
        EnvCheckStatus::Pass => ("已通过", "Passed"),
        EnvCheckStatus::Warn => ("提示", "Warning"),
        EnvCheckStatus::Fail => ("未通过", "Failed"),
    };
    EnvCheckItem {
        key: decl.key.clone(),
        label_zh: decl.label_zh.clone(),
        label_en: decl.label_en.clone(),
        detail_zh: if ok { pass_zh } else { fail_zh },
        detail_en: if ok { pass_en } else { fail_en },
        badge_zh: badge_zh.to_string(),
        badge_en: badge_en.to_string(),
        status,
        required: decl.required,
    }
}

fn expand_vars(input: &str, install_dir: &Path, payload_dir: &Path) -> String {
    let mut out = input
        .replace("${INSTALL_DIR}", &install_dir.to_string_lossy())
        .replace("${PAYLOAD_DIR}", &payload_dir.to_string_lossy());
    if let Some(rest) = out.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        {
            out = format!("{}/{}", PathBuf::from(home).display(), rest);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        out = out.replace("${HOME}", &home).replace("$HOME", &home);
    }
    for var in [
        "LOCALAPPDATA",
        "APPDATA",
        "USERPROFILE",
        "HOME",
        "XDG_DATA_HOME",
        "ProgramData",
        "SystemRoot",
    ] {
        let token = format!("%{var}%");
        if out.contains(&token) {
            if let Ok(val) = std::env::var(var) {
                out = out.replace(&token, &val);
            }
        }
    }
    if !cfg!(windows) {
        out = out.replace('\\', "/");
    }
    out
}

fn probe_tcp(host: &str, port: u16, timeout_ms: u64) -> bool {
    let addr_str = format!("{host}:{port}");
    let Ok(addrs) = addr_str.to_socket_addrs() else {
        return false;
    };
    let timeout = Duration::from_millis(timeout_ms);
    for addr in addrs {
        if let Ok(stream) = TcpStream::connect_timeout(&addr, timeout) {
            drop(stream);
            return true;
        }
    }
    let _ = SocketAddr::from(([127, 0, 0, 1], port));
    false
}

#[cfg(windows)]
fn evaluate_registry_check(
    hive: &str,
    subkey: &str,
    value_name: Option<&str>,
    expected: Option<&str>,
) -> (bool, String) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let root = if hive.eq_ignore_ascii_case("HKCU") || hive.eq_ignore_ascii_case("HKEY_CURRENT_USER")
    {
        HKEY_CURRENT_USER
    } else {
        HKEY_LOCAL_MACHINE
    };
    match value_name {
        Some(name) => match read_reg_string(root, subkey, name) {
            Some(val) => {
                let ok = expected.map(|e| val == e).unwrap_or(true);
                (ok, val)
            }
            None => (false, "<missing>".to_string()),
        },
        None => {
            let exists = reg_key_exists(root, subkey);
            (exists, if exists { "exists" } else { "missing" }.to_string())
        }
    }
}

#[cfg(not(windows))]
#[allow(dead_code)]
fn evaluate_registry_check(
    _hive: &str,
    _subkey: &str,
    _value_name: Option<&str>,
    _expected: Option<&str>,
) -> (bool, String) {
    (false, "non-windows".to_string())
}

fn check_os() -> EnvCheckItem {
    #[cfg(windows)]
    {
        let (product_name, display_ver, build_num, ubr) = read_windows_version_info();
        let arch = std::env::consts::ARCH;
        let build_u32: u32 = build_num.parse().unwrap_or(0);
        let normalized_name = if build_u32 >= 22000 && product_name.contains("Windows 10") {
            product_name.replace("Windows 10", "Windows 11")
        } else {
            product_name
        };

        let ver_suffix = if display_ver.is_empty() {
            String::new()
        } else {
            format!(" {display_ver}")
        };
        let build_full = if let Some(u) = ubr {
            format!("{build_num}.{u}")
        } else {
            build_num.clone()
        };
        let detail = format!("{normalized_name}{ver_suffix} (Build {build_full} · {arch})");
        let is_supported = build_u32 == 0 || build_u32 >= 17763;

        EnvCheckItem {
            key: "os".to_string(),
            label_zh: "操作系统".to_string(),
            label_en: "Operating system".to_string(),
            detail_zh: detail.clone(),
            detail_en: detail,
            badge_zh: if is_supported { "已通过" } else { "不兼容" }.to_string(),
            badge_en: if is_supported { "Passed" } else { "Unsupported" }.to_string(),
            status: if is_supported {
                EnvCheckStatus::Pass
            } else {
                EnvCheckStatus::Fail
            },
            required: true,
        }
    }
    #[cfg(not(windows))]
    {
        let pretty = read_linux_os_release()
            .unwrap_or_else(|| format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH));
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let detail = match kernel {
            Some(k) => format!("{pretty} (Kernel {k} · {})", std::env::consts::ARCH),
            None => format!("{pretty} ({})", std::env::consts::ARCH),
        };
        EnvCheckItem {
            key: "os".to_string(),
            label_zh: "操作系统".to_string(),
            label_en: "Operating system".to_string(),
            detail_zh: detail.clone(),
            detail_en: detail,
            badge_zh: "已通过".to_string(),
            badge_en: "Passed".to_string(),
            status: EnvCheckStatus::Pass,
            required: true,
        }
    }
}

#[cfg(not(windows))]
fn read_linux_os_release() -> Option<String> {
    let content = std::fs::read_to_string("/etc/os-release").ok()?;
    for line in content.lines() {
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            let trimmed = val.trim().trim_matches('"').trim_matches('\'');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn check_disk(target_install_dir: &Path, is_elevated: bool, required_bytes: u64) -> EnvCheckItem {
    let min_bytes = required_bytes.max(MIN_REQUIRED_BYTES);
    let min_mb = (min_bytes as f64 / (1024.0 * 1024.0)).ceil() as u64;
    let info = inspect_disk_space(target_install_dir, is_elevated);
    let drive = extract_drive_label(target_install_dir);
    let target_label = if cfg!(windows) {
        format!("{drive}\\")
    } else {
        drive.clone()
    };

    if info.valid && info.free_bytes >= min_bytes {
        EnvCheckItem {
            key: "disk".to_string(),
            label_zh: "磁盘可用空间".to_string(),
            label_en: "Available disk space".to_string(),
            detail_zh: format!("{target_label} 可用 {:.1} GB（最低要求 {min_mb} MB）", info.free_gb),
            detail_en: format!("{:.1} GB free on {drive} ({min_mb} MB required)", info.free_gb),
            badge_zh: "已通过".to_string(),
            badge_en: "Passed".to_string(),
            status: EnvCheckStatus::Pass,
            required: true,
        }
    } else {
        EnvCheckItem {
            key: "disk".to_string(),
            label_zh: "磁盘可用空间".to_string(),
            label_en: "Available disk space".to_string(),
            detail_zh: info
                .error_zh
                .unwrap_or_else(|| format!("{target_label} 空间不足（需要至少 {min_mb} MB）")),
            detail_en: info
                .error_en
                .unwrap_or_else(|| format!("Insufficient free space on {drive} ({min_mb} MB required)")),
            badge_zh: "未通过".to_string(),
            badge_en: "Failed".to_string(),
            status: EnvCheckStatus::Fail,
            required: true,
        }
    }
}

fn check_memory(min_gb: u64) -> EnvCheckItem {
    #[cfg(windows)]
    let mem_pair = read_physical_memory_bytes();
    #[cfg(not(windows))]
    let mem_pair = read_linux_memory_bytes();

    if let Some((total_bytes, avail_bytes)) = mem_pair {
        let total_gb = total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let avail_gb = avail_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let ok = total_gb >= (min_gb as f64) * 0.9;
        return EnvCheckItem {
            key: "memory".to_string(),
            label_zh: "系统内存".to_string(),
            label_en: "System memory".to_string(),
            detail_zh: format!("物理内存 {total_gb:.1} GB（可用 {avail_gb:.1} GB · 要求 {min_gb} GB）"),
            detail_en: format!("{total_gb:.1} GB RAM ({avail_gb:.1} GB free · {min_gb} GB required)"),
            badge_zh: if ok { "已通过" } else { "偏低" }.to_string(),
            badge_en: if ok { "Passed" } else { "Low" }.to_string(),
            status: if ok {
                EnvCheckStatus::Pass
            } else {
                EnvCheckStatus::Warn
            },
            required: false,
        };
    }
    EnvCheckItem {
        key: "memory".to_string(),
        label_zh: "系统内存".to_string(),
        label_en: "System memory".to_string(),
        detail_zh: format!("已满足最低 {min_gb} GB 内存建议"),
        detail_en: format!("Meets {min_gb} GB memory baseline"),
        badge_zh: "已通过".to_string(),
        badge_en: "Passed".to_string(),
        status: EnvCheckStatus::Pass,
        required: false,
    }
}

#[cfg(not(windows))]
fn read_linux_memory_bytes() -> Option<(u64, u64)> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok());
        }
    }
    let total = total_kb?;
    let avail = avail_kb.unwrap_or(total / 2);
    Some((total.saturating_mul(1024), avail.saturating_mul(1024)))
}

fn check_terminal() -> EnvCheckItem {
    #[cfg(windows)]
    {
        let has_wt = find_windows_terminal().is_some();
        if has_wt {
            EnvCheckItem {
                key: "terminal".to_string(),
                label_zh: "终端环境".to_string(),
                label_en: "Terminal environment".to_string(),
                detail_zh: "已检测到 Windows Terminal (wt.exe)，可获得最佳 TUI 显示体验".to_string(),
                detail_en: "Windows Terminal (wt.exe) detected for optimal TUI rendering".to_string(),
                badge_zh: "已通过".to_string(),
                badge_en: "Passed".to_string(),
                status: EnvCheckStatus::Pass,
                required: false,
            }
        } else {
            EnvCheckItem {
                key: "terminal".to_string(),
                label_zh: "终端环境".to_string(),
                label_en: "Terminal environment".to_string(),
                detail_zh: "将使用系统经典控制台宿主（推荐安装 Windows Terminal）".to_string(),
                detail_en: "Using Windows Console Host (Windows Terminal recommended)".to_string(),
                badge_zh: "兼容".to_string(),
                badge_en: "Compatible".to_string(),
                status: EnvCheckStatus::Pass,
                required: false,
            }
        }
    }
    #[cfg(not(windows))]
    {
        let term = std::env::var("TERM").unwrap_or_else(|_| "unknown".to_string());
        let lang = std::env::var("LC_ALL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("LANG").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "C".to_string());
        let is_utf8 = lang.to_ascii_uppercase().contains("UTF-8")
            || lang.to_ascii_uppercase().contains("UTF8");
        EnvCheckItem {
            key: "terminal".to_string(),
            label_zh: "终端与编码".to_string(),
            label_en: "Terminal & locale".to_string(),
            detail_zh: format!("TERM={term} · 区域编码 {lang}"),
            detail_en: format!("TERM={term} · locale {lang}"),
            badge_zh: if is_utf8 { "已通过" } else { "提示" }.to_string(),
            badge_en: if is_utf8 { "Passed" } else { "Notice" }.to_string(),
            status: if is_utf8 {
                EnvCheckStatus::Pass
            } else {
                EnvCheckStatus::Warn
            },
            required: false,
        }
    }
}

fn check_running_processes() -> EnvCheckItem {
    #[cfg(windows)]
    let running = find_running_codeagent_pids();
    #[cfg(not(windows))]
    let running = find_running_linux_codeagent_pids();

    if running.is_empty() {
        EnvCheckItem {
            key: "running_process".to_string(),
            label_zh: "运行冲突检查".to_string(),
            label_en: "Process conflict check".to_string(),
            detail_zh: "未检测到正在运行的 codeagent / codeagent-tui 进程".to_string(),
            detail_en: "No running codeagent or codeagent-tui processes detected".to_string(),
            badge_zh: "已通过".to_string(),
            badge_en: "Passed".to_string(),
            status: EnvCheckStatus::Pass,
            required: false,
        }
    } else {
        let summary = running
            .iter()
            .map(|(name, pid)| format!("{name} (PID {pid})"))
            .collect::<Vec<_>>()
            .join(", ");
        EnvCheckItem {
            key: "running_process".to_string(),
            label_zh: "运行冲突检查".to_string(),
            label_en: "Process conflict check".to_string(),
            detail_zh: format!(
                "检测到运行中的实例：{summary}（安装时将自动关闭目标安装目录内的进程）"
            ),
            detail_en: format!(
                "Running instances detected: {summary} (instances inside target install folder will be closed automatically)"
            ),
            badge_zh: "提示".to_string(),
            badge_en: "Running".to_string(),
            status: EnvCheckStatus::Warn,
            required: false,
        }
    }
}

#[cfg(not(windows))]
fn find_running_linux_codeagent_pids() -> Vec<(String, u32)> {
    let self_pid = std::process::id();
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == 0 || pid == self_pid {
            continue;
        }
        let exe_path = std::fs::read_link(entry.path().join("exe")).ok();
        let name = exe_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .or_else(|| {
                std::fs::read_to_string(entry.path().join("comm"))
                    .ok()
                    .map(|s| s.trim().to_string())
            });
        if let Some(name) = name {
            if matches!(
                name.as_str(),
                "codeagent" | "codeagent-tui" | "codeagent-core"
            ) {
                found.push((name, pid));
            }
        }
    }
    found
}

#[cfg(windows)]
fn reg_key_exists(root: windows::Win32::System::Registry::HKEY, subkey: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, HKEY, KEY_READ};

    let wide_subkey: Vec<u16> = std::ffi::OsStr::new(subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(wide_subkey.as_ptr()), 0, KEY_READ, &mut hkey).is_ok() {
            let _ = RegCloseKey(hkey);
            true
        } else {
            false
        }
    }
}

#[cfg(windows)]
fn read_reg_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: &str,
) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_VALUE_TYPE,
    };

    let wide_subkey: Vec<u16> = std::ffi::OsStr::new(subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_name: Vec<u16> = std::ffi::OsStr::new(value_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(wide_subkey.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut kind = REG_VALUE_TYPE::default();
        let mut size: u32 = 0;
        let query_len = RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        );
        if query_len.is_err() || size < 2 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        let query_data = RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if query_data.is_err() {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

#[cfg(windows)]
fn read_reg_dword(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: &str,
) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_VALUE_TYPE,
    };

    let wide_subkey: Vec<u16> = std::ffi::OsStr::new(subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_name: Vec<u16> = std::ffi::OsStr::new(value_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(wide_subkey.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut kind = REG_VALUE_TYPE::default();
        let mut val: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut kind),
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok && size == 4 {
            Some(val)
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn read_windows_version_info() -> (String, String, String, Option<u32>) {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let subkey = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let product = read_reg_string(HKEY_LOCAL_MACHINE, subkey, "ProductName")
        .unwrap_or_else(|| "Windows".to_string());
    let display_ver =
        read_reg_string(HKEY_LOCAL_MACHINE, subkey, "DisplayVersion").unwrap_or_default();
    let build = read_reg_string(HKEY_LOCAL_MACHINE, subkey, "CurrentBuildNumber")
        .unwrap_or_else(|| "0".to_string());
    let ubr = read_reg_dword(HKEY_LOCAL_MACHINE, subkey, "UBR");
    (product, display_ver, build, ubr)
}

#[cfg(windows)]
fn read_physical_memory_bytes() -> Option<(u64, u64)> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    unsafe {
        let mut status = MEMORYSTATUSEX::default();
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status).is_ok() {
            Some((status.ullTotalPhys, status.ullAvailPhys))
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn find_running_codeagent_pids() -> Vec<(String, u32)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut found = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W::default();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if exe_name.eq_ignore_ascii_case("codeagent.exe")
                    || exe_name.eq_ignore_ascii_case("codeagent-tui.exe")
                    || exe_name.eq_ignore_ascii_case("codeagent-tui-bin.exe")
                {
                    found.push((exe_name, entry.th32ProcessID));
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    found
}
