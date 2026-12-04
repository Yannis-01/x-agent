//! Startup assembly for the built-in file, shell and search tools. Each tool
//! is one plugin instance with its own PluginId; the shared Runtime, the
//! Subprocess port and the shell executor are mounted once before them.
use super::{BuiltinRuntime, ToolRuntimeHandle};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_tool_fs::{
    EditConfig, EditPlugin, KiaFileDecision, KiaFileInterceptor, KiaFileVerdict, KiaFilesFuture,
    KiaFilesRequest, ReadPathGrants, ReadUtf8Config, ReadUtf8Options, ReadUtf8Plugin, WriteConfig,
    WriteOptions, WritePathGrants, WritePlugin, edit_before, edit_rewriter, read_utf8_before,
    read_utf8_rewriter, write_rewriter,
};
use codeagent_plugin_tool_fs_search::{
    GlobConfig, GlobOptions, GlobPlugin, GrepConfig, GrepEngineOptions, GrepPlugin, glob_rewriter,
    grep_rewriter,
};
use codeagent_plugin_tool_runtime::{
    ToolBeforeFactory, ToolBeforePolicyCapturePlugin, ToolInputRewriterCapturePlugin,
};
use codeagent_plugin_tool_shell::{
    ShellExecutorConfig, ShellExecutorPlugin, ShellExecutorPluginConfig, ShellForegroundConfig,
    ShellForegroundOptions, ShellForegroundPlugin, bash_rewriter, powershell_rewriter,
};
use cordis_rs::{Plugin, Service};
use core_contracts::PluginId;
use shell_contracts::{ShellExecutorService, ShellKind};
use std::{
    ffi::OsString,
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tool_execution_contracts::{
    ScopeKey, ToolInputRewriteRegistration, ToolInputRewriter, ToolPolicyId,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolSourceId,
};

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
) -> io::Result<(ToolAssembly, Arc<LocalSubprocessHost>)> {
    let mut mounted = Vec::new();
    let scope = tools.authority.root_scope();

    let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: nonzero(64),
        retirement_observation_timeout: Duration::from_secs(10),
        post_kill_confirmation_timeout: Duration::from_secs(5),
    })
    .map_err(io::Error::other)?;
    mount_one(
        runtime,
        &mut mounted,
        "codeagent.subprocess.executor",
        LocalSubprocessExecutorPlugin,
        native.executor(),
    )
    .await?;

    let bash = find_bash();
    let powershell = find_powershell();
    if bash.is_some() || powershell.is_some() {
        mount_one(
            runtime,
            &mut mounted,
            ShellExecutorService::NAME,
            ShellExecutorPlugin,
            ShellExecutorPluginConfig {
                shell: ShellExecutorConfig {
                    bash: bash.clone(),
                    powershell: powershell.clone(),
                    termination_grace: Duration::from_secs(5),
                },
                max_in_flight: nonzero(64),
                retirement_observation_timeout: Duration::from_secs(10),
            },
        )
        .await?;
    }

    if let Some(program) = bash {
        let receipt = install_rewriter(
            runtime,
            &mut mounted,
            "codeagent.tool.bash.rewriter",
            &scope,
            bash_rewriter(),
        )
        .await?;
        mount_shell(
            runtime,
            &mut mounted,
            &scope,
            cwd,
            ShellKind::Bash,
            program,
            receipt,
        )
        .await?;
    }
    if let Some(program) = powershell {
        let receipt = install_rewriter(
            runtime,
            &mut mounted,
            "codeagent.tool.powershell.rewriter",
            &scope,
            powershell_rewriter(),
        )
        .await?;
        mount_shell(
            runtime,
            &mut mounted,
            &scope,
            cwd,
            ShellKind::PowerShell,
            program,
            receipt,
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
        let receipt = install_rewriter(
            runtime,
            &mut mounted,
            "codeagent.tool.glob.rewriter",
            &scope,
            glob_rewriter(glob_options.clone()),
        )
        .await?;
        mount_one(
            runtime,
            &mut mounted,
            "codeagent.tool.glob",
            GlobPlugin,
            GlobConfig {
                scope: scope.clone(),
                registration: registration("codeagent/tool/glob"),
                options: glob_options,
                required_rewrite: receipt,
            },
        )
        .await?;
    }

    if runtime.service::<fs_contracts::FileSystemService>().is_ok() {
        mount_file_tools(runtime, &mut mounted, &scope, cwd).await?;
    }
    Ok((ToolAssembly { mounted }, Arc::new(native)))
}

async fn mount_shell(
    runtime: &mut BuiltinRuntime,
    mounted: &mut Vec<PluginId>,
    scope: &ScopeKey,
    cwd: &Path,
    kind: ShellKind,
    _program: OsString,
    receipt: ToolInputRewriteRegistration,
) -> io::Result<()> {
    let id = match kind {
        ShellKind::Bash => "codeagent.tool.bash",
        ShellKind::PowerShell => "codeagent.tool.powershell",
    };
    mount_one(
        runtime,
        mounted,
        id,
        ShellForegroundPlugin,
        ShellForegroundConfig {
            kind,
            scope: scope.clone(),
            registration: registration(&format!("codeagent/tool/{kind:?}")),
            required_capabilities: Vec::new(),
            options: ShellForegroundOptions {
                cwd: cwd.to_path_buf(),
                env: Default::default(),
                output_limit_bytes: nonzero(65_536),
            },
            required_rewrite: receipt,
            required_before: Vec::new(),
        },
    )
    .await
}

async fn mount_file_tools(
    runtime: &mut BuiltinRuntime,
    mounted: &mut Vec<PluginId>,
    scope: &ScopeKey,
    cwd: &Path,
) -> io::Result<()> {
    let read_grants =
        ReadPathGrants::new(vec![cwd.to_path_buf()], Vec::new()).map_err(io::Error::other)?;
    let write_grants =
        WritePathGrants::new(vec![cwd.to_path_buf()], Vec::new()).map_err(io::Error::other)?;
    let read_options = ReadUtf8Options::new(cwd.to_path_buf(), read_grants);
    let write_options = WriteOptions::new(cwd.to_path_buf(), write_grants);
    let kia: Arc<dyn KiaFileInterceptor> = Arc::new(PassThroughKia);

    let read_rewrite = install_rewriter(
        runtime,
        mounted,
        "codeagent.tool.read.rewriter",
        scope,
        read_utf8_rewriter(read_options.clone()),
    )
    .await?;
    let read_before = ToolPolicyId::new();
    let read_registration = Arc::new(OnceLock::new());
    let read_ref = read_registration.clone();
    let read_kia = kia.clone();
    let read_options_for_before = read_options.clone();
    install_before(
        runtime,
        mounted,
        "codeagent.tool.read.before",
        scope,
        read_before.clone(),
        Arc::new(move |owner| {
            read_utf8_before(
                read_options_for_before.clone(),
                read_kia.clone(),
                owner,
                read_ref.clone(),
            )
        }),
    )
    .await?;
    mount_one(
        runtime,
        mounted,
        "codeagent.tool.read",
        ReadUtf8Plugin,
        ReadUtf8Config {
            scope: scope.clone(),
            registration: registration("codeagent/tool/read"),
            required_capabilities: Vec::new(),
            options: read_options,
            required_rewrite: read_rewrite,
            required_before: read_before,
            registration_ref: read_registration,
            kia: kia.clone(),
        },
    )
    .await?;

    let write_rewrite = install_rewriter(
        runtime,
        mounted,
        "codeagent.tool.write.rewriter",
        scope,
        write_rewriter(write_options.clone()),
    )
    .await?;
    let write_before = ToolPolicyId::new();
    let write_registration = Arc::new(OnceLock::new());
    let write_ref = write_registration.clone();
    let write_kia = kia.clone();
    let write_options_for_before = write_options.clone();
    install_before(
        runtime,
        mounted,
        "codeagent.tool.write.before",
        scope,
        write_before.clone(),
        Arc::new(move |owner| {
            codeagent_plugin_tool_fs::write_before(
                write_options_for_before.clone(),
                write_kia.clone(),
                owner,
                write_ref.clone(),
            )
        }),
    )
    .await?;
    mount_one(
        runtime,
        mounted,
        "codeagent.tool.write",
        WritePlugin,
        WriteConfig {
            scope: scope.clone(),
            registration: registration("codeagent/tool/write"),
            required_capabilities: Vec::new(),
            options: write_options,
            required_rewrite: write_rewrite,
            required_before: write_before,
            registration_ref: write_registration,
            kia: kia.clone(),
        },
    )
    .await?;

    let edit_rewrite = install_rewriter(
        runtime,
        mounted,
        "codeagent.tool.edit.rewriter",
        scope,
        edit_rewriter(WriteOptions::new(
            cwd.to_path_buf(),
            WritePathGrants::new(vec![cwd.to_path_buf()], Vec::new()).map_err(io::Error::other)?,
        )),
    )
    .await?;
    let edit_before_id = ToolPolicyId::new();
    let edit_registration = Arc::new(OnceLock::new());
    let edit_ref = edit_registration.clone();
    let edit_kia = kia.clone();
    let edit_options = WriteOptions::new(
        cwd.to_path_buf(),
        WritePathGrants::new(vec![cwd.to_path_buf()], Vec::new()).map_err(io::Error::other)?,
    );
    let edit_config_options = edit_options.clone();
    install_before(
        runtime,
        mounted,
        "codeagent.tool.edit.before",
        scope,
        edit_before_id.clone(),
        Arc::new(move |owner| {
            edit_before(
                edit_options.clone(),
                edit_kia.clone(),
                owner,
                edit_ref.clone(),
            )
        }),
    )
    .await?;
    mount_one(
        runtime,
        mounted,
        "codeagent.tool.edit",
        EditPlugin,
        EditConfig {
            scope: scope.clone(),
            registration: registration("codeagent/tool/edit"),
            required_capabilities: Vec::new(),
            options: edit_config_options,
            required_rewrite: edit_rewrite,
            required_before: edit_before_id,
            registration_ref: edit_registration,
            kia,
        },
    )
    .await?;
    let grep_options = GrepEngineOptions {
        program: find_rg()
            .ok_or_else(|| io::Error::other("ripgrep not found on PATH"))?
            .into(),
        environment: Default::default(),
        main_cwd: cwd.to_path_buf(),
        follow: !cfg!(windows),
        timeout: Duration::from_secs(20),
        termination_grace: Duration::from_millis(50),
        capture_bytes: nonzero(65_536),
        max_input_bytes: nonzero(65_536),
    };
    let grep_kia: Arc<dyn codeagent_plugin_tool_fs_search::KiaFileInterceptor> =
        Arc::new(PassThroughKia);
    let grep_rewrite = install_rewriter(
        runtime,
        mounted,
        "codeagent.tool.grep.rewriter",
        scope,
        grep_rewriter(grep_options.clone()),
    )
    .await?;
    let grep_before = ToolPolicyId::new();
    mount_one(
        runtime,
        mounted,
        "codeagent.tool.grep",
        GrepPlugin,
        GrepConfig {
            scope: scope.clone(),
            registration: registration("codeagent/tool/grep"),
            options: grep_options,
            required_rewrite: grep_rewrite,
            required_before: vec![grep_before],
            guards: Vec::new(),
            kia: grep_kia,
        },
    )
    .await?;
    Ok(())
}

async fn install_rewriter(
    runtime: &mut BuiltinRuntime,
    mounted: &mut Vec<PluginId>,
    id: &str,
    scope: &ScopeKey,
    rewriter: ToolInputRewriter,
) -> io::Result<ToolInputRewriteRegistration> {
    let slot = Arc::new(Mutex::new(None));
    mount_one(
        runtime,
        mounted,
        id,
        ToolInputRewriterCapturePlugin,
        (scope.clone(), rewriter, slot.clone()),
    )
    .await?;
    slot.lock()
        .unwrap()
        .take()
        .ok_or_else(|| io::Error::other("rewriter registration receipt missing"))
}

async fn install_before(
    runtime: &mut BuiltinRuntime,
    mounted: &mut Vec<PluginId>,
    id: &str,
    scope: &ScopeKey,
    policy: ToolPolicyId,
    factory: ToolBeforeFactory,
) -> io::Result<()> {
    mount_one(
        runtime,
        mounted,
        id,
        ToolBeforePolicyCapturePlugin,
        (scope.clone(), policy, factory),
    )
    .await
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

fn find_bash() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|path| path.is_absolute())
            .filter_map(|directory| {
                if !directory.join("git.exe").is_file() {
                    return None;
                }
                let bash = directory.parent()?.join("bin/bash.exe");
                bash.is_file().then(|| bash.into_os_string())
            })
            .next()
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

fn find_powershell() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .map(|root| root.join("System32/WindowsPowerShell/v1.0/powershell.exe"))
            .filter(|path| path.is_file())
            .map(|path| path.into_os_string())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn find_rg() -> Option<OsString> {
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
