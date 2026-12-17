//! Platform-login command entry and on-demand plugin mounting.

use cmdline_contracts::CommandGroupService;
use codeagent_plugin_identity_and_credentials::{
    PlatformLoginCommandBinding, PlatformLoginCommandClient,
    login_cli::{
        LoginCommandHost, LoginCommandMount, LoginMountOptions, PLATFORM_LOGIN_GROUP_ID,
        PlatformLoginCommandGroupPlugin, PlatformLoginCommands,
    },
};
use configuration_and_feature_flags_contracts::config::PlatformLoginMode;
use cordis_rs::{Context, FiberState};
use core_bootstrap_runtime::host::{
    BuiltinRuntime, PlatformLoginMount, lock_data_dir, mount_platform_login,
    resolve_platform_login_policy, with_extension, with_extension_sync,
};
use core_bootstrap_runtime::platform_login::PlatformLoginExtension;
use core_contracts::PluginId;
use std::{
    fs::OpenOptions,
    io::{self, Read},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::watch;

/// Start a distribution with its trusted platform-login provider.
pub fn main(extension: PlatformLoginExtension) -> std::process::ExitCode {
    // Core's runtime polls the process entry future on the calling thread.
    with_extension_sync(extension, || {
        super::main_with_commands(core_bootstrap_runtime::host::PRODUCT_VERSION)
    })
}

/// Run an argument list with a login extension scoped to this invocation.
pub async fn run(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    extension: PlatformLoginExtension,
) -> io::Result<u8> {
    with_extension(
        extension,
        super::dispatch(args, core_bootstrap_runtime::host::PRODUCT_VERSION),
    )
    .await
}

/// Delivers cancellation only once a login command owns the invocation.
pub(super) struct LoginInterruption {
    active: Arc<AtomicBool>,
    interrupted: watch::Sender<bool>,
}

impl LoginInterruption {
    pub(super) fn new() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(false)),
            interrupted: watch::Sender::new(false),
        }
    }

    pub(super) fn cancel_if_active(&self) -> bool {
        if !self.active.load(Ordering::SeqCst) {
            return false;
        }
        self.interrupted.send_replace(true);
        true
    }
}

pub(super) async fn register(
    runtime: &mut BuiltinRuntime,
    extension: PlatformLoginExtension,
    interruption: &LoginInterruption,
) -> io::Result<()> {
    let id = PluginId::from(PLATFORM_LOGIN_GROUP_ID);
    let host = PlatformLoginHost {
        loader: runtime.plugin_host().await?,
        extension,
        active: interruption.active.clone(),
    };
    let backend = PlatformLoginCommands::new(host, interruption.interrupted.subscribe());
    runtime
        .mount(
            id.clone(),
            PlatformLoginCommandGroupPlugin,
            Arc::new(CommandGroupService::new(backend)),
        )
        .await?;
    if runtime.settled_state(&id).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "platform login command group did not activate",
        ));
    }
    Ok(())
}

struct PlatformLoginHost {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    extension: PlatformLoginExtension,
    active: Arc<AtomicBool>,
}

impl LoginCommandHost for PlatformLoginHost {
    type Endpoint = PlatformLoginCommandClient;
    type Mount = PlatformLoginMountHandle;

    async fn open(
        &self,
        root: &Context,
        LoginMountOptions {
            data_dir,
            profile,
            allow_offline,
        }: LoginMountOptions,
    ) -> io::Result<(Self::Endpoint, Self::Mount)> {
        self.active.store(true, Ordering::SeqCst);
        let explicit_yaml = match profile {
            Some(path) => Some(
                tokio::task::spawn_blocking(move || read_explicit_profile(&path))
                    .await
                    .map_err(io::Error::other)??,
            ),
            None => None,
        };
        let (mut policy, probe_timeout, data_dir, lock) = tokio::task::spawn_blocking(move || {
            let data_dir = match data_dir {
                Some(data_dir) => std::path::absolute(data_dir)?,
                None => super::resident_data_dir::default_data_dir()?,
            };
            let lock = lock_data_dir(&data_dir).map_err(|error| {
                if error.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "platform login data directory is already in use",
                    )
                } else {
                    error
                }
            })?;
            let (policy, probe_timeout) =
                resolve_platform_login_policy(&data_dir, explicit_yaml.as_deref())?;
            Ok::<_, io::Error>((policy, probe_timeout, data_dir, Arc::new(lock)))
        })
        .await
        .map_err(io::Error::other)??;
        // Local status and logout remain available if the selected backend is offline.
        if allow_offline {
            policy.mode = PlatformLoginMode::Optional;
        }
        let commands = PlatformLoginCommandBinding::default();
        let mount = mount_platform_login(
            self.loader.clone(),
            root,
            &data_dir,
            lock,
            &policy,
            probe_timeout,
            self.extension.clone(),
            Some(commands.clone()),
        )
        .await?;
        match commands.client(root) {
            Ok(endpoint) => Ok((endpoint, PlatformLoginMountHandle(mount))),
            Err(error) => {
                let _ = mount.close().await;
                Err(io::Error::other(error))
            }
        }
    }
}

struct PlatformLoginMountHandle(PlatformLoginMount);

impl LoginCommandMount for PlatformLoginMountHandle {
    async fn close(self) -> io::Result<()> {
        self.0.close().await
    }
}

fn read_explicit_profile(path: &Path) -> io::Result<String> {
    let invalid_type = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "profile must be a regular file",
        )
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        // Follow symlinks to ordinary files without waiting on a FIFO writer.
        options.custom_flags((OFlags::NONBLOCK | OFlags::NOCTTY).bits() as i32);
    }
    let mut file = options.open(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};
        // SAFETY: The opened File keeps this handle valid during the call.
        if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
            return Err(invalid_type());
        }
    }
    if !file.metadata()?.is_file() {
        return Err(invalid_type());
    }
    let mut yaml = String::new();
    file.read_to_string(&mut yaml)?;
    Ok(yaml)
}
