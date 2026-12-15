//! Per-tool hook classification for the AgentKernel execution path
//! (adapters_and_migration.md 3.3).
//!
//! A tool enters the kernel execution path in one of two audited ways:
//!
//! - **Pure**: its Before/Ask/Guards hooks are absent or side-effect-free. The
//!   kernel permit alone authorises execution.
//! - **Legacy permission path**: the tool is explicitly registered as keeping
//!   its permission decision in the existing ToolGateway waterfall. The kernel
//!   then gates *when* the call may proceed (durable one-time permit, no blind
//!   re-run) and the runtime decides *whether* it may proceed (Before → Ask →
//!   Guards), exactly as it does for the v2 loop. The same rules run and the
//!   user is asked through the same channel; nothing is auto-approved.
//!
//! Any other disposition — including hooks whose decision was meant to move to
//! PolicyService but whose invoke-path split has not landed — still fails
//! closed. An unclassified tool is never auto-executed.
//!
//! The audit table is trusted assembly data; it is never inferred from a tool
//! name or from model input.

use std::collections::BTreeMap;

use tool_execution_contracts::ToolName;

/// Audited disposition of one hook family of a tool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookDisposition {
    /// No such hook is registered for this tool.
    Absent,
    /// The hook is registered and declared side-effect-free; it may run during
    /// preparation or as a read-only guard without granting permission.
    SideEffectFree,
    /// The hook carries a permission decision that belongs to PolicyService.
    /// Unless the tool is registered on the legacy permission path, the tool
    /// fails closed until the decision is migrated.
    MigratedToPolicy,
    /// The hook is post-execution output governance handled by After.
    MigratedToAfter,
    /// The hook has side effects that are not yet migrated.
    SideEffecting,
    /// The hook has not been audited; fail closed.
    Unclassified,
}

impl HookDisposition {
    /// Whether this disposition is safe for the side-effect-free prepare half
    /// and the permit-gated execute half without re-running a permission
    /// decision inside invoke.
    const fn is_pure(self) -> bool {
        matches!(self, Self::Absent | Self::SideEffectFree)
    }
}

/// Audited Before/Ask/Guards classification of one tool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolHookClassification {
    /// Before waterfall disposition.
    pub before: HookDisposition,
    /// Ask (approval) disposition.
    pub ask: HookDisposition,
    /// Guards disposition.
    pub guards: HookDisposition,
    /// The permission decision stays with the runtime waterfall (Before → Ask →
    /// Guards), which runs after the kernel permit is issued. Trusted assembly
    /// data; never inferred from a tool name.
    pub legacy_permission_path: bool,
}

impl ToolHookClassification {
    /// A pure tool: no permission-bearing hook, so the kernel permit alone
    /// authorises execution.
    pub const fn pure() -> Self {
        Self {
            before: HookDisposition::Absent,
            ask: HookDisposition::Absent,
            guards: HookDisposition::Absent,
            legacy_permission_path: false,
        }
    }

    /// A tool whose permission decision stays with the runtime waterfall. The
    /// kernel gates when the call may proceed; the runtime decides whether.
    /// Guards may deny but never grant, so any guard disposition is accepted.
    pub const fn legacy_permission_path() -> Self {
        Self {
            before: HookDisposition::MigratedToPolicy,
            ask: HookDisposition::MigratedToPolicy,
            guards: HookDisposition::MigratedToPolicy,
            legacy_permission_path: true,
        }
    }

    /// Whether the tool may enter the kernel execution path: either every hook
    /// family is pure, or the tool is explicitly registered on the legacy
    /// permission path. Everything else fails closed (adapters_and_migration.md
    /// 3.3).
    pub const fn is_auto_executable(&self) -> bool {
        if self.legacy_permission_path {
            return true;
        }
        self.before.is_pure() && self.ask.is_pure() && self.guards.is_pure()
    }
}

/// Trusted per-tool hook audit table. Tools absent from the table are
/// unclassified and fail closed.
#[derive(Clone, Debug, Default)]
pub struct ToolHookAudit {
    entries: BTreeMap<ToolName, ToolHookClassification>,
}

impl ToolHookAudit {
    /// An empty audit: every tool fails closed until explicitly classified.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the audited classification of one tool.
    pub fn classify(mut self, tool: ToolName, classification: ToolHookClassification) -> Self {
        self.entries.insert(tool, classification);
        self
    }

    /// Registers a tool whose permission decision stays with the runtime
    /// waterfall (Before → Ask → Guards).
    pub fn legacy_permission_path(self, tool: ToolName) -> Self {
        self.classify(tool, ToolHookClassification::legacy_permission_path())
    }

    /// Looks up the audited classification of one tool, if any.
    pub fn get(&self, tool: &ToolName) -> Option<&ToolHookClassification> {
        self.entries.get(tool)
    }

    /// Whether the tool is explicitly classified and eligible for the kernel
    /// execution path. An unclassified tool is never eligible.
    pub fn is_auto_executable(&self, tool: &ToolName) -> bool {
        self.entries
            .get(tool)
            .is_some_and(ToolHookClassification::is_auto_executable)
    }
}
