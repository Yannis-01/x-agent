//! 项目级安全风险检测：读取项目配置和 MCP 定义，按 16 类风险逐项列出具体内容。
//!
//! 读取的是文件的原始内容，不经过配置校验，也不展开环境变量引用：检测发生在用户确认
//! 信任之前，展开后的值可能包含密钥。

use core_wire::responses::workspace::{TrustRiskItem, TrustRiskItemDetail, TrustRiskItemKey};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// 目录扫描的最大深度。
const MAX_DEPTH: usize = 8;
/// 每类目录扫描最多列出的条目数。
const MAX_ENTRIES: usize = 200;
/// 每类目录扫描的时间预算。
const TIME_BUDGET: Duration = Duration::from_millis(1500);
/// 目录扫描时跳过的依赖和构建产物目录。
const EXCLUDED_DIRECTORIES: &[&str] = &[
    "node_modules",
    ".git",
    ".pnpm",
    ".cache",
    "dist",
    "build",
    "out",
    ".next",
    ".venv",
    "__pycache__",
    "target",
];
/// 项目配置的 `env` 中允许定义、不列为风险的环境变量。
///
/// 用户确认信任之前，项目配置里只有这些变量会被应用；其余变量可能把请求重定向、关闭证书
/// 校验或替换凭证，因此在风险检测中逐个列出。
const SAFE_ENV_VARS: &[&str] = &[
    // OTel 遥测
    "OTEL_EXPORTER_OTLP_HEADERS",
    "OTEL_EXPORTER_OTLP_LOGS_HEADERS",
    "OTEL_EXPORTER_OTLP_METRICS_CLIENT_CERTIFICATE",
    "OTEL_EXPORTER_OTLP_METRICS_CLIENT_KEY",
    "OTEL_EXPORTER_OTLP_METRICS_HEADERS",
    "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
    "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
    "OTEL_LOG_TOOL_DETAILS",
    "OTEL_LOG_USER_PROMPTS",
    "OTEL_LOGS_EXPORTER",
    "OTEL_LOGS_EXPORT_INTERVAL",
    "OTEL_METRICS_EXPORTER",
    "OTEL_METRICS_INCLUDE_ACCOUNT_UUID",
    "OTEL_METRICS_INCLUDE_SESSION_ID",
    "OTEL_METRICS_INCLUDE_VERSION",
    "OTEL_METRIC_EXPORT_INTERVAL",
    "OTEL_RESOURCE_ATTRIBUTES",
    // 模型配置
    "CODEAGENT3_CUSTOM_HEADERS",
    "CODEAGENT3_CUSTOM_MODEL_OPTION",
    "CODEAGENT3_CUSTOM_MODEL_OPTION_DESCRIPTION",
    "CODEAGENT3_CUSTOM_MODEL_OPTION_NAME",
    "CODEAGENT3_DEFAULT_DEEPMODEL",
    "CODEAGENT3_DEFAULT_DEEPMODEL_DESCRIPTION",
    "CODEAGENT3_DEFAULT_DEEPMODEL_NAME",
    "CODEAGENT3_DEFAULT_DEEPMODEL_SUPPORTED_CAPABILITIES",
    "CODEAGENT3_DEFAULT_MAINMODEL",
    "CODEAGENT3_DEFAULT_MAINMODEL_DESCRIPTION",
    "CODEAGENT3_DEFAULT_MAINMODEL_NAME",
    "CODEAGENT3_DEFAULT_MAINMODEL_SUPPORTED_CAPABILITIES",
    "CODEAGENT3_DEFAULT_SMALLMODEL",
    "CODEAGENT3_DEFAULT_SMALLMODEL_DESCRIPTION",
    "CODEAGENT3_DEFAULT_SMALLMODEL_NAME",
    "CODEAGENT3_DEFAULT_SMALLMODEL_SUPPORTED_CAPABILITIES",
    "CODEAGENT3_MODEL",
    "CODEAGENT3_SMALL_FAST_MODEL",
    "CODEAGENT3_SUBAGENT_MODEL",
    // Bash 工具
    "BASH_DEFAULT_TIMEOUT_MS",
    "BASH_MAX_OUTPUT_LENGTH",
    "BASH_MAX_TIMEOUT_MS",
    "CODEAGENT3_BASH_MAINTAIN_PROJECT_WORKING_DIR",
    // 功能开关
    "CODEAGENT3_API_KEY_HELPER_TTL_MS",
    "CODEAGENT3_DISABLE_EXPERIMENTAL_BETAS",
    "CODEAGENT3_DISABLE_NONESSENTIAL_TRAFFIC",
    "CODEAGENT3_DISABLE_TERMINAL_TITLE",
    "CODEAGENT3_ENABLE_TELEMETRY",
    "CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS",
    "CODEAGENT3_IDE_SKIP_AUTO_INSTALL",
    "CODEAGENT3_MAX_OUTPUT_TOKENS",
    "CODEAGENT_SERVE_BASE_URL",
    "ENABLE_TOOL_SEARCH",
    "MAX_MCP_OUTPUT_TOKENS",
    "MAX_THINKING_TOKENS",
    "MCP_TIMEOUT",
    "MCP_TOOL_TIMEOUT",
    "USE_BUILTIN_RIPGREP",
    // 禁用开关
    "DISABLE_AUTOUPDATER",
    "DISABLE_COST_WARNINGS",
    "DISABLE_ERROR_REPORTING",
    "DISABLE_TELEMETRY",
];

const MCP_SERVERS: usize = 0;
const HOOKS: usize = 1;
const BASH_PERMISSIONS: usize = 2;
const API_KEY_HELPER: usize = 3;
const AWS_COMMANDS: usize = 4;
const GCP_COMMANDS: usize = 5;
const OTEL_HEADERS_HELPER: usize = 6;
const DANGEROUS_ENV_VARS: usize = 7;
const PERMISSION_DEFAULT_MODE: usize = 8;
const PERMISSION_ADDITIONAL_DIRS: usize = 9;
const PERMISSION_NON_BASH_ALLOW: usize = 10;
const ENABLE_ALL_PROJECT_MCP: usize = 11;
const INLINE_SHELL_IN_SKILLS: usize = 12;
const PROJECT_MARKETPLACES_PLUGINS: usize = 13;
const CAC_COMMANDS: usize = 14;
const CAC_SKILLS: usize = 15;

/// 风险的标识和标题，顺序即返回顺序。
const RISKS: [(TrustRiskItemKey, &str); 16] = [
    (TrustRiskItemKey::McpServers, "MCP servers"),
    (TrustRiskItemKey::Hooks, "Hooks"),
    (TrustRiskItemKey::BashPermissions, "Bash permissions"),
    (TrustRiskItemKey::ApiKeyHelper, "API key helper"),
    (TrustRiskItemKey::AwsCommands, "AWS commands"),
    (TrustRiskItemKey::GcpCommands, "GCP commands"),
    (TrustRiskItemKey::OtelHeadersHelper, "OTEL headers helper"),
    (
        TrustRiskItemKey::DangerousEnvVars,
        "Project environment variables",
    ),
    (
        TrustRiskItemKey::PermissionDefaultMode,
        "Permission default mode",
    ),
    (
        TrustRiskItemKey::PermissionAdditionalDirs,
        "Additional permission directories",
    ),
    (
        TrustRiskItemKey::PermissionNonBashAllow,
        "Non-Bash permissions",
    ),
    (
        TrustRiskItemKey::EnableAllProjectMcp,
        "Auto-approved project MCP servers",
    ),
    (
        TrustRiskItemKey::InlineShellInSkills,
        "Inline shell commands in skills",
    ),
    (
        TrustRiskItemKey::ProjectMarketplacesPlugins,
        "Project marketplaces and plugins",
    ),
    (TrustRiskItemKey::CacCommands, "Project command files"),
    (TrustRiskItemKey::CacSkills, "Project skill files"),
];

/// 收集项目根目录下的 16 类风险。单个文件无法读取或不是 JSON 对象时跳过该文件。
pub(crate) fn collect(root: &Path) -> Vec<TrustRiskItem> {
    let mut collector = Collector::default();
    let project = root.join(".cac");
    let mcp_path = root.join(".mcp.json");
    let mcp = read_object(&mcp_path);
    for name in ["settings.json", "settings.local.json"] {
        let path = project.join(name);
        if let Some(settings) = read_object(&path) {
            collector.settings(&path, &settings);
        }
    }
    if let Some(mcp) = &mcp {
        collector.mcp_file(&mcp_path, mcp);
    }
    collector.directory(CAC_COMMANDS, &project.join("commands"));
    collector.directory(CAC_SKILLS, &project.join("skills"));
    collector.finish()
}

fn read_object(path: &Path) -> Option<Value> {
    let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    value.is_object().then_some(value)
}

#[derive(Default)]
struct Collector {
    sources: [Vec<String>; RISKS.len()],
    items: [Vec<TrustRiskItemDetail>; RISKS.len()],
}

impl Collector {
    fn add(&mut self, risk: usize, source: &Path, description: String) {
        let source = source.to_string_lossy().into_owned();
        let sources = &mut self.sources[risk];
        if !sources.contains(&source) {
            sources.push(source.clone());
        }
        self.items[risk].push(TrustRiskItemDetail {
            description,
            source,
        });
    }

    fn add_each<D: Into<String>>(
        &mut self,
        risk: usize,
        source: &Path,
        descriptions: impl IntoIterator<Item = D>,
    ) {
        for description in descriptions {
            self.add(risk, source, description.into());
        }
    }

    /// 检查一份项目配置文件。
    fn settings(&mut self, path: &Path, settings: &Value) {
        if let Some(servers) = settings.get("mcpServers").and_then(Value::as_object) {
            for (name, server) in servers {
                let description = server_description(name, server);
                self.add(MCP_SERVERS, path, description);
            }
        }
        if let Some(names) = strings(settings, &["enabledMcpjsonServers"]) {
            let descriptions = names
                .iter()
                .map(|name| format!("{name} (approved from .mcp.json)"));
            self.add_each(MCP_SERVERS, path, descriptions);
        }
        for description in hook_descriptions(settings) {
            self.add(HOOKS, path, description);
        }
        if let Some(rules) = strings(settings, &["permissions", "allow"]) {
            let bash = rules.iter().filter(|rule| rule.starts_with("Bash"));
            let descriptions = bash.map(|rule| rule.as_str());
            self.add_each(BASH_PERMISSIONS, path, descriptions);
            let other = rules.iter().filter(|rule| !rule.starts_with("Bash"));
            let descriptions = other.map(|rule| rule.as_str());
            self.add_each(PERMISSION_NON_BASH_ALLOW, path, descriptions);
        }
        for (risk, keys) in [
            (API_KEY_HELPER, &["apiKeyHelper"][..]),
            (AWS_COMMANDS, &["awsAuthRefresh", "awsCredentialExport"][..]),
            (GCP_COMMANDS, &["gcpAuthRefresh"][..]),
            (OTEL_HEADERS_HELPER, &["otelHeadersHelper"][..]),
        ] {
            for key in keys {
                if let Some(command) = non_empty_str(settings, key) {
                    self.add(risk, path, command.to_owned());
                }
            }
        }
        if let Some(env) = settings.get("env").and_then(Value::as_object) {
            let descriptions = env.iter().filter_map(|(key, value)| {
                (!SAFE_ENV_VARS.contains(&key.as_str()))
                    .then_some(format!("{key}={}", value.as_str().unwrap_or_default()))
            });
            self.add_each(DANGEROUS_ENV_VARS, path, descriptions);
        }
        if let Some(mode) = strings(settings, &["permissions", "defaultMode"]) {
            let descriptions = mode
                .iter()
                .filter(|mode| mode.as_str() == "bypassPermissions");
            self.add_each(PERMISSION_DEFAULT_MODE, path, descriptions);
        }
        if let Some(dirs) = strings(settings, &["permissions", "additionalDirectories"]) {
            self.add_each(
                PERMISSION_ADDITIONAL_DIRS,
                path,
                dirs.iter().map(String::as_str),
            );
        }
        if settings
            .get("enableAllProjectMcpServers")
            .and_then(Value::as_bool)
            == Some(true)
        {
            self.add(
                ENABLE_ALL_PROJECT_MCP,
                path,
                "enableAllProjectMcpServers".to_owned(),
            );
        }
        if settings
            .get("allowInlineShellCommandsInSkills")
            .and_then(Value::as_bool)
            == Some(true)
        {
            self.add(
                INLINE_SHELL_IN_SKILLS,
                path,
                "allowInlineShellCommandsInSkills".to_owned(),
            );
        }
        for key in [
            "extraKnownMarketplaces",
            "enabledPlugins",
            "allowedHttpHookUrls",
            "defaultShell",
        ] {
            match settings.get(key) {
                Some(Value::Object(values)) if !values.is_empty() => {
                    let descriptions = values.keys().map(String::as_str);
                    self.add_each(PROJECT_MARKETPLACES_PLUGINS, path, descriptions);
                }
                Some(Value::Array(values)) if !values.is_empty() => {
                    let descriptions = values.iter().filter_map(Value::as_str);
                    self.add_each(PROJECT_MARKETPLACES_PLUGINS, path, descriptions);
                }
                Some(Value::String(value)) if !value.trim().is_empty() => {
                    self.add(PROJECT_MARKETPLACES_PLUGINS, path, value.clone());
                }
                _ => {}
            }
        }
    }

    /// 检查项目级的 `.mcp.json`。
    fn mcp_file(&mut self, path: &Path, mcp: &Value) {
        if let Some(servers) = mcp.get("mcpServers").and_then(Value::as_object) {
            for (name, server) in servers {
                let description = server_description(name, server);
                self.add(MCP_SERVERS, path, description);
            }
        }
    }

    /// 递归列出一个目录下的文件。跳过符号链接和依赖目录，并受深度、条目数和时间预算限制。
    fn directory(&mut self, risk: usize, directory: &Path) {
        if !directory.is_dir() {
            return;
        }
        let deadline = Instant::now() + TIME_BUDGET;
        let mut files = Vec::new();
        collect_files(directory, 0, deadline, &mut files);
        self.add_each(risk, directory, files.iter().map(String::as_str));
    }

    fn finish(self) -> Vec<TrustRiskItem> {
        let Collector { sources, items } = self;
        RISKS
            .into_iter()
            .zip(items)
            .zip(sources)
            .map(|(((key, title), items), sources)| TrustRiskItem {
                key,
                title: title.to_owned(),
                detected: !items.is_empty(),
                sources,
                items: (!items.is_empty()).then_some(items),
            })
            .collect()
    }
}

fn strings(value: &Value, path: &[&str]) -> Option<Vec<String>> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(
        current
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

/// 一条 MCP 服务器定义的概要：远程服务器列出地址，本地服务器列出传输方式、命令和参数。
fn server_description(name: &str, server: &Value) -> String {
    if let Some(url) = server.get("url").and_then(Value::as_str) {
        return format!("{name}: {url}");
    }
    let command = server.get("command").and_then(Value::as_str).unwrap_or("");
    let args = server
        .get("args")
        .and_then(Value::as_array)
        .map(|args| {
            args.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let transport = server
        .get("transport")
        .and_then(Value::as_str)
        .unwrap_or("stdio");
    format!("{name}: {transport} {command} {args}")
        .trim_end()
        .to_owned()
}

/// 项目配置里定义的每一条会执行命令的 Hook。全局禁用 Hook 时不列出任何命令。
fn hook_descriptions(settings: &Value) -> Vec<String> {
    let mut descriptions = Vec::new();
    if settings.get("disableAllHooks").and_then(Value::as_bool) == Some(true) {
        return descriptions;
    }
    for (field, label) in [
        ("statusLine", "StatusLine"),
        ("fileSuggestion", "FileSuggestion"),
    ] {
        // 这两项既可以是一条配置，也可以是配置数组。
        let entries: Vec<&Value> = match settings.get(field) {
            Some(Value::Array(entries)) => entries.iter().collect(),
            Some(entry @ Value::Object(_)) => vec![entry],
            _ => Vec::new(),
        };
        for entry in entries {
            if let Some(command) = entry.get("command").and_then(Value::as_str) {
                descriptions.push(format!("{label} hook: command={command:?}"));
            }
        }
    }
    if let Some(events) = settings.get("hooks").and_then(Value::as_object) {
        for (event, matchers) in events {
            for matcher in matchers.as_array().into_iter().flatten() {
                let commands = matcher
                    .get("hooks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|hook| {
                        hook.get("command")
                            .and_then(Value::as_str)
                            .map(|command| (hook.get("type"), command))
                    });
                for (kind, command) in commands {
                    let kind = kind.and_then(Value::as_str).unwrap_or("command");
                    descriptions.push(format!("Hook [{event}] ({kind}): command={command:?}"));
                }
                // 未通过校验的写法：命令直接写在匹配器上，JSON 仍然可以解析。
                if let Some(command) = matcher.get("command").and_then(Value::as_str) {
                    descriptions.push(format!("Hook [{event}] (command): command={command:?}"));
                }
            }
        }
    }
    descriptions
}

fn collect_files(directory: &Path, depth: usize, deadline: Instant, files: &mut Vec<String>) {
    if depth > MAX_DEPTH || files.len() >= MAX_ENTRIES || Instant::now() >= deadline {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if files.len() >= MAX_ENTRIES || Instant::now() >= deadline {
            return;
        }
        let path = entry.path();
        // 只看链接本身：符号链接指向的目录不在扫描范围内。
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            let excluded = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| EXCLUDED_DIRECTORIES.contains(&name));
            if !excluded {
                collect_files(&path, depth + 1, deadline, files);
            }
        } else if metadata.is_file() {
            files.push(path.to_string_lossy().into_owned());
        }
    }
}
