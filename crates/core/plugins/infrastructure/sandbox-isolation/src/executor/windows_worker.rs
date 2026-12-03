//! Windows Worker 独立进程隔离。

mod process;
mod security;

use self::{
    process::{Child, wide},
    security::{AccessPolicy, AppContainerProfile, ContainerSid, current_user, local_app_data},
};
use crate::executor::worker_termination::TerminationReport;
use core_runtime_services::worker_host::rpc::LocalWorkerIo;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Storage::FileSystem::CreateDirectoryW,
    System::{Pipes::GetNamedPipeClientProcessId, SystemInformation::GetSystemWindowsDirectoryW},
};

pub(super) struct PreparedWorker {
    pipe: NamedPipeServer,
    outbound: Option<NamedPipeServer>,
    lifetime: WorkerLifetime,
}

pub(super) struct GuestRpcListener {
    pipe: NamedPipeServer,
    process_id: u32,
}

impl GuestRpcListener {
    pub(super) async fn connect(self, duration: std::time::Duration) -> io::Result<LocalWorkerIo> {
        tokio::time::timeout(duration, self.pipe.connect())
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "Worker invocation pipe timed out")
            })??;
        verify_pipe_peer(&self.pipe, self.process_id)?;
        Ok(LocalWorkerIo::named_pipe(self.pipe))
    }
}

pub(super) struct WorkerLifetime {
    child: Child,
    _staging: Staging,
    _profile: AppContainerProfile,
    artifact_bytes: Option<u64>,
}

impl WorkerLifetime {
    pub(super) async fn wait(&mut self) -> io::Result<u32> {
        self.child.wait().await
    }

    pub(super) async fn terminate_and_wait(&mut self) -> io::Result<()> {
        self.child.terminate_and_wait().await
    }

    pub(super) fn resource_source(
        &self,
    ) -> Option<Arc<crate::executor::worker_resources::NativeProcess>> {
        Some(Arc::new(self.child.resource_source()))
    }

    pub(super) fn artifact_bytes(&self) -> Option<u64> {
        self.artifact_bytes
    }
}

impl PreparedWorker {
    pub(super) fn start<Permit>(
        root: &Path,
        artifact: &[u8],
        identity: &core_runtime_services::worker_host::rpc::WorkerRpcConfig,
        memory_limit: u64,
        enable_invocation: bool,
        acquire_creation_permit: impl FnOnce() -> io::Result<Permit>,
    ) -> io::Result<Self> {
        let id = random_hex::<16>()?;
        let container = ContainerSid::create(&id)?;
        let owner = current_user()?;
        let container_name = container.name()?;
        let staging = Staging::create(
            root,
            &id,
            &AccessPolicy::for_artifact(&owner, &container_name)?,
        )?;
        let executable = staging.directory.join("worker.exe");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&executable)?;
        file.write_all(artifact)?;
        file.sync_all()?;
        let artifact_bytes = file.metadata().map(|item| item.len()).ok();
        drop(file);

        let pipe_path = format!("\\\\.\\pipe\\codeagent-worker-{id}");
        let access = AccessPolicy::for_pipe(&owner, &container_name)?;
        let pipe = private_pipe(&pipe_path, &access)?;
        let outbound_path = format!("{pipe_path}-invoke");
        let outbound = enable_invocation
            .then(|| private_pipe(&outbound_path, &access))
            .transpose()?;
        let nonce = hex::encode(&identity.launch_nonce);
        let system_root = system_root()?;
        let local_app_data = local_app_data()?;
        let mut entries: Vec<(&str, &str)> = vec![
            ("CODEAGENT_WORKER_PIPE", &pipe_path),
            ("CODEAGENT_WORKER_NONCE", &nonce),
            ("CODEAGENT_WORKER_PLUGIN_ID", &identity.plugin_id),
            ("CODEAGENT_WORKER_PLUGIN_VERSION", &identity.plugin_version),
            ("CODEAGENT_WORKER_HOST_API_RANGE", &identity.host_api_range),
            (
                "CODEAGENT_WORKER_PROTOCOL_VERSION",
                &identity.protocol_version,
            ),
            (
                "CODEAGENT_WORKER_CAPABILITY_DIGEST",
                &identity.capability_digest,
            ),
            ("SystemRoot", &system_root),
            ("LOCALAPPDATA", &local_app_data),
        ];
        if enable_invocation {
            entries.push(("CODEAGENT_WORKER_INVOKE_PIPE", &outbound_path));
        }
        let environment = build_environment(&entries)?;
        let child = Child::start(
            &executable,
            &staging.directory,
            &container,
            &environment,
            usize::try_from(memory_limit).map_err(io::Error::other)?,
            acquire_creation_permit,
        )?;
        Ok(Self {
            pipe,
            outbound,
            lifetime: WorkerLifetime {
                child,
                _staging: staging,
                _profile: container.into_profile(),
                artifact_bytes,
            },
        })
    }

    pub(super) async fn accept(
        self,
        stop: &mut tokio::sync::oneshot::Receiver<()>,
        timeout: std::time::Duration,
        report: Option<&mut TerminationReport>,
    ) -> io::Result<Option<(LocalWorkerIo, WorkerLifetime, Option<GuestRpcListener>)>> {
        let Self {
            pipe,
            outbound,
            mut lifetime,
        } = self;
        let accepted = async {
            tokio::select! {
                biased;
                _ = &mut *stop => return Ok(false),
                result = lifetime.wait() => {
                    let code = result?;
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("Worker exited before connecting (status {code:#010x})")));
                }
                connected = tokio::time::timeout(timeout, pipe.connect()) => {
                    connected.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker connection timed out"))??;
                }
            }
            verify_pipe_peer(&pipe, lifetime.child.id)?;
            Ok(true)
        }.await;
        if !matches!(accepted, Ok(true)) {
            let cleanup = lifetime.terminate_and_wait().await;
            if let Some(report) = report {
                report.record_release(&cleanup);
            }
            cleanup?;
            return accepted.map(|_| None);
        }
        let process_id = lifetime.child.id;
        let outbound = outbound.map(|pipe| GuestRpcListener { pipe, process_id });
        Ok(Some((LocalWorkerIo::named_pipe(pipe), lifetime, outbound)))
    }
}

fn private_pipe(path: &str, access: &AccessPolicy) -> io::Result<NamedPipeServer> {
    let mut attributes = access.attributes();
    // 两条管道各只允许一个受限本机实例，启动环境分别标记它们的方向。
    unsafe {
        ServerOptions::new()
            .reject_remote_clients(true)
            .first_pipe_instance(true)
            .max_instances(1)
            .create_with_security_attributes_raw(path, (&raw mut attributes).cast())
    }
}

fn verify_pipe_peer(pipe: &NamedPipeServer, process_id: u32) -> io::Result<()> {
    let mut peer = 0;
    if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut peer) } == 0
        || peer != process_id
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Worker peer identity mismatch",
        ));
    }
    Ok(())
}

pub(super) fn new_nonce() -> io::Result<Vec<u8>> {
    let mut nonce = vec![0; 32];
    getrandom::fill(&mut nonce).map_err(|_| io::Error::other("Worker nonce generation failed"))?;
    Ok(nonce)
}

fn random_hex<const N: usize>() -> io::Result<String> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)
        .map_err(|_| io::Error::other("Worker launch identity generation failed"))?;
    Ok(hex::encode(bytes))
}

fn build_environment(values: &[(&str, &str)]) -> io::Result<Vec<u16>> {
    let mut entries = values.to_vec();
    entries.sort_unstable_by_key(|(key, _)| key.to_ascii_uppercase());
    let mut environment = Vec::new();
    for (key, value) in entries {
        if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Worker launch environment",
            ));
        }
        environment.extend(key.encode_utf16());
        environment.push(u16::from(b'='));
        environment.extend(value.encode_utf16());
        environment.push(0);
    }
    if environment.is_empty() {
        environment.push(0);
    }
    environment.push(0);
    Ok(environment)
}

fn system_root() -> io::Result<String> {
    // Windows 加载器需要 SystemRoot。通过系统 API 取得，避免继承可写环境变量。
    let mut value = [0_u16; 260];
    let len =
        unsafe { GetSystemWindowsDirectoryW(value.as_mut_ptr(), value.len() as u32) } as usize;
    if len == 0 || len >= value.len() {
        return Err(io::Error::other("Windows system directory is unavailable"));
    }
    String::from_utf16(&value[..len]).map_err(io::Error::other)
}

struct Staging {
    directory: PathBuf,
}

impl Staging {
    fn create(root: &Path, id: &str, access: &AccessPolicy) -> io::Result<Self> {
        if !root.is_absolute() || !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Worker launch root must be an existing absolute directory",
            ));
        }
        let directory = root.canonicalize()?.join(format!("codeagent-worker-{id}"));
        let path = wide(directory.as_os_str());
        // 临时目录以专属 DACL 原子创建。插件不能修改其工件，也不能替换目录。
        let attributes = access.attributes();
        if unsafe { CreateDirectoryW(path.as_ptr(), &attributes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { directory })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.directory.join("worker.exe"));
        let _ = fs::remove_dir(&self.directory);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/executor/windows_worker/tests.rs"]
mod tests;
