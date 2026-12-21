//! 宿主作用域目录；独立于 SSE，在业务插件启动前建立公开发布的归属。

use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::sse_event::EventRegistration;
use core_runtime_services::event_scopes::{
    EventOrigin, EventScopeBinding, EventScopeRegistry, EventScopesService, ScopeObserver,
    SessionVisibility, normalize_workspace,
};
use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct EventScopesPlugin;

impl Plugin for EventScopesPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        EventScopesService::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        let registry = Arc::new(EventScopeDirectory::new(context.context().root())?);
        let retired = registry.clone();
        context
            .defer("effect", move || async move {
                tokio::task::spawn_blocking(move || retired.close())
                    .await
                    .map_err(std::io::Error::other)?;
                Ok::<(), std::io::Error>(())
            })
            .map_err(std::io::Error::other)?;
        context
            .provide(Arc::new(EventScopesService(registry)))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

struct Workspace {
    binding: EventScopeBinding,
    installed: HashSet<u64>,
    pending: usize,
    failures: HashMap<u64, String>,
}

#[derive(Default)]
struct State {
    workspaces: HashMap<String, Workspace>,
    sessions: HashMap<String, EventScopeBinding>,
    observers: HashMap<u64, ScopeObserver>,
    next_observer: u64,
}

pub struct EventScopeDirectory {
    root: Context,
    process: EventScopeBinding,
    state: Arc<(Mutex<State>, Condvar)>,
    closed: AtomicBool,
}

impl EventScopeDirectory {
    pub fn new(root: Context) -> std::io::Result<Self> {
        let namespace = root.new_event_namespace();
        let process = EventScopeBinding::new(
            root.with_event_namespace(namespace)
                .map_err(std::io::Error::other)?
                .with_child_event_scope(),
            namespace,
            EventOrigin::default(),
        );
        Ok(Self {
            root,
            process,
            state: Arc::default(),
            closed: AtomicBool::new(false),
        })
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let bindings = {
            let mut state = self
                .state
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut bindings: Vec<_> = state.sessions.drain().map(|(_, binding)| binding).collect();
            bindings.extend(
                state
                    .workspaces
                    .drain()
                    .map(|(_, workspace)| workspace.binding),
            );
            bindings.push(self.process.clone());
            state.observers.clear();
            bindings
        };
        self.state.1.notify_all();
        for binding in bindings {
            binding.close();
        }
    }

    fn install(&self, key: &str) -> Result<EventScopeBinding, String> {
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err("event scopes have retired".into());
            }
            let (lock, changed) = &*self.state;
            let (binding, callbacks) = {
                let mut state = lock.lock().unwrap_or_else(|error| error.into_inner());
                let observers = state.observers.clone();
                let workspace = state
                    .workspaces
                    .get_mut(key)
                    .ok_or("workspace unavailable")?;
                if let Some(error) = workspace.failures.values().next() {
                    return Err(error.clone());
                }
                let callbacks: Vec<_> = observers
                    .into_iter()
                    .filter(|(id, _)| workspace.installed.insert(*id))
                    .collect();
                workspace.pending += callbacks.len();
                if callbacks.is_empty() {
                    if workspace.pending == 0 {
                        return Ok(workspace.binding.clone());
                    }
                    drop(
                        changed
                            .wait(state)
                            .unwrap_or_else(|error| error.into_inner()),
                    );
                    continue;
                }
                (workspace.binding.clone(), callbacks)
            };
            for (id, callback) in callbacks {
                let result = catch_unwind(AssertUnwindSafe(|| callback(binding.clone())))
                    .unwrap_or_else(|_| Err("scope observer panicked".into()));
                let mut state = lock.lock().unwrap_or_else(|error| error.into_inner());
                let registered = state.observers.contains_key(&id);
                let workspace = state
                    .workspaces
                    .get_mut(key)
                    .ok_or("workspace unavailable")?;
                workspace.pending -= 1;
                if registered && let Err(error) = result {
                    workspace.failures.insert(id, error);
                }
                changed.notify_all();
            }
        }
    }
}

impl EventScopeRegistry for EventScopeDirectory {
    fn process(&self) -> EventScopeBinding {
        self.process.clone()
    }

    fn workspace(&self, workspace: &str) -> Result<EventScopeBinding, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("event scopes have retired".into());
        }
        let key = normalize_workspace(workspace)?;
        {
            let mut state = self
                .state
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if !state.workspaces.contains_key(&key) {
                let namespace = self.root.new_event_namespace();
                let context = self
                    .root
                    .with_event_namespace(namespace)
                    .map_err(|error| error.to_string())?
                    .with_child_event_scope();
                state.workspaces.insert(
                    key.clone(),
                    Workspace {
                        binding: EventScopeBinding::new(
                            context,
                            namespace,
                            EventOrigin {
                                workspace: Some(key.clone()),
                                ..Default::default()
                            },
                        ),
                        installed: HashSet::new(),
                        pending: 0,
                        failures: HashMap::new(),
                    },
                );
            }
        }
        self.install(&key)
    }

    fn bind_session(
        &self,
        session: &str,
        workspace: &str,
        generation: u64,
        visibility: SessionVisibility,
    ) -> Result<EventScopeBinding, String> {
        if session.is_empty() {
            return Err("session identity is required".into());
        }
        let workspace = self.workspace(workspace)?;
        let mut state = self
            .state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return Err("event scopes have retired".into());
        }
        if let Some(existing) = state.sessions.get(session) {
            if existing.origin().session_generation > Some(generation) {
                return Err("session generation has retired".into());
            }
            if existing.origin().session_generation == Some(generation) {
                if existing.origin().workspace != workspace.origin().workspace {
                    return Err("session workspace binding cannot change implicitly".into());
                }
                // 可见性是会话级事实：同一代次内不允许被另一个调用方改写。
                if existing.visibility() != visibility {
                    return Err("session visibility binding cannot change implicitly".into());
                }
                return Ok(existing.clone());
            }
        }
        let binding = workspace
            .session(session.to_owned(), generation)
            .with_visibility(visibility);
        let previous = state.sessions.insert(session.to_owned(), binding.clone());
        drop(state);
        // 旧会话的延迟任务必须失效，关闭时不持注册表锁，避免监听方回查造成死锁。
        if let Some(previous) = previous {
            previous.close();
        }
        Ok(binding)
    }

    fn sessions_in_workspace(&self, workspace: &str) -> Vec<String> {
        let Ok(workspace) = normalize_workspace(workspace) else {
            return Vec::new();
        };
        self.state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .sessions
            .iter()
            .filter(|(_, binding)| {
                binding.origin().workspace.as_deref() == Some(workspace.as_str())
            })
            .map(|(session, _)| session.clone())
            .collect()
    }

    fn session(&self, session: &str) -> Option<EventScopeBinding> {
        self.state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .sessions
            .get(session)
            .cloned()
    }

    fn release_session(&self, session: &str, generation: u64) {
        let mut state = self
            .state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // 失败创建或旧代次删除的收尾不能关闭同 ID 的新会话。
        let binding = if state
            .sessions
            .get(session)
            .is_some_and(|binding| binding.origin().session_generation == Some(generation))
        {
            state.sessions.remove(session)
        } else {
            None
        };
        drop(state);
        if let Some(binding) = binding {
            binding.close();
        }
    }

    fn observe(&self, observer: ScopeObserver) -> Result<EventRegistration, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("event scopes have retired".into());
        }
        catch_unwind(AssertUnwindSafe(|| observer(self.process())))
            .unwrap_or_else(|_| Err("scope observer panicked".into()))?;
        let (id, workspaces) = {
            let mut state = self
                .state
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.next_observer += 1;
            let id = state.next_observer;
            state.observers.insert(id, observer);
            (id, state.workspaces.keys().cloned().collect::<Vec<_>>())
        };
        let state = Arc::downgrade(&self.state);
        let registration = EventRegistration::new(move || {
            if let Some(state) = state.upgrade() {
                let mut registry = state.0.lock().unwrap_or_else(|error| error.into_inner());
                registry.observers.remove(&id);
                for workspace in registry.workspaces.values_mut() {
                    workspace.installed.remove(&id);
                    workspace.failures.remove(&id);
                }
                state.1.notify_all();
            }
        });
        for workspace in workspaces {
            self.install(&workspace)?;
        }
        Ok(registration)
    }
}
