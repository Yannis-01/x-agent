//! 本机用户服务的状态文件，供 CLI 和独立启动器读取。

use crate::valid_release_version;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const PRODUCT_VERSION: &str = match option_env!("CODEAGENT3_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
const STATUS_NAME: &str = "service-status.json";
const MAX_STATUS_BYTES: u64 = 8 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ServiceState {
    Ready,
    Stopped,
    StartupFailed,
    Maintenance,
}

/// 每种原因有固定状态及提示，禁止把运行错误和用户输入直接写入状态文件。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    Ready,
    Stopped,
    InvalidConfiguration,
    InvalidCredential,
    StorageUnavailable,
    RuntimeUnavailable,
    ListenerUnavailable,
    RecoveryRequiresAttention,
    RuntimeStorageFault,
    ShutdownFailed,
    OperatorMaintenance,
    OperatorMaintenanceCompleted,
    BuiltinPersistenceUnavailable,
}

impl ReasonCode {
    fn state(self) -> ServiceState {
        match self {
            Self::Ready | Self::OperatorMaintenanceCompleted => ServiceState::Ready,
            Self::Stopped => ServiceState::Stopped,
            Self::RecoveryRequiresAttention
            | Self::RuntimeStorageFault
            | Self::ShutdownFailed
            | Self::OperatorMaintenance
            | Self::BuiltinPersistenceUnavailable => ServiceState::Maintenance,
            Self::InvalidConfiguration
            | Self::InvalidCredential
            | Self::StorageUnavailable
            | Self::RuntimeUnavailable
            | Self::ListenerUnavailable => ServiceState::StartupFailed,
        }
    }

    fn remediation(self) -> &'static str {
        match self {
            Self::Ready | Self::OperatorMaintenanceCompleted => "",
            Self::Stopped => "通过已安装的本机启动器启动服务。",
            Self::InvalidConfiguration => "检查服务配置，修正后重新启动。",
            Self::InvalidCredential => "通过本机启动器重新获取凭据后启动。",
            Self::StorageUnavailable => "检查数据目录权限及存储状态。",
            Self::RuntimeUnavailable => "检查可信内建插件和运行时状态。",
            Self::ListenerUnavailable => "检查回环端口是否可用，然后重新启动。",
            Self::RecoveryRequiresAttention => "在维护模式下检查恢复报告。",
            Self::RuntimeStorageFault => {
                "检查主库完整性、数据磁盘容量和迁移索引后，再重新启动服务。"
            }
            Self::ShutdownFailed => "检查最终快照和资源释放结果。",
            Self::OperatorMaintenance => "完成维护工作后，通过可信启动器检查并退出维护。",
            Self::BuiltinPersistenceUnavailable => {
                "使用 builtin-persistence status 或 builtin-plugin 查询离线状态，并核对主库。"
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ServiceStatus {
    pub state: ServiceState,
    pub reason_code: ReasonCode,
    /// UTC Unix 秒，避免本地时区变化影响状态对比。
    pub occurred_at: u64,
    pub server_version: String,
    pub last_successful_start: Option<u64>,
    #[serde(skip_deserializing)]
    pub remediation: String,
}

pub struct StatusFile {
    path: PathBuf,
}

impl StatusFile {
    /// 调用方传入当前用户的专用数据目录。Windows 文件继承该目录的 ACL。
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(STATUS_NAME),
        }
    }

    pub fn read(&self) -> io::Result<Option<ServiceStatus>> {
        let Some(file) = self.open_existing()? else {
            return Ok(None);
        };
        let mut json = Vec::new();
        file.take(MAX_STATUS_BYTES + 1).read_to_end(&mut json)?;
        if json.len() as u64 > MAX_STATUS_BYTES {
            return Err(invalid_data());
        }
        let mut status: ServiceStatus =
            serde_json::from_slice(&json).map_err(|_| invalid_data())?;
        if status.state != status.reason_code.state()
            // 只有进程启动写入新的启动时间。退出人工维护保留旧值。
            || (status.reason_code == ReasonCode::Ready
                && status.last_successful_start != Some(status.occurred_at))
            || !valid_release_version(&status.server_version)
        {
            return Err(invalid_data());
        }
        // 固定提示在读取时重建，避免历史状态文件携带未经脱敏的消息。
        status.remediation = status.reason_code.remediation().to_owned();
        Ok(Some(status))
    }

    /// 写入方在持有服务实例锁时调用，避免两个实例覆盖彼此的启动历史。
    pub fn publish(&self, reason: ReasonCode) -> io::Result<ServiceStatus> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        self.publish_at(reason, timestamp)
    }

    fn publish_at(&self, reason: ReasonCode, occurred_at: u64) -> io::Result<ServiceStatus> {
        let last_successful_start = if reason == ReasonCode::Ready {
            Some(occurred_at)
        } else {
            match self.read() {
                Ok(previous) => previous.and_then(|status| status.last_successful_start),
                // 损坏或来源不可信的历史文件不阻止发布新的安全状态。
                Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
                Err(error) => return Err(error),
            }
        };
        let status = ServiceStatus {
            state: reason.state(),
            reason_code: reason,
            occurred_at,
            server_version: PRODUCT_VERSION.to_owned(),
            last_successful_start,
            remediation: reason.remediation().to_owned(),
        };
        self.write(&status)?;
        Ok(status)
    }

    pub fn restore(&self, status: &ServiceStatus) -> io::Result<()> {
        self.write(status)
    }

    pub fn clear(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        sync_private_file_parent(&self.path)
    }

    fn open_existing(&self) -> io::Result<Option<File>> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(invalid_data());
        }
        // 挂载更新路由前会清除首次启动提前发布的记录。读取方在取得元数据之后
        // 遇到删除，应把这次读取视为无记录，而不是向调用方传播 NotFound。
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(invalid_data());
            }
        }
        Ok(Some(file))
    }

    fn write(&self, status: &ServiceStatus) -> io::Result<()> {
        write_private_file(&self.path, ".service-status-", &serde_json::to_vec(status)?)
    }
}

/// 同目录暂存并同步后原子替换，本机状态文件沿用相同的权限和发布语义。
#[doc(hidden)]
pub fn write_private_file(path: &Path, prefix: &str, contents: &[u8]) -> io::Result<()> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    let owner_permissions = {
        use std::os::unix::fs::PermissionsExt;

        let permissions = fs::Permissions::from_mode(0o600);
        builder.permissions(permissions.clone());
        permissions
    };
    let mut staging = builder.tempfile_in(parent_directory(path))?;
    #[cfg(unix)]
    staging.as_file().set_permissions(owner_permissions)?;
    staging.write_all(contents)?;
    staging.write_all(b"\n")?;
    staging.as_file().sync_all()?;
    replace_status_file(staging, path)?;
    sync_private_file_parent(path)
}

#[doc(hidden)]
pub fn sync_private_file_parent(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(parent_directory(_path))?.sync_all()?;
    Ok(())
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[cfg(not(windows))]
fn replace_status_file(staging: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    staging
        .persist(path)
        .map(|_| ())
        .map_err(|error| error.error)
}

#[cfg(windows)]
fn replace_status_file(mut staging: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    use std::{os::windows::ffi::OsStrExt, thread, time::Duration};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NORMAL, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        SetFileAttributesW,
    };

    let source: Vec<u16> = staging
        .path()
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let target: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // 发布阶段沿用暂存文件继承的目录权限，同时移除临时文件属性。
    // 两个路径都以零终止，且在 Windows 调用期间保持有效。
    if unsafe { SetFileAttributesW(source.as_ptr(), FILE_ATTRIBUTE_NORMAL) } == 0 {
        return Err(io::Error::last_os_error());
    }

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;

    // Windows 原子替换可能与仍持有旧版本的读取方冲突。保留完整的暂存文件，
    // 最多重试四次。持续的访问错误原样返回，旧状态始终留在原路径。
    let mut delays_ms = [1, 4, 16, 40].into_iter();
    loop {
        // 同目录替换，不允许跨卷复制。返回成功前要求系统完成发布写入。
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                target.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } != 0
        {
            staging.disable_cleanup(true);
            return Ok(());
        }
        let error = io::Error::last_os_error();
        let retryable = matches!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        );
        let Some(delay_ms) = delays_ms.next().filter(|_| retryable) else {
            return Err(error);
        };
        thread::sleep(Duration::from_millis(delay_ms));
    }
}

fn invalid_data() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid service status file")
}

#[cfg(test)]
#[path = "../tests/unit/status_file/tests.rs"]
mod tests;
