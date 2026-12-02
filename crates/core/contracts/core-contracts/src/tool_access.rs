//! Trusted, process-local identity and immutable access snapshots for Tool L0.
//!
//! The application owns the issuer. Capabilities cannot be reconstructed from
//! model JSON or identifiers. This prevents payload forgery and accidental
//! cross-runtime use; it is not a sandbox against arbitrary Rust in this process.
use crate::{AgentId, SessionId, ToolName};
use std::{
    collections::BTreeSet,
    fmt,
    hash::{Hash, Hasher},
    sync::Arc,
};

#[derive(Debug)]
struct Domain;

/// Unique trusted-host issuer for one authority domain. Creating a new issuer
/// never grants authority in an existing runtime.
pub struct ToolAuthority {
    verifier: ToolAuthorityVerifier,
    root: ScopeKey,
}

impl ToolAuthority {
    pub fn new() -> Self {
        let verifier = ToolAuthorityVerifier(Arc::new(Domain));
        let root = ScopeKey(Arc::new(ScopeNode {
            authority: verifier.clone(),
            parent: None,
        }));
        Self { verifier, root }
    }

    pub fn verifier(&self) -> ToolAuthorityVerifier {
        self.verifier.clone()
    }
    pub fn root_scope(&self) -> ScopeKey {
        self.root.clone()
    }

    pub fn child_scope(&self, parent: &ScopeKey) -> Result<ScopeKey, ToolAccessError> {
        self.verifier.validate_scope(parent)?;
        Ok(ScopeKey(Arc::new(ScopeNode {
            authority: self.verifier(),
            parent: Some(parent.clone()),
        })))
    }

    /// Mint a generic capability; its meaning is assigned by trusted assembly,
    /// never by the runtime recognizing a role or tool name.
    pub fn capability(&self) -> ToolCapability {
        ToolCapability(Arc::new(CapabilityData {
            authority: self.verifier(),
        }))
    }

    pub fn caller(
        &self,
        agent: AgentId,
        session: SessionId,
        capabilities: Vec<ToolCapability>,
    ) -> Result<TrustedCaller, ToolAccessError> {
        if agent.is_empty() || session.is_empty() {
            return Err(ToolAccessError::InvalidIdentity);
        }
        self.verifier.validate_capabilities(&capabilities)?;
        Ok(TrustedCaller(Arc::new(CallerData {
            authority: self.verifier(),
            agent,
            session,
            capabilities,
        })))
    }
}

impl Default for ToolAuthority {
    fn default() -> Self {
        Self::new()
    }
}

/// Read-only verifier pinned by a Service. It cannot mint callers or capabilities.
#[derive(Clone)]
pub struct ToolAuthorityVerifier(Arc<Domain>);

impl ToolAuthorityVerifier {
    fn same_domain(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub fn validate_scope(&self, scope: &ScopeKey) -> Result<(), ToolAccessError> {
        self.validate_domain(&scope.0.authority)
    }
    pub fn validate_caller(&self, caller: &TrustedCaller) -> Result<(), ToolAccessError> {
        self.validate_domain(&caller.0.authority)
    }
    pub fn validate_capabilities(
        &self,
        capabilities: &[ToolCapability],
    ) -> Result<(), ToolAccessError> {
        for capability in capabilities {
            self.validate_domain(&capability.0.authority)?;
        }
        Ok(())
    }
    pub fn validate_policy(&self, policy: &ToolAccessPolicy) -> Result<(), ToolAccessError> {
        self.validate_caller(policy.caller())?;
        self.validate_scope(policy.scope())
    }
    fn validate_domain(&self, other: &Self) -> Result<(), ToolAccessError> {
        if self.same_domain(other) {
            Ok(())
        } else {
            Err(ToolAccessError::ForeignAuthority)
        }
    }
}

impl fmt::Debug for ToolAuthorityVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolAuthorityVerifier")
            .finish_non_exhaustive()
    }
}

struct ScopeNode {
    authority: ToolAuthorityVerifier,
    parent: Option<ScopeKey>,
}

/// Immutable opaque route. Its parent chain is construction-only, hence acyclic.
/// A root route grants no capability. Only ancestors supply inherited entries.
#[derive(Clone)]
pub struct ScopeKey(Arc<ScopeNode>);

impl ScopeKey {
    pub fn parent(&self) -> Option<&ScopeKey> {
        self.0.parent.as_ref()
    }
    pub fn contains(&self, descendant: &ScopeKey) -> bool {
        let mut current = Some(descendant);
        while let Some(scope) = current {
            if self == scope {
                return true;
            }
            current = scope.parent();
        }
        false
    }
}

struct CapabilityData {
    authority: ToolAuthorityVerifier,
}
/// A credential issued by the trusted host, never a JSON flag.
///
/// ```compile_fail
/// let forged = serde_json::from_value::<core_contracts::ToolCapability>(
///     serde_json::json!({"root": true})
/// );
/// ```
#[derive(Clone)]
pub struct ToolCapability(Arc<CapabilityData>);

struct CallerData {
    authority: ToolAuthorityVerifier,
    agent: AgentId,
    session: SessionId,
    capabilities: Vec<ToolCapability>,
}

/// Opaque owner identity, not just an agent/session string pair. Reissuing the
/// same labels creates a different owner; clones preserve the original identity.
#[derive(Clone)]
pub struct TrustedCaller(Arc<CallerData>);
impl TrustedCaller {
    /// A notification-safe identity reference. It cannot be turned back into
    /// a caller credential or used to construct an access policy.
    pub fn reference(&self) -> ToolCallerReference {
        ToolCallerReference(self.clone())
    }
    pub fn agent_id(&self) -> &AgentId {
        &self.0.agent
    }
    pub fn session_id(&self) -> &SessionId {
        &self.0.session
    }
    pub fn has_capability(&self, capability: &ToolCapability) -> bool {
        self.0.capabilities.contains(capability)
    }
}

/// Read-only owner identity, not a reusable authority credential.
///
/// ```compile_fail
/// fn recover_owner(reference: &core_contracts::ToolCallerReference) {
///     let _: core_contracts::TrustedCaller = reference.clone();
/// }
/// ```
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ToolCallerReference(TrustedCaller);
impl ToolCallerReference {
    pub fn agent_id(&self) -> &AgentId {
        self.0.agent_id()
    }
    pub fn session_id(&self) -> &SessionId {
        self.0.session_id()
    }
}

macro_rules! opaque_identity {
    ($type:ident) => {
        impl PartialEq for $type {
            fn eq(&self, other: &Self) -> bool {
                Arc::ptr_eq(&self.0, &other.0)
            }
        }
        impl Eq for $type {}
        impl Hash for $type {
            fn hash<H: Hasher>(&self, state: &mut H) {
                Arc::as_ptr(&self.0).hash(state);
            }
        }
        impl fmt::Debug for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($type)).finish_non_exhaustive()
            }
        }
    };
}
opaque_identity!(ScopeKey);
opaque_identity!(ToolCapability);
opaque_identity!(TrustedCaller);

/// One immutable caller/route/filter snapshot used by every access path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolAccessPolicy {
    caller: TrustedCaller,
    scope: ScopeKey,
    allow: Option<BTreeSet<ToolName>>,
    disallow: BTreeSet<ToolName>,
}

impl ToolAccessPolicy {
    pub fn new(
        caller: TrustedCaller,
        scope: ScopeKey,
        allow: Option<BTreeSet<ToolName>>,
        disallow: BTreeSet<ToolName>,
    ) -> Result<Self, ToolAccessError> {
        caller.0.authority.validate_scope(&scope)?;
        Ok(Self {
            caller,
            scope,
            allow,
            disallow,
        })
    }
    pub fn caller(&self) -> &TrustedCaller {
        &self.caller
    }
    pub fn scope(&self) -> &ScopeKey {
        &self.scope
    }
    pub fn permits_name(&self, name: &ToolName) -> bool {
        !self.disallow.contains(name)
            && self.allow.as_ref().is_none_or(|allow| allow.contains(name))
    }
    pub fn permits(&self, name: &ToolName, required: &[ToolCapability]) -> bool {
        self.permits_name(name)
            && required
                .iter()
                .all(|capability| self.caller.has_capability(capability))
    }
    pub fn inherits(&self, registered_scope: &ScopeKey) -> bool {
        registered_scope.contains(&self.scope)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ToolAccessError {
    #[error("caller, route or capability belongs to another authority")]
    ForeignAuthority,
    #[error("trusted caller identifiers cannot be empty")]
    InvalidIdentity,
    #[error("required capability is missing")]
    MissingCapability,
    #[error("request context does not match the trusted caller session")]
    SessionMismatch,
}
