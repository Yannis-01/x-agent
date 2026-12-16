//! Per-agent-instance tool access policies, published through `agent.loop_start`.
//!
//! The Agent Runtime owns the decision of *which* tools an instance may use; it
//! publishes that decision in the presentation snapshot of `AgentLoopStart`.
//! This registry is where the Tool Runtime turns the snapshot into the
//! [`ToolAccessPolicy`] every admission and schema query revalidates. Callers
//! that already hold a policy keep passing it; a loop-originated call may defer
//! to this table instead of translating the snapshot itself.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

use agent_runtime_contracts::execution_and_scheduling::runtime::{
    AgentContext, AgentIdentity, ToolPolicy,
};
use core_contracts::SessionId;
use tool_execution_contracts::{ToolAccessPolicy, ToolAuthority, ToolName, ToolRuntimeError};

/// One instance's access policy keyed by session and agent instance.
#[derive(Default)]
pub struct AgentPolicyRegistry {
    entries: Mutex<BTreeMap<(SessionId, String), ToolAccessPolicy>>,
}

impl AgentPolicyRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the policy published for one agent instance.
    ///
    /// An invalid name in `allow`/`deny` is dropped rather than failing the whole
    /// snapshot: the Agent Runtime validated names at admission, and a stale
    /// snapshot must not block the instance's other tools.
    pub fn register(
        &self,
        identity: &AgentIdentity,
        context: &AgentContext,
        authority: &ToolAuthority,
    ) -> Result<(), tool_execution_contracts::ToolRuntimeError> {
        let caller = authority
            .caller(
                core_contracts::AgentId::new(context.agent_id.as_str().to_owned()),
                identity.session_id.clone(),
                Vec::new(),
            )
            .map_err(ToolRuntimeError::from)?;
        let access = Self::policy_for(authority, caller, context.presenter.tool_policy.as_ref())?;
        let key = (
            identity.session_id.clone(),
            identity.agent_instance_id.to_string(),
        );
        self.locked()?.insert(key, access);
        Ok(())
    }

    /// Insert a prebuilt policy; for tests that do not go through gent.loop_start.
    #[cfg(test)]
    pub(crate) fn insert_for_test(
        &self,
        session_id: SessionId,
        instance: String,
        access: ToolAccessPolicy,
    ) {
        self.locked()
            .unwrap()
            .insert((session_id, instance), access);
    }

    /// Forget one instance's policy, for example when its Run completes.
    pub fn clear(&self, identity: &AgentIdentity) -> Result<(), ToolRuntimeError> {
        self.locked()?.remove(&(
            identity.session_id.clone(),
            identity.agent_instance_id.to_string(),
        ));
        Ok(())
    }

    /// The policy for a call addressed to one session and agent instance.
    pub fn resolve(
        &self,
        session_id: &SessionId,
        agent_instance_id: Option<&str>,
    ) -> Option<ToolAccessPolicy> {
        let instance = agent_instance_id?;
        self.locked()
            .ok()?
            .get(&(session_id.clone(), instance.to_owned()))
            .cloned()
    }

    /// The policy for a schema query addressed to one agent instance.
    pub fn resolve_identity(&self, identity: &AgentIdentity) -> Option<ToolAccessPolicy> {
        self.resolve(
            &identity.session_id,
            Some(identity.agent_instance_id.as_str()),
        )
    }

    /// Build the policy for a snapshot's `allow`/`deny` lists.
    pub fn policy_for(
        authority: &ToolAuthority,
        caller: tool_execution_contracts::TrustedCaller,
        policy: Option<&ToolPolicy>,
    ) -> Result<ToolAccessPolicy, ToolRuntimeError> {
        let policy = policy.cloned().unwrap_or_default();
        let allow = policy.allow.map(|names| {
            names
                .into_iter()
                .filter_map(|name| ToolName::new(name).ok())
                .collect::<BTreeSet<_>>()
        });
        let deny = policy
            .deny
            .into_iter()
            .filter_map(|name| ToolName::new(name).ok())
            .collect::<BTreeSet<_>>();
        ToolAccessPolicy::new(caller, authority.root_scope(), allow, deny)
            .map_err(ToolRuntimeError::from)
    }

    fn locked(
        &self,
    ) -> Result<
        std::sync::MutexGuard<'_, BTreeMap<(SessionId, String), ToolAccessPolicy>>,
        ToolRuntimeError,
    > {
        self.entries
            .lock()
            .map_err(|_| ToolRuntimeError::Unavailable)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/agent_policy.rs"]
mod tests;
