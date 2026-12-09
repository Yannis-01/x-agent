use crate::business::{CancelRequested, DemoFeedback, DemoOrigin};
use cordis_rs::{Context, DispatchError, EventNamespace, EventRouting, EventScope};
use std::{collections::HashMap, sync::Arc, sync::Mutex};

#[derive(Clone)]
pub struct ScopeNode {
    context: Context,
    namespace: Option<EventNamespace>,
    origin: DemoOrigin,
}

impl ScopeNode {
    fn child(&self, update: impl FnOnce(&mut DemoOrigin)) -> Self {
        let child = self.context.with_child_event_scope();
        let context = child.with_event_routing(EventRouting::TargetAndAncestors(
            child.event_scope().clone(),
        ));
        let mut origin = self.origin.clone();
        update(&mut origin);
        Self {
            context,
            namespace: self.namespace,
            origin,
        }
    }

    pub fn observation(&self, label: &'static str) -> ObservationPoint {
        ObservationPoint {
            label,
            namespace: self.namespace,
            scope: self.context.event_scope().clone(),
        }
    }
}

pub struct ObservationPoint {
    pub label: &'static str,
    pub namespace: Option<EventNamespace>,
    pub scope: EventScope,
}

pub struct ProcessScope {
    pub node: ScopeNode,
    workspaces: Mutex<HashMap<&'static str, WorkspaceScope>>,
}
#[derive(Clone)]
pub struct WorkspaceScope {
    pub node: ScopeNode,
    sessions: Arc<Mutex<HashMap<&'static str, SessionScope>>>,
}
#[derive(Clone)]
pub struct SessionScope(pub ScopeNode);
pub struct TurnScope(pub ScopeNode);
pub struct AgentScope(pub ScopeNode);
pub struct ToolScope(pub ScopeNode);

impl ProcessScope {
    pub fn new(context: Context) -> Self {
        Self {
            node: ScopeNode {
                context,
                namespace: None,
                origin: DemoOrigin::default(),
            },
            workspaces: Mutex::new(HashMap::new()),
        }
    }

    pub fn workspace(&self, id: &'static str) -> Result<WorkspaceScope, DispatchError> {
        let mut workspaces = self.workspaces.lock().unwrap();
        if let Some(workspace) = workspaces.get(id) {
            return Ok(workspace.clone());
        }
        let namespace = self.node.context.new_event_namespace();
        let context = self.node.context.with_event_namespace(namespace)?;
        let parent = ScopeNode {
            context,
            namespace: Some(namespace),
            origin: DemoOrigin::default(),
        };
        let workspace = WorkspaceScope {
            node: parent.child(|origin| origin.workspace = Some(id)),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        };
        workspaces.insert(id, workspace.clone());
        Ok(workspace)
    }
}

impl WorkspaceScope {
    pub fn session(&self, id: &'static str) -> SessionScope {
        let mut sessions = self.sessions.lock().unwrap();
        sessions
            .entry(id)
            .or_insert_with(|| SessionScope(self.node.child(|origin| origin.session = Some(id))))
            .clone()
    }
}

impl SessionScope {
    pub fn turn(&self, id: &'static str, execution: &'static str) -> TurnScope {
        TurnScope(self.0.child(|origin| {
            origin.turn = Some(id);
            origin.execution = Some(execution);
        }))
    }
}

impl TurnScope {
    pub fn agent(&self, id: &'static str) -> AgentScope {
        AgentScope(self.0.child(|origin| origin.agent_run = Some(id)))
    }

    pub async fn request_cancel(&self) -> Result<(), DispatchError> {
        self.0
            .context
            .with_event_routing(EventRouting::Subtree(self.0.context.event_scope().clone()))
            .parallel::<CancelRequested>(self.0.origin.clone())
            .await
    }
}

impl AgentScope {
    pub fn tool(&self, id: &'static str, attempt: u32) -> ToolScope {
        ToolScope(self.0.child(|origin| {
            origin.tool_call = Some(id);
            origin.attempt = Some(attempt);
        }))
    }
}

impl ToolScope {
    pub fn feedback(&self) -> DemoFeedback {
        DemoFeedback::bind(self.0.context.clone(), self.0.origin.clone())
    }
}
