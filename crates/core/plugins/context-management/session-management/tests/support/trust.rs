//! 信任读写替身：按配置判断目录是否受信任，可切换为「查询失败」，并记录查询与写入过的目录。
//!
//! 判定与真实工作区信任一致：受信任的目录包含它的全部子目录。

#![allow(dead_code)]

use codeagent_plugin_session_management::codeagent::workspace_trust::{
    DirectoryTrust, TrustUnavailable,
};
use context_management_contracts::BoxFuture;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 记录型信任替身。默认没有任何受信任目录，查询成功。
#[derive(Clone, Default)]
pub struct FakeDirectoryTrust {
    trusted: Arc<Mutex<Vec<PathBuf>>>,
    failing: Arc<AtomicBool>,
    queries: Arc<Mutex<Vec<PathBuf>>>,
    writes: Arc<Mutex<Vec<PathBuf>>>,
}

impl FakeDirectoryTrust {
    /// 没有任何受信任目录，查询成功。
    pub fn new() -> Self {
        Self::default()
    }

    /// 把目录标记为受信任；它的子目录随之受信任。
    pub fn trust(&self, directory: impl Into<PathBuf>) {
        let directory = directory.into();
        self.trusted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(directory);
    }

    /// 让之后的查询返回 [`TrustUnavailable`]。
    pub fn fail(&self) {
        self.failing.store(true, Ordering::SeqCst);
    }

    /// 被查询过的目录，按查询顺序。
    pub fn queries(&self) -> Vec<PathBuf> {
        self.queries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 经端口登记为受信任的目录，按写入顺序。
    pub fn writes(&self) -> Vec<PathBuf> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl DirectoryTrust for FakeDirectoryTrust {
    fn is_trusted<'a>(
        &'a self,
        directory: &'a Path,
    ) -> BoxFuture<'a, Result<bool, TrustUnavailable>> {
        let directory = directory.to_path_buf();
        self.queries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(directory.clone());
        let failing = self.failing.load(Ordering::SeqCst);
        let trusted = self
            .trusted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|root| directory.starts_with(root));
        Box::pin(async move {
            if failing {
                return Err(TrustUnavailable::new("workspace service unavailable"));
            }
            Ok(trusted)
        })
    }

    fn trust_directory<'a>(
        &'a self,
        directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TrustUnavailable>> {
        let directory = directory.to_path_buf();
        let failing = self.failing.load(Ordering::SeqCst);
        if !failing {
            self.writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(directory.clone());
            self.trusted
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(directory);
        }
        Box::pin(async move {
            if failing {
                return Err(TrustUnavailable::new("workspace service unavailable"));
            }
            Ok(())
        })
    }
}
