//! 信任状态的持久化：读写用户主目录下的全局状态文件，只改动 `projects` 下对应目录的条目。
//!
//! 这个文件还有其他模块在写，因此更新时先读出完整文档，只修改目标字段，再原子写回。

use super::{ACCEPTED_FIELD, TrustScope};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

/// 串行化进程内对全局状态文件的信任写入。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 全局状态文件的路径。正常情况下是用户主目录下的 `.cac.json`。
pub(crate) fn default_state_file() -> PathBuf {
    std::env::home_dir()
        .or_else(|| {
            crate::env_access::ENVIRONMENT
                .var_os("USERPROFILE")
                .or_else(|| crate::env_access::ENVIRONMENT.var_os("HOME"))
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cac.json")
}

impl super::super::workspace::TrustStore {
    /// 目录或它的任一上级目录是否已标记为信任。
    pub(crate) async fn is_trusted(&self, scope: &TrustScope) -> Result<bool, ()> {
        let path = self.path.clone();
        let scope = scope.clone();
        tokio::task::spawn_blocking(move || {
            let document = read(&path)?;
            for ancestor in scope.root.ancestors() {
                let key = ancestor.to_string_lossy().replace('\\', "/");
                if document["projects"][&key][ACCEPTED_FIELD].as_bool() == Some(true) {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
        .map_err(|_| ())?
    }

    /// 在锁内读取文档、修改 `projects`，文档有变化时写回。
    pub(crate) async fn update(
        &self,
        apply: impl FnOnce(&mut Value) -> bool + Send + 'static,
    ) -> Result<(), ()> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = WRITE_LOCK.lock().map_err(|_| ())?;
            let mut document = read(&path)?;
            // `projects` 不存在时先建立，其他顶层字段原样保留。
            let projects = document
                .as_object_mut()
                .ok_or(())?
                .entry("projects")
                .or_insert_with(|| Value::Object(Default::default()));
            if !projects.is_object() {
                return Err(());
            }
            let changed = apply(projects);
            if !changed {
                return Ok(());
            }
            write(&path, &document)
        })
        .await
        .map_err(|_| ())?
    }
}

fn read(path: &Path) -> Result<Value, ()> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(Default::default()));
        }
        Err(_) => return Err(()),
    };
    let document: Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
    // 文件顶层必须是对象，否则无法安全地保留其他模块写入的字段。
    document.is_object().then_some(document).ok_or(())
}

/// 先写入同目录下的临时文件，再替换目标文件，避免中途失败留下不完整的文档。
fn write(path: &Path, document: &Value) -> Result<(), ()> {
    let mut text = serde_json::to_string_pretty(document).map_err(|_| ())?;
    text.push('\n');
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temporary, text.as_bytes()).map_err(|_| ())?;
    if std::fs::rename(&temporary, path).is_err() {
        let _ = std::fs::remove_file(&temporary);
        return Err(());
    }
    Ok(())
}
