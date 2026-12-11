//! Session-scoped explicit discovery exposed as a Cordis Service.
//!
//! The service is a thin typed face over the same Runtime engine that publishes
//! [`ToolRuntimeService`]; it grants nothing beyond what the supplied access
//! policy already allows. Discovery consumers use it to register deferred tools
//! with presentation hints, enumerate what may be discovered, and record that a
//! session explicitly discovered a set of names.
use crate::runtime::engine::RuntimeEngine;
use crate::runtime::{DiscoveryError, DiscoveryReceipt, ToolPresentation};
use cordis_plugin_sdk::Service;
use core_contracts::SessionId;
use std::{collections::BTreeSet, sync::Arc};
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolDefinition, ToolInfo, ToolName, ToolRegistration,
    ToolRegistrationOptions, ToolRuntimeError,
};

/// One deferred registration together with its discovery presentation hints.
#[derive(Clone, Debug, PartialEq)]
pub struct DeferredTool {
    pub info: ToolInfo,
    pub presentation: ToolPresentation,
}

/// Typed session-discovery face of the Tool Runtime.
#[derive(Clone)]
pub struct ToolSessionDiscoveryService {
    engine: Arc<RuntimeEngine>,
}

impl Service for ToolSessionDiscoveryService {
    const NAME: &'static str = "codeagent.tool.session-discovery";
}

impl ToolSessionDiscoveryService {
    pub(crate) fn new(engine: Arc<RuntimeEngine>) -> Self {
        Self { engine }
    }

    /// Register a definition together with its presentation hints.
    pub fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
        presentation: ToolPresentation,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        self.engine
            .register_presented(scope, definition, options, presentation)
    }

    /// Deferred registrations visible to one policy, in stable name order.
    pub fn deferred(
        &self,
        access: &ToolAccessPolicy,
    ) -> Result<Vec<DeferredTool>, ToolRuntimeError> {
        Ok(self
            .engine
            .deferred_infos(access)?
            .into_iter()
            .map(|(info, presentation)| DeferredTool { info, presentation })
            .collect())
    }

    /// Character volume of the deferrable registrations visible to one policy.
    ///
    /// The volume sums each tool's name, description and serialized input
    /// schema. It lets a deferral policy compare the deferred set against a
    /// context window without enumerating the tools itself.
    pub fn deferrable_chars(&self, access: &ToolAccessPolicy) -> Result<u64, ToolRuntimeError> {
        self.engine.deferrable_chars(access)
    }

    /// Record an explicit discovery update for one session.
    ///
    /// All names are validated against the live authorized view; an invalid or
    /// non-deferred name rejects the whole update without partial application.
    pub fn discover_for_session(
        &self,
        session: &SessionId,
        names: &BTreeSet<ToolName>,
        access: &ToolAccessPolicy,
    ) -> Result<DiscoveryReceipt, DiscoveryError> {
        self.engine
            .discover_for_session(session, names, access)
            .map_err(DiscoveryError::Runtime)
    }
}
