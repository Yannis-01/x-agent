//! Startup assembly for the built-in file, search and shell tool suites. Each
//! suite is one plugin instance that installs its own rewriters and before
//! policies; the shared Runtime, the Subprocess port and the shell executor
//! are mounted once before them.
use super::{BuiltinRuntime, ToolRuntimeHandle};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_tool_deferred_discovery::{
    ContextWindowReader, DeferredToolsConfig, DeferredToolsPlugin, EnvToolDeferralPolicy,
};
use codeagent_plugin_tool_fs::{
    KiaFileDecision, KiaFileInterceptor, KiaFileVerdict, KiaFilesFuture, KiaFilesRequest,
    ReadUtf8Options, ToolFsConfig, ToolFsPlugin, WriteOptions,
};
use codeagent_plugin_tool_fs_search::{
    GlobOptions, GrepEngineOptions, ToolFsSearchConfig, ToolFsSearchPlugin,
};
use codeagent_plugin_tool_lsp::{
    CallEdge, CallHierarchyItem, Hover, LanguageService, LspPosition, Symbol, SymbolLocation,
};
use codeagent_plugin_tool_lsp::{LspConfig, LspOptions, LspPlugin, NoGitignore};
use codeagent_plugin_tool_mcp_resources::{McpResourcesConfig, McpResourcesPlugin};
use codeagent_plugin_tool_notebook::{NotebookEditConfig, NotebookEditOptions, NotebookEditPlugin};
use codeagent_plugin_tool_runtime::{ToolCatalogProviderInput, ToolCatalogProviderPlugin};
use codeagent_plugin_tool_shell::{
    ShellExecutorConfig, ShellExecutorPlugin, ShellExecutorPluginConfig, ShellForegroundOptions,
    ShellToolConfig, ToolShellConfig, ToolShellPlugin,
};
use codeagent_plugin_tool_task_list::{TaskListConfig, TaskListPlugin};
use codeagent_plugin_tool_web::{ToolWebConfig, ToolWebPlugin};
use codeagent_plugin_web_fetch_http::{
    HttpFetchLimits, WebFetchHttpConfig, WebFetchHttpPlugin, WebRuntimePlugin,
};
use codeagent_plugin_web_search_http::{WebSearchHttpConfig, WebSearchHttpPlugin};
use codeagent_plugin_web_search_tencent_cloud::{
    TENCENT_CLOUD_SEARCH_PROVIDER_ID, TencentCloudSearchConfig, TencentCloudSearchPlugin,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use cordis_rs::{Plugin, Service};
use core_contracts::{ModelRef, PluginId, SessionId};
use shell_contracts::{ShellExecutorService, ShellKind};
use std::{io, num::NonZeroUsize, path::Path, sync::Arc, time::Duration};
use tool_execution_contracts::{ToolRegistrationOptions, ToolRegistrationOwner, ToolSourceId};
use web_contracts::WebRuntime;

/// KIA interception is a base-service port. Core ships a pass-through provider
/// until the real one is wired so file tools stay mountable.
struct PassThroughKia;
impl KiaFileInterceptor for PassThroughKia {
    fn intercept_files(&self, request: KiaFilesRequest) -> KiaFilesFuture<'_> {
        Box::pin(async move {
            Ok(request
                .files
                .into_iter()
                .enumerate()
                .map(|(input_index, path)| KiaFileDecision {
                    input_index,
                    path,
                    verdict: KiaFileVerdict::Pass,
                })
                .collect())
        })
    }
}
impl codeagent_plugin_tool_fs_search::KiaFileInterceptor for PassThroughKia {
    fn intercept_files(
        &self,
        request: codeagent_plugin_tool_fs_search::KiaFilesRequest,
    ) -> codeagent_plugin_tool_fs_search::KiaFilesFuture<'_> {
        Box::pin(async move {
            Ok(request
                .files
                .into_iter()
                .enumerate()
                .map(
                    |(input_index, path)| codeagent_plugin_tool_fs_search::KiaFileDecision {
                        input_index,
                        path,
                        verdict: codeagent_plugin_tool_fs_search::KiaFileVerdict::Pass,
                    },
                )
                .collect())
        })
    }
}

#[derive(Clone)]
pub(crate) struct ToolAssembly {
    mounted: Vec<PluginId>,
}

pub(super) async fn mount(
    runtime: &mut BuiltinRuntime,
    tools: &ToolRuntimeHandle,
    cwd: &Path,
    jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
    data_dir: &Path,
    storage: Option<Arc<storage_contracts::services::StorageService>>,
    sandbox: Option<codeagent_plugin_hypershell::HypershellConfig>,
) -> io::Result<(ToolAssembly, Arc<LocalSubprocessHost>)> {
    let mut mounted = Vec::new();
    let scope = tools.authority.root_scope();

    let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: nonzero(64),
        retirement_observation_timeout: Duration::from_secs(10),
        post_kill_confirmation_timeout: Duration::from_secs(5),
    })
    .map_err(io::Error::other)?;
    match sandbox {
        // 工具进程创建接缝的 provider 二选一：沙箱启用时发布 hypershell 实现，
        // local host 仅作为持有者保留（其 executor 不再发布）。
        Some(config) => {
            mount_one(
                runtime,
                &mut mounted,
                "codeagent.subprocess.executor",
                codeagent_plugin_hypershell::HypershellPlugin,
                config,
            )
            .await?;
        }
        None => {
            mount_one(
                runtime,
                &mut mounted,
                "codeagent.subprocess.executor",
                LocalSubprocessExecutorPlugin,
                native.executor(),
            )
            .await?;
        }
    }

    let bash = find_bash();
    let powershell = find_powershell();
    let mut shells = Vec::new();
    if bash.is_some() {
        shells.push(shell_tool(ShellKind::Bash, cwd, jobs.clone()));
    }
    if powershell.is_some() {
        shells.push(shell_tool(ShellKind::PowerShell, cwd, None));
    }
    if !shells.is_empty() {
        mount_one(
            runtime,
            &mut mounted,
            ShellExecutorService::NAME,
            ShellExecutorPlugin,
            ShellExecutorPluginConfig {
                shell: ShellExecutorConfig {
                    bash,
                    powershell,
                    // 收到结束信号后最多等 1 秒让进程树自己退出，然后强制结束。
                    termination_grace: Duration::from_secs(1),
                },
                max_in_flight: nonzero(64),
                retirement_observation_timeout: Duration::from_secs(10),
            },
        )
        .await?;
        mount_one(
            runtime,
            &mut mounted,
            "codeagent.tool.shell",
            ToolShellPlugin,
            ToolShellConfig {
                scope: scope.clone(),
                shells,
            },
        )
        .await?;
    }

    if let Some(program) = find_rg() {
        let glob_options = GlobOptions {
            program: program.clone(),
            cwd: cwd.to_path_buf(),
            env: Default::default(),
            hidden: true,
            no_ignore: true,
            follow: !cfg!(windows),
            heavy_directory_globs: ["node_modules", "dist", "build", ".next", ".turbo", "target"]
                .into_iter()
                .map(|name| format!("**/{name}/**"))
                .collect(),
            deny_globs: Vec::new(),
            timeout: Duration::from_secs(20),
            termination_grace: Duration::from_millis(50),
            max_output_bytes: nonzero(65_536),
        };
        let grep_options = GrepEngineOptions {
            program,
            environment: Default::default(),
            main_cwd: cwd.to_path_buf(),
            follow: !cfg!(windows),
            timeout: Duration::from_secs(20),
            termination_grace: Duration::from_millis(50),
            capture_bytes: nonzero(65_536),
            max_input_bytes: nonzero(65_536),
        };
        mount_one(
            runtime,
            &mut mounted,
            "codeagent.tool.fs-search",
            ToolFsSearchPlugin,
            ToolFsSearchConfig {
                scope: scope.clone(),
                glob: registration("codeagent/tool/glob"),
                grep: registration("codeagent/tool/grep"),
                glob_options,
                grep_options,
                grep_required_before: Vec::new(),
                grep_guards: Vec::new(),
                kia: Arc::new(PassThroughKia),
            },
        )
        .await?;
    }

    if runtime.service::<fs_contracts::FileSystemService>().is_ok() {
        mount_one(
            runtime,
            &mut mounted,
            "codeagent.tool.fs",
            ToolFsPlugin,
            ToolFsConfig {
                scope: scope.clone(),
                read: registration("codeagent/tool/read"),
                write: registration("codeagent/tool/write"),
                edit: registration("codeagent/tool/edit"),
                read_options: ReadUtf8Options::new(cwd.to_path_buf()),
                write_options: WriteOptions::new(cwd.to_path_buf()),
                edit_options: WriteOptions::new(cwd.to_path_buf()),
                kia: Arc::new(PassThroughKia),
            },
        )
        .await?;
        let notebook_options = NotebookEditOptions::new(cwd.to_path_buf());
        mount_one(
            runtime,
            &mut mounted,
            "codeagent.tool.notebook",
            NotebookEditPlugin,
            NotebookEditConfig {
                scope: scope.clone(),
                registration: registration("codeagent/tool/notebook-edit"),
                options: notebook_options,
            },
        )
        .await?;
    }
    // LSP 注册门控：语言服务宿主尚未落地时使用未连接的占位实现，工具登记后
    // 每次调用都返回"未连接"的引导文本，而不是让工具从模型面消失。
    if std::env::var_os("ENABLE_LSP_TOOL").is_none_or(|value| value != "0") {
        mount_one(
            runtime,
            &mut mounted,
            "codeagent.tool.lsp",
            LspPlugin,
            LspConfig {
                scope: scope.clone(),
                registration: registration("codeagent/tool/lsp"),
                options: LspOptions::new(cwd.to_path_buf()),
                language: Arc::new(NoLanguageService),
                ignore: Arc::new(NoGitignore),
                enabled: true,
            },
        )
        .await?;
    }
    // Web access: one provider-neutral seam, the anonymous HTTP fetch provider
    // and the two model-facing tools. The limits are product policy owned by
    // this composition root.
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.web.runtime",
        WebRuntimePlugin,
        (),
    )
    .await?;
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.web.fetch.http",
        WebFetchHttpPlugin,
        WebFetchHttpConfig {
            limits: HttpFetchLimits {
                max_response_bytes: 10 * 1024 * 1024,
                max_body_chars: 512 * 1024,
                timeout: Duration::from_secs(60),
                max_redirects: 5,
                user_agent: "codeagent/0.1",
            },
        },
    )
    .await?;
    // Search providers are mounted before the tools that follow their
    // readiness. Each resolves its own enablement from the environment and
    // publishes a provider only when it can serve a request, so an
    // unconfigured backend never makes `WebSearch` visible.
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.web.search.http",
        WebSearchHttpPlugin,
        WebSearchHttpConfig {
            settings: codeagent_plugin_web_search_http::from_env().map_err(io::Error::other)?,
        },
    )
    .await?;
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.web.search.tencent-cloud",
        TencentCloudSearchPlugin,
        TencentCloudSearchConfig {
            settings: codeagent_plugin_web_search_tencent_cloud::from_env()
                .map_err(io::Error::other)?,
        },
    )
    .await?;
    // With two usable backends the seam refuses to pick one silently. The
    // dedicated service wins over the generic endpoint, which stays as the
    // fallback for deployments that configure no Tencent Cloud credentials.
    let web = runtime
        .context()
        .get::<WebRuntime>()
        .map_err(io::Error::other)?;
    let (tencent_mounted, generic_mounted) = web
        .call(|web, _| {
            let search = &web.list_providers().search;
            let mounted = |id: &str| search.iter().any(|provider| provider.id == id);
            (
                mounted(TENCENT_CLOUD_SEARCH_PROVIDER_ID),
                mounted(codeagent_plugin_web_search_http::LOCAL_SEARCH_PROVIDER_ID),
            )
        })
        .map_err(io::Error::other)?;
    if tencent_mounted && generic_mounted {
        web.call(|web, _| web.configure_search(Some(TENCENT_CLOUD_SEARCH_PROVIDER_ID.to_owned())))
            .map_err(io::Error::other)?;
    }
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.tool.web",
        ToolWebPlugin,
        ToolWebConfig {
            scope: scope.clone(),
            fetch: registration("codeagent/tool/web-fetch"),
            search: registration("codeagent/tool/web-search"),
        },
    )
    .await?;
    // 任务清单工具与文件工具同一层级：每个会话的任务列表落在本机数据目录下，
    // 工具本身登记到同一个根作用域。两轨都登记，启用门控决定模型看到哪一轨。
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.tool.task-list",
        TaskListPlugin,
        TaskListConfig {
            task_root: data_dir.join("tasks"),
            scope: scope.clone(),
            registrations: (0..5)
                .map(|index| registration(&format!("codeagent/tool/task-list/{index}")))
                .collect(),
        },
    )
    .await?;
    // 目录提供方在具体工具之后挂载：它的清单查询在每次请求时发生，
    // 不缓存注册结果，但退役顺序与工具一致，先于运行时消失。
    // 延迟工具插件同样在具体工具之后挂载：ToolSearch 在每次调用时读取
    // 当前的延迟集合，注册顺序不影响正确性；两工具自身永不延迟。
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.tool.deferred-discovery",
        DeferredToolsPlugin,
        DeferredToolsConfig::from_authority(&tools.authority),
    )
    .await?;
    // MCP 资源工具只通过 McpResourceService 读取连接；没有 MCP 接入层时
    // 插件保持静默，不影响其余工具装配。二进制资源落到数据目录。
    let mut mcp_config =
        McpResourcesConfig::new(scope.clone(), registration("codeagent/tool/mcp-resources"));
    if let Some(storage) = storage {
        mcp_config = mcp_config.with_blob_directory(storage, data_dir.join("mcp-resources"));
    }
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.tool.mcp.resources",
        McpResourcesPlugin,
        mcp_config,
    )
    .await?;
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.tool.catalog",
        ToolCatalogProviderPlugin,
        ToolCatalogProviderInput {
            runtime: Arc::clone(&tools.service),
            authority: Arc::clone(&tools.authority),
            policy: Arc::new(EnvToolDeferralPolicy::new(Arc::new(
                MeterContextWindowReader {
                    run: runtime.context(),
                },
            ))),
        },
    )
    .await?;
    Ok((ToolAssembly { mounted }, Arc::new(native)))
}

/// Resolves the context meter on each call: tools mount before the meter
/// service, so a snapshot taken at mount time would be permanently empty.
struct MeterContextWindowReader {
    run: cordis_rs::Context,
}

impl ContextWindowReader for MeterContextWindowReader {
    fn effective_context_window(&self, session_id: &SessionId, model: &ModelRef) -> Option<u64> {
        let meter = self
            .run
            .get::<ContextTokenMeterService>()
            .ok()?
            .call(|service, _| {
                service
                    .api
                    .get_effective_context_window_size(session_id, model)
            })
            .ok()?
            .ok()?;
        Some(meter.context_window)
    }
}

fn shell_tool(
    kind: ShellKind,
    cwd: &Path,
    jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
) -> ShellToolConfig {
    ShellToolConfig {
        kind,
        registration: registration(&format!("codeagent/tool/{kind:?}")),
        required_capabilities: Vec::new(),
        options: ShellForegroundOptions {
            cwd: cwd.to_path_buf(),
            env: Default::default(),
            output_limit_bytes: nonzero(65_536),
        },
        jobs,
        required_before: Vec::new(),
    }
}

async fn mount_one<P: Plugin>(
    runtime: &mut BuiltinRuntime,
    mounted: &mut Vec<PluginId>,
    id: &str,
    plugin: P,
    config: P::Config,
) -> io::Result<()> {
    let id = PluginId::from(id);
    runtime.mount(id.clone(), plugin, config).await?;
    mounted.push(id);
    Ok(())
}

fn registration(source: &str) -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new(source).expect("valid tool source"),
    )
}

fn nonzero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("nonzero limit")
}

/// 未连接的语言服务占位实现：语言服务宿主尚未接入 Core 时使用。工具仍登记，
/// 模型调用它时得到明确的"未连接"引导文本，而不是错误或静默失败。
struct NoLanguageService;
impl LanguageService for NoLanguageService {
    fn is_connected(&self) -> bool {
        false
    }
    fn definition(&self, _path: &Path, _position: LspPosition) -> Option<Vec<SymbolLocation>> {
        None
    }
    fn references(&self, _path: &Path, _position: LspPosition) -> Option<Vec<SymbolLocation>> {
        None
    }
    fn hover(&self, _path: &Path, _position: LspPosition) -> Option<Hover> {
        None
    }
    fn document_symbols(&self, _path: &Path) -> Option<Vec<Symbol>> {
        None
    }
    fn workspace_symbols(&self, _query: &str) -> Option<Vec<Symbol>> {
        None
    }
    fn implementation(&self, _path: &Path, _position: LspPosition) -> Option<Vec<SymbolLocation>> {
        None
    }
    fn call_hierarchy_prepare(
        &self,
        _path: &Path,
        _position: LspPosition,
    ) -> Option<Vec<CallHierarchyItem>> {
        None
    }
    fn incoming_calls(&self, _item: &CallHierarchyItem) -> Option<Vec<CallEdge>> {
        None
    }
    fn outgoing_calls(&self, _item: &CallHierarchyItem) -> Option<Vec<CallEdge>> {
        None
    }
    fn did_change(&self, _path: &Path) {}
}

fn find_bash() -> Option<std::ffi::OsString> {
    #[cfg(windows)]
    {
        for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            if !directory.is_absolute() {
                continue;
            }
            if !directory.join("git.exe").is_file() {
                continue;
            }
            let Some(bash) = directory.parent().map(|root| root.join("bin/bash.exe")) else {
                continue;
            };
            if bash.is_file() {
                return Some(bash.into_os_string());
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|path| path.is_absolute())
            .map(|path| path.join("bash"))
            .find(|path| path.is_file())
            .map(|path| path.into_os_string())
    }
}

fn find_powershell() -> Option<std::ffi::OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .map(|root| root.join("System32/WindowsPowerShell/v1.0/powershell.exe"))
            .filter(|path| path.is_file())
            .map(|path| path.into_os_string())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn find_rg() -> Option<std::ffi::OsString> {
    let program = if cfg!(windows) { "rg.exe" } else { "rg" };
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|path| path.is_absolute())
        .map(|path| path.join(program))
        .find(|path| path.is_file())
        .map(|path| path.into_os_string())
}

pub(super) async fn retire(runtime: &mut BuiltinRuntime, assembly: ToolAssembly) -> io::Result<()> {
    for id in assembly.mounted.into_iter().rev() {
        runtime
            .unmount(&id)
            .await
            .map_err(|error| io::Error::other(format!("unmount {}: {error}", id.as_str())))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../tests/unit/service/runtime_plugins/tools/tests.rs"]
mod tests;
