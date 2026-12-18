//! Cross-platform pure-text interactive wizard and silent CLI installer for CodeAgent.

use clap::{Parser, ValueEnum};
use installer_core::integration::is_elevated;
use installer_core::paths::{is_legacy_resident_default_dir, validate_config_dir};
use installer_core::InstallerEngine;
use installer_plugin_api::{
    ComponentSpec, EnvCheckItem, EnvCheckStatus, InstallOptions, InstallProgressEvent,
    InstallScope, InstalledReceipt, LogLevel, PreviousInstallInfo, ProgressSink,
};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum UiLang {
    Zh,
    En,
}

impl UiLang {
    fn detect_from_codeagent_env(codeagent_lang: Option<&str>) -> Self {
        if let Some(val) = codeagent_lang {
            let lower = val.trim().to_ascii_lowercase();
            if lower.starts_with("en") {
                return Self::En;
            }
            if lower.starts_with("zh") {
                return Self::Zh;
            }
        }
        Self::Zh
    }

    fn detect() -> Self {
        let codeagent_lang = std::env::var("CODEAGENT_LANG").ok();
        Self::detect_from_codeagent_env(codeagent_lang.as_deref())
    }

    fn text<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliScope {
    User,
    All,
    System,
}

impl From<CliScope> for InstallScope {
    fn from(value: CliScope) -> Self {
        match value {
            CliScope::User => InstallScope::CurrentUser,
            CliScope::All | CliScope::System => InstallScope::AllUsers,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "codeagent-installer-cli",
    version,
    about = "CodeAgent interactive text wizard and silent installer/uninstaller"
)]
struct CliArgs {
    /// Override payload directory containing installer-profile.json and archives
    #[arg(long)]
    payload_dir: Option<PathBuf>,

    /// Run in non-interactive silent mode
    #[arg(short = 'y', long, overrides_with = "silent")]
    silent: bool,

    /// Upgrade an existing installation in place
    #[arg(long, overrides_with = "upgrade")]
    upgrade: bool,

    /// Uninstall CodeAgent from the target installation directory
    #[arg(long, overrides_with = "uninstall")]
    uninstall: bool,

    /// Remove user configuration directory during uninstall
    #[arg(long, alias = "remove-data")]
    purge_data: bool,

    /// Installation scope: user (CurrentUser) or all/system (AllUsers)
    #[arg(long, value_enum)]
    scope: Option<CliScope>,

    /// Override installation directory
    #[arg(long, alias = "prefix")]
    install_dir: Option<PathBuf>,

    /// Override user configuration directory (defaults to ~/.cac)
    #[arg(long, alias = "config-dir")]
    data_dir: Option<PathBuf>,

    /// Comma-separated optional component IDs (or "none" / "all")
    #[arg(long)]
    components: Option<String>,

    /// Skip PATH and shell RC integration (still generates env.sh/env.fish on Unix)
    #[arg(long)]
    no_path: bool,

    /// Create desktop shortcut / .desktop application entry
    #[arg(long)]
    desktop_shortcut: bool,

    /// Register auto-start (where supported)
    #[arg(long)]
    auto_start: bool,

    /// Skip uninstaller helper / registration
    #[arg(long)]
    no_register_uninstaller: bool,

    /// UI output language (zh or en)
    #[arg(long, value_enum)]
    lang: Option<UiLang>,

    /// Optional log file path
    #[arg(long)]
    log_file: Option<PathBuf>,

    /// Write the generated environment activation script path (env.sh) to this file
    #[arg(long)]
    write_env_path_to: Option<PathBuf>,

    /// Spawn a new interactive shell with CodeAgent activated after installation completes
    #[arg(long)]
    activate_shell: bool,
}

struct ConsoleProgressSink {
    lang: UiLang,
    log_file: Option<Mutex<std::fs::File>>,
}

impl ConsoleProgressSink {
    fn new(lang: UiLang, log_path: Option<&Path>) -> Self {
        let log_file = log_path.and_then(|path| {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
                .map(Mutex::new)
        });
        Self { lang, log_file }
    }
}

impl ProgressSink for ConsoleProgressSink {
    fn emit(&self, event: InstallProgressEvent) {
        let stage = self
            .lang
            .text(&event.stage_zh, &event.stage_en)
            .trim_end_matches("...")
            .trim_end_matches('…');
        let msg = self.lang.text(&event.log_zh, &event.log_en);
        let prefix = match event.level {
            LogLevel::Info => "",
            LogLevel::Warn => self.lang.text("[提示] ", "[WARN] "),
            LogLevel::Error => self.lang.text("[错误] ", "[ERR ] "),
        };
        let line = format!("  [{:>3}%] {prefix}{stage} — {msg}", event.percent);
        println!("{line}");
        if let Some(ref lock) = self.log_file {
            if let Ok(mut file) = lock.lock() {
                let _ = writeln!(file, "[{}] {line}", event.time);
            }
        }
    }
}

fn is_uninstall_invocation(cli: &CliArgs) -> bool {
    if cli.uninstall {
        return true;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) {
            return stem.eq_ignore_ascii_case("uninstall");
        }
    }
    false
}

fn resolve_payload_dir(cli_override: Option<&PathBuf>) -> PathBuf {
    if let Some(path) = cli_override {
        return path.clone();
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let sibling = exe_dir.join("payload");
            if sibling.is_dir() {
                return sibling;
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd_payload = cwd.join("payload");
        if cwd_payload.is_dir() {
            return cwd_payload;
        }
        return cwd;
    }
    PathBuf::from(".")
}

/// Expands leading `~/` and `$HOME` / `${HOME}` in CLI or interactive paths.
fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let home = std::env::var("HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });

    let mut expanded = if trimmed == "~" {
        home.clone().unwrap_or_else(|| trimmed.to_string())
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        match &home {
            Some(h) => format!("{}/{rest}", h.trim_end_matches(['/', '\\'])),
            None => trimmed.to_string(),
        }
    } else {
        trimmed.to_string()
    };

    if let Some(h) = &home {
        expanded = expanded.replace("${HOME}", h).replace("$HOME", h);
    }

    let candidate = PathBuf::from(&expanded);
    if candidate.is_absolute() {
        return candidate;
    }
    if let Ok(cwd) = std::env::current_dir() {
        return cwd.join(candidate);
    }
    candidate
}

fn parse_component_selection(
    raw: Option<&str>,
    available: &[ComponentSpec],
    previous: Option<&PreviousInstallInfo>,
    upgrade: bool,
) -> Vec<String> {
    let mut selected: HashSet<String> = available
        .iter()
        .filter(|c| c.required)
        .map(|c| c.id.clone())
        .collect();

    if let Some(arg) = raw {
        let trimmed = arg.trim();
        if trimmed.eq_ignore_ascii_case("all") {
            for comp in available {
                selected.insert(comp.id.clone());
            }
            return available
                .iter()
                .filter(|c| selected.contains(&c.id))
                .map(|c| c.id.clone())
                .collect();
        }
        if !trimmed.eq_ignore_ascii_case("none") && !trimmed.is_empty() {
            for part in trimmed.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if available.iter().any(|c| c.id == part) {
                    selected.insert(part.to_string());
                }
            }
        }
    } else if upgrade {
        if let Some(prev) = previous {
            for id in &prev.components {
                if available.iter().any(|c| c.id == *id) {
                    selected.insert(id.clone());
                }
            }
        } else {
            for comp in available.iter().filter(|c| c.default_selected) {
                selected.insert(comp.id.clone());
            }
        }
    } else {
        for comp in available.iter().filter(|c| c.default_selected) {
            selected.insert(comp.id.clone());
        }
    }

    available
        .iter()
        .filter(|c| selected.contains(&c.id))
        .map(|c| c.id.clone())
        .collect()
}

fn build_install_options(engine: &InstallerEngine, cli: &CliArgs) -> InstallOptions {
    let previous = engine.detect_previous_install();
    let available = engine.list_components();
    let is_upgrade = cli.upgrade || previous.is_some();

    let scope = cli
        .scope
        .map(InstallScope::from)
        .or_else(|| previous.as_ref().map(|p| p.scope))
        .unwrap_or(InstallScope::CurrentUser);

    let (default_install_dir, default_data_dir) = engine.default_paths(scope);

    let install_dir = cli
        .install_dir
        .as_ref()
        .map(|p| expand_user_path(&p.to_string_lossy()))
        .or_else(|| {
            if is_upgrade {
                previous.as_ref().map(|p| p.install_dir.clone())
            } else {
                None
            }
        })
        .unwrap_or(default_install_dir);

    let data_dir = cli
        .data_dir
        .as_ref()
        .map(|p| expand_user_path(&p.to_string_lossy()))
        .or_else(|| {
            if is_upgrade {
                previous.as_ref().and_then(|p| {
                    if is_legacy_resident_default_dir(&p.data_dir) {
                        None
                    } else {
                        Some(p.data_dir.clone())
                    }
                })
            } else {
                None
            }
        })
        .unwrap_or(default_data_dir);

    let selected_components = parse_component_selection(
        cli.components.as_deref(),
        &available,
        previous.as_ref(),
        is_upgrade,
    );

    let add_to_path = if cli.no_path {
        false
    } else if is_upgrade {
        previous.as_ref().map(|p| p.add_to_path).unwrap_or(true)
    } else {
        true
    };

    let desktop_shortcut = if cli.desktop_shortcut {
        true
    } else if is_upgrade {
        previous.as_ref().map(|p| p.desktop_shortcut).unwrap_or(false)
    } else {
        false
    };

    let auto_start = if cli.auto_start {
        true
    } else if is_upgrade {
        previous.as_ref().map(|p| p.auto_start).unwrap_or(false)
    } else {
        false
    };

    InstallOptions {
        install_dir,
        data_dir,
        scope,
        selected_components,
        desktop_shortcut,
        add_to_path,
        auto_start,
        upgrade: is_upgrade,
        silent: cli.silent,
        register_uninstaller: !cli.no_register_uninstaller,
    }
}

fn resolve_uninstall_dir(engine: &InstallerEngine, cli: &CliArgs) -> Option<PathBuf> {
    if let Some(ref dir) = cli.install_dir {
        let expanded = expand_user_path(&dir.to_string_lossy());
        if expanded.join("install-receipt.json").is_file() || expanded.is_dir() {
            return Some(expanded);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("install-receipt.json").is_file() {
                return Some(dir.to_path_buf());
            }
        }
    }
    if let Some(prev) = engine.detect_previous_install() {
        return Some(prev.install_dir);
    }
    if let Ok(env_dir) = std::env::var(&engine.branding.install_dir_env_var) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if path.join("install-receipt.json").is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn read_prompt_line(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    let stdin = io::stdin();
    let bytes = stdin.lock().read_line(&mut line)?;
    if bytes == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "stdin closed during interactive prompt",
        ));
    }
    Ok(line.trim().to_string())
}

fn parse_lang_switch(input: &str) -> Option<UiLang> {
    match input.trim().to_ascii_lowercase().as_str() {
        "en" | "english" => Some(UiLang::En),
        "zh" | "zh-cn" | "zh_cn" | "cn" | "chinese" | "中文" => Some(UiLang::Zh),
        _ => None,
    }
}

fn announce_lang_switch(lang: &mut UiLang, target: UiLang) {
    let changed = *lang != target;
    *lang = target;
    println!();
    if changed {
        println!(
            "  {}",
            lang.text(
                "[已切换为简体中文 — 任意步骤输入 en 可切回 English]",
                "[Switched to English — type 'zh' at any prompt for 简体中文]"
            )
        );
    } else {
        println!(
            "  {}",
            lang.text(
                "[当前已是简体中文 — 输入 en 可切换为 English]",
                "[Already in English — type 'zh' to switch to 简体中文]"
            )
        );
    }
}

fn prompt_yes_no_with_redraw(
    lang: &mut UiLang,
    default_yes: bool,
    mut on_redraw: impl FnMut(UiLang),
    mut make_prompt: impl FnMut(UiLang) -> String,
) -> io::Result<bool> {
    loop {
        let prompt = make_prompt(*lang);
        let answer = read_prompt_line(&prompt)?;
        if answer.is_empty() {
            return Ok(default_yes);
        }
        if let Some(new_lang) = parse_lang_switch(&answer) {
            announce_lang_switch(lang, new_lang);
            on_redraw(*lang);
            continue;
        }
        match answer.to_ascii_lowercase().as_str() {
            "y" | "yes" | "是" => return Ok(true),
            "n" | "no" | "否" => return Ok(false),
            _ => println!(
                "{}",
                lang.text(
                    "请输入 y 或 n（直接回车采用默认值；输入 en / zh 切换语言）。",
                    "Please enter y or n (press Enter for default, or type 'zh' / 'en' to switch language)."
                )
            ),
        }
    }
}

fn print_banner(engine: &InstallerEngine, lang: UiLang) {
    let build = lang.text(&engine.branding.build_label_zh, &engine.branding.build_label_en);
    let tagline = lang.text(&engine.branding.tagline_zh, &engine.branding.tagline_en);
    println!("============================================================");
    println!(
        "  {} {}  ({})",
        engine.branding.app_name,
        lang.text("安装向导", "Installer"),
        build
    );
    if let Some(ref profile) = engine.profile {
        if profile.profile_id != "external" {
            println!(
                "  {}: {} ({})",
                lang.text("环境配置", "Profile"),
                profile.profile_id,
                lang.text(&profile.display_name_zh, &profile.display_name_en)
            );
        }
    }
    println!("  {tagline}");
    println!(
        "  {}",
        lang.text(
            "提示：直接按回车 (Enter) 采用默认推荐项；任意步骤输入 en 可切换 English（Ctrl+C 取消）。",
            "Tip: Press Enter for recommended defaults; type 'zh' at any prompt for 简体中文 (Ctrl+C to cancel)."
        )
    );
    println!("============================================================");
}

fn print_step1_section(
    env_items: &[EnvCheckItem],
    prev: Option<&PreviousInstallInfo>,
    lang: UiLang,
) {
    println!();
    println!(
        "[1/4] {}",
        lang.text("系统环境检查", "Environment Pre-flight Check")
    );
    for item in env_items {
        let tag = match item.status {
            EnvCheckStatus::Pass => lang.text("[通过]", "[OK]  "),
            EnvCheckStatus::Warn => lang.text("[提示]", "[WARN]"),
            EnvCheckStatus::Fail => lang.text("[失败]", "[FAIL]"),
        };
        let label = lang.text(&item.label_zh, &item.label_en);
        let detail = lang.text(&item.detail_zh, &item.detail_en);
        println!("  {tag} {label}: {detail}");
    }
    if let Some(prev) = prev {
        println!();
        println!(
            "  {}",
            if lang == UiLang::Zh {
                format!(
                    "检测到本机已安装版本：v{}（目录：{}，升级将保留已有配置）",
                    prev.version,
                    prev.install_dir.display()
                )
            } else {
                format!(
                    "Existing installation detected: v{} ({})",
                    prev.version,
                    prev.install_dir.display()
                )
            }
        );
    }
}

fn print_step2_header(lang: UiLang) {
    println!();
    println!(
        "[2/4] {}",
        lang.text("安装范围与环境集成", "Installation Scope & Integration")
    );
}

fn print_step2_scope_menu(engine: &InstallerEngine, lang: UiLang) {
    print_step2_header(lang);
    let (user_dir, _) = engine.default_paths(InstallScope::CurrentUser);
    let (all_dir, _) = engine.default_paths(InstallScope::AllUsers);
    let elevated = is_elevated();
    if lang == UiLang::Zh {
        println!(
            "  1) 仅为当前用户安装 [推荐]（无需 sudo，安装至 {}）",
            user_dir.display()
        );
        println!(
            "  2) 为所有用户安装（系统级，安装至 {}{}）",
            all_dir.display(),
            if elevated { "" } else { "，需 root/sudo 权限" }
        );
    } else {
        println!(
            "  1) Current user only [recommended] ({})",
            user_dir.display()
        );
        println!(
            "  2) All users / system-wide ({}){}",
            all_dir.display(),
            if elevated { "" } else { " [requires root/sudo]" }
        );
    }
}

fn print_step3_header(lang: UiLang) {
    println!();
    println!(
        "[3/4] {}",
        lang.text("安装路径与配置目录", "Install & Configuration Directories")
    );
}

fn print_step4_summary(
    base_options: &InstallOptions,
    components: &[ComponentSpec],
    show_header: bool,
    lang: UiLang,
) {
    if show_header {
        println!();
        println!(
            "[4/4] {}",
            lang.text("确认安装配置", "Confirm Installation Summary")
        );
    }
    let component_labels: Vec<&str> = base_options
        .selected_components
        .iter()
        .map(|id| {
            components
                .iter()
                .find(|c| &c.id == id)
                .map(|c| lang.text(&c.name_zh, &c.name_en))
                .unwrap_or(id.as_str())
        })
        .collect();
    let mode_text = match (base_options.scope, base_options.upgrade, lang) {
        (InstallScope::CurrentUser, true, UiLang::Zh) => "当前用户安装（覆盖升级）",
        (InstallScope::CurrentUser, false, UiLang::Zh) => "当前用户安装",
        (InstallScope::AllUsers, true, UiLang::Zh) => "所有用户 / 系统级安装（覆盖升级）",
        (InstallScope::AllUsers, false, UiLang::Zh) => "所有用户 / 系统级安装",
        (InstallScope::CurrentUser, true, UiLang::En) => "Current user (upgrade)",
        (InstallScope::CurrentUser, false, UiLang::En) => "Current user",
        (InstallScope::AllUsers, true, UiLang::En) => "All users / system-wide (upgrade)",
        (InstallScope::AllUsers, false, UiLang::En) => "All users / system-wide",
    };
    let path_text = if base_options.add_to_path {
        lang.text(
            "自动配置（任意终端可直接运行 codeagent）",
            "Auto-configured (run 'codeagent' from any shell)",
        )
    } else {
        lang.text(
            "跳过自动配置（安装后需手动加载 env.sh）",
            "Skipped (source env.sh manually to use)",
        )
    };

    println!();
    println!("  {}: {}", lang.text("安装方式", "Install Mode"), mode_text);
    println!(
        "  {}: {}",
        lang.text("程序目录", "Install Dir "),
        base_options.install_dir.display()
    );
    println!(
        "  {}: {}",
        lang.text("配置目录", "Config Dir  "),
        base_options.data_dir.display()
    );
    println!(
        "  {}: {}",
        lang.text("安装内容", "Components  "),
        component_labels.join(lang.text("、", ", "))
    );
    println!("  {}: {}", lang.text("环境配置", "PATH Setup  "), path_text);
}

fn run_interactive_wizard(
    engine: &InstallerEngine,
    cli: &CliArgs,
    lang: &mut UiLang,
) -> Result<Option<InstallOptions>, String> {
    print_banner(engine, *lang);

    // Step 1: Environment check & previous install detection
    let mut base_options = build_install_options(engine, cli);
    let env_items = engine.run_env_checks(&base_options.install_dir);
    let prev = engine.detect_previous_install();
    print_step1_section(&env_items, prev.as_ref(), *lang);

    let blocking_failures: Vec<String> = env_items
        .iter()
        .filter(|item| item.required && item.status == EnvCheckStatus::Fail)
        .map(|item| lang.text(&item.label_zh, &item.label_en).to_string())
        .collect();
    if !blocking_failures.is_empty() {
        return Err(format!(
            "{}: {}",
            lang.text("必需环境检查未通过", "Required environment check failed"),
            blocking_failures.join(", ")
        ));
    }

    if prev.is_some() {
        if cli.upgrade {
            base_options.upgrade = true;
        } else {
            base_options.upgrade = prompt_yes_no_with_redraw(
                lang,
                true,
                |l| {
                    print_banner(engine, l);
                    print_step1_section(&env_items, prev.as_ref(), l);
                },
                |l| {
                    l.text(
                        "是否直接覆盖升级现有安装？[Y/n] (默认 Y，直接回车升级): ",
                        "Upgrade the existing installation in place? [Y/n] (default Y): ",
                    )
                    .to_string()
                },
            )
            .map_err(|e| e.to_string())?;
        }
    }

    // Step 2: Scope & integration options
    if cli.scope.is_none() {
        print_step2_scope_menu(engine, *lang);
        let default_choice = if base_options.scope == InstallScope::AllUsers {
            "2"
        } else {
            "1"
        };
        loop {
            let prompt = if default_choice == "2" {
                lang.text("请选择安装范围 [1/2] (默认 2): ", "Select scope [1/2] (default 2): ")
            } else {
                lang.text("请选择安装范围 [1/2] (默认 1): ", "Select scope [1/2] (default 1): ")
            };
            let ans = read_prompt_line(prompt).map_err(|e| e.to_string())?;
            if let Some(new_lang) = parse_lang_switch(&ans) {
                announce_lang_switch(lang, new_lang);
                if prev.is_none() || cli.upgrade {
                    print_banner(engine, *lang);
                    print_step1_section(&env_items, prev.as_ref(), *lang);
                }
                print_step2_scope_menu(engine, *lang);
                continue;
            }
            let chosen = if ans.is_empty() { default_choice } else { ans.as_str() };
            match chosen {
                "1" => {
                    if base_options.scope != InstallScope::CurrentUser {
                        base_options.scope = InstallScope::CurrentUser;
                        if cli.install_dir.is_none() {
                            base_options.install_dir = engine.default_paths(InstallScope::CurrentUser).0;
                        }
                    }
                    break;
                }
                "2" => {
                    if base_options.scope != InstallScope::AllUsers {
                        base_options.scope = InstallScope::AllUsers;
                        if cli.install_dir.is_none() {
                            base_options.install_dir = engine.default_paths(InstallScope::AllUsers).0;
                        }
                    }
                    break;
                }
                _ => println!("{}", lang.text("请输入 1 或 2。", "Please enter 1 or 2.")),
            }
        }
    } else if !cli.no_path || (!cfg!(windows) && !cli.desktop_shortcut) {
        print_step2_header(*lang);
    }

    if !cli.no_path {
        base_options.add_to_path = prompt_yes_no_with_redraw(
            lang,
            base_options.add_to_path,
            |l| print_step2_header(l),
            |l| {
                l.text(
                    "是否自动配置 PATH 与终端环境变量？（开启后可在任意目录直接输入 codeagent 启动）[Y/n] (默认 Y): ",
                    "Configure PATH and shell environment activation automatically? [Y/n] (default Y): ",
                )
                .to_string()
            },
        )
        .map_err(|e| e.to_string())?;
    }

    if !cfg!(windows) && !cli.desktop_shortcut {
        base_options.desktop_shortcut = prompt_yes_no_with_redraw(
            lang,
            base_options.desktop_shortcut,
            |l| print_step2_header(l),
            |l| {
                l.text(
                    "是否创建 Linux 桌面应用图标 (.desktop)？（纯命令行 / WSL / 服务器环境无需开启）[y/N] (默认 N): ",
                    "Create application menu entry (.desktop)? [y/N] (default N): ",
                )
                .to_string()
            },
        )
        .map_err(|e| e.to_string())?;
    }

    // Step 3: Directories
    print_step3_header(*lang);
    if cli.install_dir.is_none() {
        loop {
            if *lang == UiLang::Zh {
                println!(
                    "  程序安装目录: {}  （存放 codeagent 程序与卸载脚本）",
                    base_options.install_dir.display()
                );
            } else {
                println!("  Install directory: {}", base_options.install_dir.display());
            }
            let ans = read_prompt_line(lang.text(
                "直接按回车使用当前目录，或输入自定义路径: ",
                "Press Enter to accept, or enter a custom install directory: ",
            ))
            .map_err(|e| e.to_string())?;
            if let Some(new_lang) = parse_lang_switch(&ans) {
                announce_lang_switch(lang, new_lang);
                print_step3_header(*lang);
                continue;
            }
            if !ans.is_empty() {
                base_options.install_dir = expand_user_path(&ans);
            }
            let disk = engine.inspect_disk_space(&base_options.install_dir);
            if !disk.valid {
                println!(
                    "  [{}] {}",
                    lang.text("错误", "ERR"),
                    lang.text(
                        disk.error_zh.as_deref().unwrap_or("无效安装目录"),
                        disk.error_en.as_deref().unwrap_or("Invalid install directory"),
                    )
                );
                continue;
            }
            if disk.requires_elevation && !is_elevated() {
                println!(
                    "  [{}] {}",
                    lang.text("错误", "ERR"),
                    lang.text(
                        "目标目录需要管理员/root 权限（请使用 sudo 运行或更换至用户目录）",
                        "Target directory requires root/sudo privileges; re-run with sudo or pick a user-writable directory",
                    )
                );
                continue;
            }
            println!(
                "  {} {} ({:.1} GB {})",
                lang.text("[通过]", "[OK]"),
                disk.path,
                disk.free_gb,
                lang.text("可用空间", "free")
            );
            break;
        }
    }

    if cli.data_dir.is_none() {
        loop {
            if *lang == UiLang::Zh {
                println!(
                    "  用户配置目录: {}  （存放模型配置、MCP 服务与会话数据）",
                    base_options.data_dir.display()
                );
            } else {
                println!("  Config directory: {}", base_options.data_dir.display());
            }
            let ans = read_prompt_line(lang.text(
                "直接按回车使用默认配置目录，或输入自定义路径: ",
                "Press Enter to accept default config directory, or enter a custom path: ",
            ))
            .map_err(|e| e.to_string())?;
            if let Some(new_lang) = parse_lang_switch(&ans) {
                announce_lang_switch(lang, new_lang);
                print_step3_header(*lang);
                continue;
            }
            if !ans.is_empty() {
                base_options.data_dir = expand_user_path(&ans);
            }
            if let Err((err_zh, err_en)) = validate_config_dir(&base_options.data_dir) {
                println!("  [{}] {}", lang.text("错误", "ERR"), lang.text(&err_zh, &err_en));
                continue;
            }
            break;
        }
    }

    // Step 4: Optional components & summary
    let components = engine.list_components();
    let optional: Vec<&ComponentSpec> = components.iter().filter(|c| !c.required).collect();
    let show_summary_header = optional.is_empty() || cli.components.is_some();
    if !optional.is_empty() && cli.components.is_none() {
        loop {
            println!();
            println!(
                "[4/4] {}",
                lang.text("可选扩展组件", "Optional Components")
            );
            for comp in &optional {
                let checked = if base_options.selected_components.contains(&comp.id) {
                    "x"
                } else {
                    " "
                };
                println!(
                    "  [{checked}] {} ({:.1} MB) - {}",
                    comp.id,
                    comp.size_mb,
                    lang.text(&comp.name_zh, &comp.name_en)
                );
            }
            let ans = read_prompt_line(lang.text(
                "按回车使用当前勾选，或输入逗号分隔组件 ID（输入 none 跳过全部可选组件 / all 全选）: ",
                "Press Enter for current selection, or enter comma-separated IDs (or 'none' / 'all'): ",
            ))
            .map_err(|e| e.to_string())?;
            if !ans.is_empty() && !optional.iter().any(|c| c.id.eq_ignore_ascii_case(ans.trim())) {
                if let Some(new_lang) = parse_lang_switch(&ans) {
                    announce_lang_switch(lang, new_lang);
                    continue;
                }
            }
            if !ans.is_empty() {
                base_options.selected_components =
                    parse_component_selection(Some(&ans), &components, None, false);
            }
            break;
        }
    }

    print_step4_summary(&base_options, &components, show_summary_header, *lang);
    let proceed = prompt_yes_no_with_redraw(
        lang,
        true,
        |l| print_step4_summary(&base_options, &components, true, l),
        |l| {
            l.text(
                "确认无误并开始安装？[Y/n] (默认 Y，直接回车开始): ",
                "Proceed with installation? [Y/n] (default Y): ",
            )
            .to_string()
        },
    )
    .map_err(|e| e.to_string())?;
    if !proceed {
        return Ok(None);
    }
    Ok(Some(base_options))
}

fn write_env_path_marker(
    marker_path: &Path,
    install_dir: &Path,
    lang: UiLang,
) -> std::io::Result<()> {
    if let Some(parent) = marker_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let target = if cfg!(windows) {
        install_dir.join("bin")
    } else {
        let env_sh = install_dir.join("env.sh");
        if env_sh.is_file() {
            env_sh
        } else {
            install_dir.to_path_buf()
        }
    };
    let lang_code = match lang {
        UiLang::Zh => "zh\n",
        UiLang::En => "en\n",
    };
    let _ = std::fs::write(format!("{}.lang", marker_path.display()), lang_code);
    std::fs::write(marker_path, format!("{}\n", target.display()))
}

fn print_completion_activation(
    receipt: &InstalledReceipt,
    lang: UiLang,
    has_env_marker: bool,
) {
    let auto_sourced = std::env::var("CODEAGENT_BOOTSTRAP_SOURCED")
        .ok()
        .as_deref()
        == Some("1")
        && has_env_marker;
    println!();
    println!("============================================================");
    println!(
        "  {} v{} {}",
        receipt.product_id,
        receipt.version,
        lang.text("安装成功！", "installation complete!")
    );
    println!(
        "  {}: {}",
        lang.text("程序目录", "Install Path"),
        receipt.install_dir.display()
    );
    println!(
        "  {}: {}",
        lang.text("配置目录", "Config Path "),
        receipt.data_dir.display()
    );
    if !cfg!(windows) {
        let env_sh = receipt.install_dir.join("env.sh");
        let env_fish = receipt.install_dir.join("env.fish");
        println!();
        if auto_sourced {
            println!("  {}", lang.text("下一步操作：", "Next steps:"));
            if lang == UiLang::Zh {
                println!("    1. 启动助手: 直接输入 codeagent 启动交互界面（或 codeagent --help 查看命令）");
                println!("    2. 环境状态: 当前终端与后续新开终端均已自动配好环境变量，无需重开窗口");
                println!("    3. 如需卸载: 执行 {}/uninstall", receipt.install_dir.display());
            } else {
                println!("    1. Launch now: Run 'codeagent' (or 'codeagent --help' for CLI options)");
                println!("    2. Shell env : Active in this terminal and configured for future terminals");
                println!("    3. Uninstall : Run {}/uninstall", receipt.install_dir.display());
            }
        } else if lang == UiLang::Zh {
            println!("  下一步操作：");
            println!("    1. 在当前终端立即生效，请执行：");
            println!("         . \"{}\"", env_sh.display());
            if env_fish.is_file() {
                println!("       （Fish shell 请执行：source \"{}\"）", env_fish.display());
            }
            println!("       或者直接新开一个终端窗口（后续终端会自动加载环境变量）");
            println!("    2. 启动助手: 输入 codeagent 启动交互界面（或 codeagent --help 查看命令）");
            println!("    3. 如需卸载: 执行 {}/uninstall", receipt.install_dir.display());
        } else {
            println!("  To activate CodeAgent in your current shell immediately, run:");
            println!("    . \"{}\"", env_sh.display());
            if env_fish.is_file() {
                println!("    # Fish shell: source \"{}\"", env_fish.display());
            }
            println!(
                "  Then run 'codeagent' to start (uninstall: {}/uninstall).",
                receipt.install_dir.display()
            );
        }
    }
    println!("============================================================");
}

fn maybe_activate_interactive_shell(receipt: &InstalledReceipt, lang: UiLang) {
    if cfg!(windows) {
        return;
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        eprintln!(
            "[WARN] {}",
            lang.text(
                "当前不是交互式终端，跳过启动新 Shell。",
                "Not an interactive TTY; skipping --activate-shell."
            )
        );
        return;
    }
    let env_sh = receipt.install_dir.join("env.sh");
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string());
    let quoted_env = env_sh.display().to_string().replace('\'', "'\"'\"'");
    let cmd = format!(". '{quoted_env}'; exec '{shell}' -i", shell = shell.replace('\'', "'\"'\"'"));
    let _ = Command::new("/bin/sh").arg("-c").arg(cmd).status();
}

fn print_uninstall_summary(
    engine: &InstallerEngine,
    install_dir: &Path,
    receipt: Option<&InstalledReceipt>,
    lang: UiLang,
) {
    print_banner(engine, lang);
    println!(
        "  {}: {}",
        lang.text("卸载目标", "Uninstall target"),
        install_dir.display()
    );
    if let Some(rec) = receipt {
        println!(
            "  {}: {}",
            lang.text("配置目录", "Config dir      "),
            rec.data_dir.display()
        );
    }
}

fn run_uninstall(
    engine: &InstallerEngine,
    cli: &CliArgs,
    lang: &mut UiLang,
    effective_silent: bool,
) -> ExitCode {
    let Some(install_dir) = resolve_uninstall_dir(engine, cli) else {
        eprintln!(
            "[ERROR] {}",
            lang.text(
                "未找到已安装的 CodeAgent 目录，请通过 --install-dir 指定。",
                "Could not locate an installed CodeAgent directory; pass --install-dir."
            )
        );
        return ExitCode::from(1);
    };

    let receipt = engine.read_installed_receipt(&install_dir);
    let mut purge_data = cli.purge_data;

    if !effective_silent {
        print_uninstall_summary(engine, &install_dir, receipt.as_ref(), *lang);
        match prompt_yes_no_with_redraw(
            lang,
            false,
            |l| print_uninstall_summary(engine, &install_dir, receipt.as_ref(), l),
            |l| {
                l.text(
                    "确认卸载 CodeAgent？[y/N] (默认 N): ",
                    "Confirm uninstall? [y/N] (default N): ",
                )
                .to_string()
            },
        ) {
            Ok(true) => {}
            _ => {
                println!("{}", lang.text("已取消卸载。", "Uninstall cancelled."));
                return ExitCode::SUCCESS;
            }
        }
        if !purge_data {
            if let Some(ref rec) = receipt {
                let data_display = rec.data_dir.display().to_string();
                purge_data = prompt_yes_no_with_redraw(
                    lang,
                    false,
                    |l| print_uninstall_summary(engine, &install_dir, receipt.as_ref(), l),
                    |l| {
                        format!(
                            "{} ({data_display}) [y/N]: ",
                            l.text("是否同时删除配置目录", "Also delete user configuration directory")
                        )
                    },
                )
                .unwrap_or(false);
            }
        }
    }

    let sink = ConsoleProgressSink::new(*lang, cli.log_file.as_deref());
    match engine.execute_uninstall_with_progress(&install_dir, purge_data, &sink) {
        Ok(()) => {
            println!("{}", lang.text("卸载完成。", "Uninstall completed."));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("[ERROR] {err}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_target(false)
        .try_init();

    let cli = CliArgs::parse();
    let mut lang = cli.lang.unwrap_or_else(UiLang::detect);
    let payload_dir = resolve_payload_dir(cli.payload_dir.as_ref());

    let engine = match InstallerEngine::with_defaults(payload_dir) {
        Ok(engine) => engine,
        Err(err) => {
            eprintln!("[ERROR] failed to initialize installer engine: {err}");
            return ExitCode::from(1);
        }
    };

    let effective_silent = cli.silent || !io::stdin().is_terminal();

    if is_uninstall_invocation(&cli) {
        return run_uninstall(&engine, &cli, &mut lang, effective_silent);
    }

    let options = if effective_silent {
        let mut opts = build_install_options(&engine, &cli);
        opts.silent = true;
        opts
    } else {
        match run_interactive_wizard(&engine, &cli, &mut lang) {
            Ok(Some(opts)) => opts,
            Ok(None) => {
                println!("{}", lang.text("安装已取消。", "Installation cancelled."));
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("[ERROR] {err}");
                return ExitCode::from(1);
            }
        }
    };

    // Enforce required pre-flight environment checks in silent mode too.
    let checks = engine.run_env_checks(&options.install_dir);
    let failed: Vec<String> = checks
        .iter()
        .filter(|c| c.required && c.status == EnvCheckStatus::Fail)
        .map(|c| format!("{}: {}", lang.text(&c.label_zh, &c.label_en), lang.text(&c.detail_zh, &c.detail_en)))
        .collect();
    if !failed.is_empty() {
        eprintln!(
            "[ERROR] {}: {}",
            lang.text("环境检查未通过", "Environment check failed"),
            failed.join("; ")
        );
        return ExitCode::from(1);
    }

    let disk = engine.inspect_disk_space(&options.install_dir);
    if !disk.valid {
        eprintln!(
            "[ERROR] {}",
            lang.text(
                disk.error_zh.as_deref().unwrap_or("无效安装目录"),
                disk.error_en.as_deref().unwrap_or("Invalid install directory")
            )
        );
        return ExitCode::from(1);
    }
    if disk.requires_elevation && !is_elevated() {
        eprintln!(
            "[ERROR] {}",
            lang.text(
                "目标安装目录需要管理员/root 权限（请使用 sudo 运行或指定用户可写目录）",
                "Target install directory requires root/sudo privileges; run with sudo or pass --install-dir"
            )
        );
        return ExitCode::from(1);
    }

    println!();
    println!(
        "{}",
        lang.text("正在开始安装，请稍候...", "Installing CodeAgent, please wait...")
    );
    let sink = ConsoleProgressSink::new(lang, cli.log_file.as_deref());
    match engine.execute_install(&options, &sink) {
        Ok(receipt) => {
            if let Some(ref marker) = cli.write_env_path_to {
                if let Err(err) = write_env_path_marker(marker, &receipt.install_dir, lang) {
                    eprintln!("[WARN] failed to write --write-env-path-to marker: {err}");
                }
            }
            print_completion_activation(&receipt, lang, cli.write_env_path_to.is_some());
            if cli.activate_shell {
                maybe_activate_interactive_shell(&receipt, lang);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("[ERROR] {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/cli.rs"]
mod tests;
