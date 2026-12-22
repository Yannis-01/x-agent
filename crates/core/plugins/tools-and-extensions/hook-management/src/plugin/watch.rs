//! FileChanged 自建监听：基于 infrastructure/fs 的 watch 订阅，hook-management 自管
//! watchPaths → 订阅 → 失效回调跑 FileChanged hook → 出参 watchPaths 再同步。
use crate::hooks::HooksHandle;
use context_management_contracts::session::SessionClosedPayload;
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ServiceRef};
use core_contracts::CancellationToken;
use fs_contracts::{FsTarget, FsTargetKey, FsWatchCallback};
use hook_management_contracts::ExecuteCodeAgentHookRequest;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Entry {
    _handle: fs_contracts::FsWatchHandle,
    token: CancellationToken,
    /// Last observed existence, used to distinguish add/change/unlink.
    existed: bool,
}

/// 按 (session, path) 管理订阅；失效回调跑 FileChanged hook。
pub(super) struct WatchRegistry {
    ctx: PluginRunContext,
    entries: Mutex<HashMap<(String, PathBuf), Entry>>,
    tx: tokio::sync::mpsc::UnboundedSender<(String, PathBuf)>,
}

impl WatchRegistry {
    pub(super) fn new(
        ctx: PluginRunContext,
        tx: tokio::sync::mpsc::UnboundedSender<(String, PathBuf)>,
    ) -> Self {
        Self {
            ctx,
            entries: Mutex::new(HashMap::new()),
            tx,
        }
    }

    /// 同步某会话的订阅集合：新增路径订阅、移除路径关闭。
    pub(super) async fn sync(self: &Arc<Self>, session: &str, paths: &[String]) {
        // fs 服务可能晚于本插件挂载。lease_visible 按次解析且保留代次 pin，
        // 避免 optional 注入触发本插件重新 apply 并退役旧引擎。
        let Ok(fs) = self
            .ctx
            .context()
            .lease_visible::<fs_contracts::services::file_system::FileSystemService>()
        else {
            return;
        };
        let wanted: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let (stale, missing): (Vec<(String, PathBuf)>, Vec<PathBuf>) = {
            let entries = self.entries.lock().unwrap();
            let stale = entries
                .keys()
                .filter(|(s, p)| s == session && !wanted.contains(p))
                .cloned()
                .collect();
            let missing = wanted
                .iter()
                .filter(|p| !entries.contains_key(&(session.to_owned(), (*p).clone())))
                .cloned()
                .collect();
            (stale, missing)
        };
        for key in stale {
            self.remove(&key);
        }
        for path in missing {
            let key = (session.to_owned(), path.clone());
            let token = CancellationToken::new();
            let watch_token = token.clone();
            let session_owned = session.to_owned();
            let path_owned = path.clone();
            let tx = self.tx.clone();
            let changed: FsWatchCallback = Arc::new(move |_outcome| {
                let session = session_owned.clone();
                let path = path_owned.clone();
                let _ = tx.send((session, path));
            });
            let target = FsTarget::new(FsTargetKey::new(path.clone()), path.clone());
            let handle = fs
                .call_async(move |fs| {
                    let target = target.clone();
                    let token = watch_token.clone();
                    let changed = changed.clone();
                    async move { fs.watch(&target, changed, &token).await }
                })
                .await;
            if let Ok(handle) = handle {
                self.entries.lock().unwrap().insert(
                    key,
                    Entry {
                        _handle: handle,
                        token,
                        existed: path.exists(),
                    },
                );
            }
        }
    }

    fn remove(&self, key: &(String, PathBuf)) {
        if let Some(entry) = self.entries.lock().unwrap().remove(key) {
            entry.token.cancel();
        }
    }

    /// Convert the watcher's existence-free callback into Claude's event kind.
    pub(super) fn observed_event(&self, session: &str, path: &std::path::Path) -> &'static str {
        let exists = path.exists();
        let previous = {
            let mut entries = self.entries.lock().unwrap();
            match entries.get_mut(&(session.to_owned(), path.to_path_buf())) {
                Some(entry) => {
                    let previous = entry.existed;
                    entry.existed = exists;
                    previous
                }
                None => exists,
            }
        };
        classify_file_event(previous, exists)
    }

    /// 会话结束关闭其全部订阅。
    pub(super) fn drop_session(&self, session: &str) {
        let keys: Vec<(String, PathBuf)> = self
            .entries
            .lock()
            .unwrap()
            .keys()
            .filter(|(s, _)| s == session)
            .cloned()
            .collect();
        for key in keys {
            self.remove(&key);
        }
    }
}

fn classify_file_event(previous_existed: bool, exists: bool) -> &'static str {
    match (previous_existed, exists) {
        (false, true) => "add",
        (_, false) => "unlink",
        _ => "change",
    }
}

pub(super) fn register(
    ctx: &PluginRunContext,
    engine: &HooksHandle,
    _sessions: Option<ServiceRef<SessionService>>,
    registry: Arc<WatchRegistry>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<(String, PathBuf)>,
) -> std::io::Result<()> {
    // 失效回调经 channel 交给独立 current-thread worker：call_async 的 future 非 Send，
    // 不能进 tokio::spawn；worker 内 block_on 不要求 Send。
    let worker_engine = engine.clone();
    let worker_registry = Arc::clone(&registry);
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("watch worker runtime");
        runtime.block_on(async move {
            while let Some((session, path)) = rx.recv().await {
                let event = worker_registry.observed_event(&session, &path);
                // hook 配置按会话 cwd 解析；被改文件路径只作为入参 file_path。
                let cwd = worker_engine
                    .0
                    .session_cwd(&session)
                    .unwrap_or_else(|| path.parent().unwrap_or(&path).to_path_buf());
                let request = ExecuteCodeAgentHookRequest {
                    invocation_id: None,
                    recheck: None,
                    hook_name: "FileChanged".into(),
                    cwd: cwd.clone(),
                    session_id: session.clone(),
                    input: json!({ "file_path": path, "event": event }),
                    managed: false,
                    decision_only: false,
                    budget: Duration::from_secs(10),
                    non_interactive: true,
                };
                let batch = super::event_result(&worker_engine, request.clone()).await;
                if worker_engine
                    .0
                    .deliver_notification(&request, batch.clone())
                    .await
                    .is_err()
                {
                    agent_telemetry::event!(Warn, "hook.notification_delivery_failed");
                    tracing::warn!("hook.notification_delivery_failed");
                }
                worker_engine.0.hook_contexts.record(
                    &session,
                    "FileChanged",
                    &batch.additional_contexts,
                );
                let paths: Vec<String> = batch
                    .results
                    .iter()
                    .filter_map(|r| r.effects.watch_paths.clone())
                    .flatten()
                    .collect();
                // watch 集合 = 静态 matcher 路径 + 动态 watchPaths；始终同步以保留静态路径。
                let mut wanted = worker_engine.0.file_changed_static_paths(&session, &cwd);
                wanted.extend(paths);
                worker_registry.sync(&session, &wanted).await;
            }
        });
    });
    ctx.on(Listener::<SessionClosedEvent>::observer(
        move |_, envelope: EventEnvelope<SessionClosedPayload>| {
            let registry = Arc::clone(&registry);
            async move {
                registry.drop_session(envelope.session_id().as_str());
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))
        .map_err(std::io::Error::other)?;
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/watch.rs"]
mod tests;
