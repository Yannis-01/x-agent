//! 业务插件的状态：按工作目录缓存的沙箱配置。
//!
//! 状态只在内存里，随插件这一代的结束而丢弃。

use crate::settings::SandboxSettings;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{ConfigRead, WorkspaceBinding};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// 按工作目录缓存沙箱配置。
///
/// 缓存里没有某个工作目录的配置时，通过配置模块读取一次并写入缓存；
/// 收到配置变更通知后清空，下次调用重新读取。
pub struct SettingsCache {
    entries: Mutex<HashMap<PathBuf, Arc<SandboxSettings>>>,
    reader: Option<SettingsProvider>,
    fallback: Arc<SandboxSettings>,
}

impl SettingsCache {
    /// `reader` 是配置模块的服务；没有挂载配置模块时一直使用 `fallback`。
    pub fn new(reader: Option<SettingsProvider>, fallback: SandboxSettings) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            reader,
            fallback: Arc::new(fallback),
        }
    }

    /// 这个工作目录的沙箱配置。
    pub async fn get(&self, directory: &Path) -> Result<Arc<SandboxSettings>, String> {
        if let Some(settings) = self.entries.lock().expect("sandbox settings cache poisoned").get(directory) {
            return Ok(Arc::clone(settings));
        }
        let settings = match &self.reader {
            None => Arc::clone(&self.fallback),
            Some(reader) => Arc::new(read(reader, directory).await?),
        };
        self.entries
            .lock()
            .expect("sandbox settings cache poisoned")
            .insert(directory.to_path_buf(), Arc::clone(&settings));
        Ok(settings)
    }

    /// 丢弃全部缓存，下次调用重新读取。
    pub fn refresh(&self) {
        self.entries
            .lock()
            .expect("sandbox settings cache poisoned")
            .clear();
    }
}

async fn read(reader: &SettingsProvider, directory: &Path) -> Result<SandboxSettings, String> {
    let workspace = reader
        .bind_workspace(WorkspaceBinding {
            root: directory.to_path_buf(),
            directory: directory.to_path_buf(),
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .map_err(|error| error.to_string())?;
    let read = reader
        .read_config(&workspace, None)
        .await
        .map_err(|error| error.to_string())?;
    let ConfigRead::Workspace(view) = read else {
        return Ok(SandboxSettings::default());
    };
    let effective = serde_json::to_value(&view.effective).map_err(|error| error.to_string())?;
    let settings = SandboxSettings::from_effective(&effective);
    settings.validate().map_err(|error| error.to_string())?;
    Ok(settings)
}

/// 正在处理的调用；数量有上限，插件停止时等待它们结束。
pub struct InFlightCalls {
    state: Arc<Mutex<InFlightState>>,
    limit: usize,
    idle: tokio::sync::Notify,
}

#[derive(Default)]
struct InFlightState {
    closed: bool,
    active: usize,
}

/// 一次已被接纳的调用；它被丢弃时登记为结束。前台命令在沙箱里运行的
/// 整段时间都持有它。
pub struct InFlightPermit {
    state: Arc<Mutex<InFlightState>>,
    calls: Arc<InFlightCalls>,
}

impl InFlightCalls {
    /// `limit` 是同时处理的调用上限。
    pub fn new(limit: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(InFlightState::default())),
            limit: limit.max(1),
            idle: tokio::sync::Notify::new(),
        }
    }

    /// 接纳一次调用。插件已停止或调用已满时拒绝，不排队。
    pub fn admit(self: &Arc<Self>) -> Option<InFlightPermit> {
        let mut state = self.state.lock().expect("sandbox in-flight calls poisoned");
        if state.closed || state.active >= self.limit {
            return None;
        }
        state.active += 1;
        Some(InFlightPermit {
            state: Arc::clone(&self.state),
            calls: Arc::clone(self),
        })
    }

    /// 停止接纳新的调用，并等待在途调用结束。
    pub async fn retire(&self) {
        {
            let mut state = self.state.lock().expect("sandbox in-flight calls poisoned");
            state.closed = true;
        }
        loop {
            let notified = self.idle.notified();
            {
                let state = self.state.lock().expect("sandbox in-flight calls poisoned");
                if state.active == 0 {
                    return;
                }
            }
            notified.await;
        }
    }
}

impl Drop for InFlightPermit {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .expect("sandbox in-flight calls poisoned");
        state.active -= 1;
        if state.active == 0 {
            self.calls.idle.notify_waiters();
        }
    }
}