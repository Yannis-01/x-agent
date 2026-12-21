//! Startup assembly for the built-in file, search and shell tool suites. Each
//! suite is one plugin instance that installs its own rewriters and before
//! policies; the shared Runtime, the Subprocess port and the shell executor
//! are mounted once before them.
use super::{BuiltinRuntime, ToolRuntimeHandle};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_mcp::{McpConfig, McpPlugin};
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
#[cfg(feature = "default-tool-lsp")]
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
use codeagent_plugin_web_search_tencent_cloud::{
    TencentCloudSearchConfig, TencentCloudSearchPlugin,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use cordis_rs::{Plugin, Service};
use core_contracts::{ModelRef, PluginId, SessionId};
use mcp_contracts::McpService;
use shell_contracts::{ShellExecutorService, ShellKind};
use std::{
    ffi::OsString,
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tool_execution_contracts::{ToolRegistrationOptions, ToolRegistrationOwner, ToolSourceId};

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
    asset_data_dir: &Path,
    storage: Option<Arc<storage_contracts::services::StorageService>>,
    flag_settings_path: Option<&Path>,
    mcp_startup: codeagent_plugin_mcp::McpStartup,
    recovery: Option<&crate::service::execution_recovery::Journal>,
) -> io::Result<(ToolAssembly, Arc<LocalSubprocessHost>)> {
    let mut mounted = Vec::new();
    let scope = tools.authority.root_scope();

    let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: nonzero(64),
        retirement_observation_timeout: Duration::from_secs(10),
        post_kill_confirmation_timeout: Duration::from_secs(5),
    })
    .map_err(io::Error::other)?;
    // 进程创建服务始终由本地执行器发布；进沙箱的命令由业务插件在创建进程时接管。
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.subprocess.executor",
        LocalSubprocessExecutorPlugin,
        native.executor(),
    )
    .await?;
    // MCP 客户端紧随子进程执行器挂载：它把服务器的工具登记到工具运行时，并且
    // 必须先于消费 McpService 的 codeagent.tool.mcp.resources 上线。工具运行时
    // 已由调用方在进入本函数前发布，因此这里只差子进程执行器这一项硬依赖。
    let subprocess = runtime
        .service::<subprocess_contracts::SubprocessExecutorService>()
        .map_err(io::Error::other)?;
    let mcp_config = McpConfig::new(
        cwd,
        Arc::new(crate::mcp_stdio::LocalStdioLauncher::new(subprocess)),
    )
    .with_tool_scope(scope.clone())
    .with_asset_data_dir(asset_data_dir)
    .with_startup(mcp_startup);
    let mcp_config = match recovery {
        Some(journal) => journal.bind_receipts(mcp_config),
        None => mcp_config,
    };
    runtime
        .mount_service::<_, McpService>(McpPlugin, mcp_config)
        .await?;

    let bash = find_bash();
    let powershell = find_powershell();
    let mut shells = Vec::new();
    if bash.is_some() {
        shells.push(shell_tool(
            ShellKind::Bash,
            cwd,
            jobs.clone(),
            flag_settings_path,
            powershell.as_deref(),
        ));
    }
    if powershell.is_some() {
        shells.push(shell_tool(
            ShellKind::PowerShell,
            cwd,
            None,
            flag_settings_path,
            powershell.as_deref(),
        ));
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
    // 语言服务宿主：按目录管理语言服务器并向 LSP 工具发布服务。它不注册工具，
    // 激活时也不启动任何进程；服务器在第一次被需要时才启动。挂载在 LSP 工具
    // 之前，工具在装配时取用这里发布的服务。
    #[cfg(feature = "default-tool-lsp")]
    if std::env::var_os("ENABLE_LSP_TOOL").is_none_or(|value| value != "0") {
        let language = if let Ok(subprocess) =
            runtime.service::<subprocess_contracts::SubprocessExecutorService>()
        {
            runtime
                .mount_service::<_, language_service_contracts::LanguageServiceSlot>(
                    codeagent_plugin_language_service::LanguageServicePlugin,
                    codeagent_plugin_language_service::LanguageServiceConfig {
                        directory: Arc::from(cwd),
                        launcher: Arc::new(
                            codeagent_plugin_language_service::StreamingServerLauncher::new(
                                subprocess,
                            ),
                        ),
                    },
                )
                .await?;
            // 只把句柄交给工具：宿主每次重新挂载都会发布新的服务，工具在每次
            // 调用时按句柄重新解析，不会停在装配时看到的那一版上。
            language_service_contracts::LanguageServiceHandle::new(runtime.context())
        } else {
            return Err(io::Error::other(
                "the language service host requires the subprocess executor",
            ));
        };
        mount_one(
            runtime,
            &mut mounted,
            "codeagent.tool.lsp",
            LspPlugin,
            LspConfig {
                scope: scope.clone(),
                registration: registration("codeagent/tool/lsp"),
                options: LspOptions::new(cwd.to_path_buf()),
                language,
                ignore: Arc::new(NoGitignore),
                enabled: true,
            },
        )
        .await?;
    }
    // Web access: one provider-neutral seam, a fetch provider, a search
    // provider and the two model-facing tools. Provider limits and which
    // providers a build mounts are product policy owned by this composition
    // root; the tools and the seam stay free of backend knowledge.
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
    // The search provider is mounted before the tools that follow its
    // readiness. It resolves its own enablement from the environment and
    // publishes a provider only when it can serve a request, so an
    // unconfigured backend never makes `WebSearch` visible.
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
    // MCP 资源工具只通过 McpResourceService 读取连接；MCP 客户端已在本函数
    // 开头紧随子进程执行器挂载，因此这里解析到的提供方已经就绪。没有 MCP
    // 接入层时插件保持静默，不影响其余工具装配。二进制资源落到数据目录。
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
            policies: Arc::clone(&tools.policies),
        },
    )
    .await?;
    Ok((ToolAssembly { mounted }, Arc::new(native)))
}

/// 挂载任务清单工具。它的可选依赖（声明式 Hooks 与 FeatureFlagSdk）在默认
/// 装配的 open 阶段晚于其余工具发布，因此由 serve 阶段的调用方在提供方就绪后
/// 单独挂载，避免依赖晚发布导致插件重启。
pub(super) async fn mount_task_list(
    runtime: &mut BuiltinRuntime,
    tools: &ToolRuntimeHandle,
    data_dir: &Path,
) -> io::Result<()> {
    let slot = "codeagent.tools.task-list";
    if let Some(replacement) =
        super::super::host_assembly::take_serving_replacement(&runtime.context(), slot)?
    {
        return super::super::host_assembly::mount_selected_replacement(
            slot,
            replacement,
            runtime,
            data_dir,
        )
        .await;
    }
    let id = PluginId::from(slot);
    if runtime
        .settled_state(&id)
        .await
        .map_err(io::Error::other)?
        .is_some()
    {
        return Ok(());
    }
    runtime
        .mount(
            id,
            TaskListPlugin,
            TaskListConfig {
                task_root: data_dir.join("tasks"),
                scope: tools.authority.root_scope(),
                read_env: None,
                registrations: (0..5)
                    .map(|index| registration(&format!("codeagent/tool/task-list/{index}")))
                    .collect(),
            },
        )
        .await?;
    Ok(())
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
    flag_settings_path: Option<&Path>,
    powershell: Option<&std::ffi::OsStr>,
) -> ShellToolConfig {
    ShellToolConfig {
        kind,
        registration: registration(&format!("codeagent/tool/{kind:?}")),
        required_capabilities: Vec::new(),
        options: ShellForegroundOptions {
            cwd: cwd.to_path_buf(),
            // Pass a path, never the JSON document. An empty value clears a parent's override.
            env: [(
                crate::build_info::FLAG_SETTINGS_PATH.into(),
                Some(
                    flag_settings_path
                        .map(Path::as_os_str)
                        .unwrap_or_default()
                        .to_owned(),
                ),
            )]
            .into(),
            output_limit_bytes: nonzero(65_536),
            powershell_edition: powershell
                .map(codeagent_plugin_tool_shell::PowerShellEdition::from_executable)
                .unwrap_or(codeagent_plugin_tool_shell::PowerShellEdition::Unknown),
            powershell_available: powershell.is_some(),
            // Plugins cannot read the host environment; these two feed the
            // conditional sections of the Bash description.
            entrypoint: process_value("CODEAGENT3_ENTRYPOINT"),
            embedded_search_tools: process_value("EMBEDDED_SEARCH_TOOLS"),
        },
        jobs,
        required_before: Vec::new(),
    }
}

/// A set, non-empty process variable. Read here rather than in the plugin so
/// the boundary gate keeps plugins free of host environment access.
fn process_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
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
        // Prefer PowerShell 7+ the same way the CLI does; the edition then
        // follows from the binary name for the version-specific prompt.
        let pwsh = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|path| path.is_absolute())
            .find_map(|directory| {
                let path = directory.join("pwsh.exe");
                path.is_file().then(|| path.into_os_string())
            });
        pwsh.or_else(|| {
            std::env::var_os("SystemRoot")
                .map(std::path::PathBuf::from)
                .map(|root| root.join("System32/WindowsPowerShell/v1.0/powershell.exe"))
                .filter(|path| path.is_file())
                .map(|path| path.into_os_string())
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// The ripgrep executable name on the running platform.
const RG_PROGRAM: &str = if cfg!(windows) { "rg.exe" } else { "rg" };

/// Choose the ripgrep the search tools run. The copy shipped next to this
/// executable wins so that a release always uses the ripgrep it was bundled
/// with; a development checkout without one falls back to `PATH`.
fn select_rg(
    exe_dir: Option<&Path>,
    path_entries: impl IntoIterator<Item = PathBuf>,
) -> Option<OsString> {
    let bundled = exe_dir
        .map(|dir| dir.join(RG_PROGRAM))
        .filter(|path| path.is_file());
    bundled.map(|path| path.into_os_string()).or_else(|| {
        path_entries
            .into_iter()
            .filter(|path| path.is_absolute())
            .map(|path| path.join(RG_PROGRAM))
            .find(|path| path.is_file())
            .map(|path| path.into_os_string())
    })
}

fn find_rg() -> Option<OsString> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let path_entries =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
    select_rg(exe_dir.as_deref(), path_entries)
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
